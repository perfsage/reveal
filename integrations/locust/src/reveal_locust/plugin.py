"""Locust integration: command-line options, Run Context, ingest output, live push and SignalPilot.

Roles (perfsage-spec ``docs/protocols.md`` section 2: "``producer`` separates injectors sharing a
run; each keeps its own sequence"):

* **Local runner**: mints the Run Context, creates the live run, is producer ``0`` and finishes the run.
* **Master**: mints the Run Context, creates and finishes the live run and notifies SignalPilot. It
  sends no frames (it sees no requests). At test start it sends the Run Context to every worker, and
  the live id once Reveal has answered. Before finishing it asks every worker to flush and waits up
  to ``--reveal-drain-timeout`` (plus a margin) for each to report back.
* **Worker**: a producer named after its Locust client id, writing ``g`` (generator) and ``u``
  (its own user count) in every record. It never creates or finishes the run.

A worker that joins after the test started asks the master for the run; records it sees before the
answer are held in memory (bounded) and then written.
"""

from __future__ import annotations

import logging
import os
import socket
import threading
import time
from collections.abc import Callable, Mapping
from dataclasses import dataclass, field
from datetime import datetime, timezone
from importlib.metadata import version
from pathlib import Path
from typing import Any

from locust import events as default_events
from locust.env import Environment
from locust.event import Events
from locust.runners import STATE_MISSING, MasterRunner, Runner, WorkerRunner
from locust.util.timespan import parse_timespan

from .client import ApiError, RevealClient, SignalPilotClient
from .ingest import SUFFIXES, IngestRecord, IngestWriter, record_from_locust
from .publisher import LivePublisher, PublisherOptions, PublishResult
from .rollup import LabelSummary, Rollup
from .runcontext import (
    LocustSettings,
    RunOptions,
    build_run_context,
    detect_ci,
    local_host,
    plan_hash,
    ulid,
)
from .spool import FrameSpool, safe_name

logger = logging.getLogger("reveal_locust")

MSG_RUN = "reveal_locust_run"  # master -> worker: {run_context, live_id, config}
MSG_LIVE = "reveal_locust_live"  # master -> worker: {run_id, live_id}
MSG_HELLO = "reveal_locust_hello"  # worker -> master: {} (joined after test start)
MSG_FLUSH = "reveal_locust_flush"  # master -> worker: {run_id}
MSG_DONE = "reveal_locust_done"  # worker -> master: {run_id, producer, drained, error, ...}
MSG_ABORT = "reveal_locust_abort"  # worker -> master: {run_id, producer, reason}

_parse_timespan: Callable[[str], int] = parse_timespan  # untyped in older Locust releases

LOCAL_PRODUCER = "0"
MASTER_PRODUCER = "master"
MAX_PENDING_RECORDS = 100_000
MASTER_WAIT_MARGIN_S = 15.0


class ConfigError(ValueError):
    """Invalid reveal-locust options."""


def default_spool_dir() -> Path:
    base = os.environ.get("XDG_CACHE_HOME") or str(Path.home() / ".cache")
    return Path(base) / "reveal-locust" / "spool"


def add_arguments(parser: Any) -> None:
    """Registers the options on Locust's (configargparse) parser."""
    g = parser  # Locust's include_in_web_ui is only understood by the parser itself, not by argument groups
    hidden: dict[str, Any] = {"include_in_web_ui": False}
    g.add_argument("--reveal-url", env_var="REVEAL_URL", default=None,
                   help="Reveal base URL; enables live frames (POST /api/live/runs)", **hidden)  # fmt: skip
    g.add_argument("--reveal-token", env_var="REVEAL_TOKEN", default=None,
                   help="Reveal token with the ingest scope (prefer the environment variable)", **hidden)  # fmt: skip
    g.add_argument("--reveal-ingest-out", env_var="REVEAL_INGEST_OUT", default=None,
                   help="Write every request as perfsage.ingest/0 (.ndjson, .ndjson.gz or .ndjson.zst); "
                        "{run_id} and {producer} are replaced", **hidden)  # fmt: skip
    g.add_argument("--reveal-project", env_var="REVEAL_PROJECT", default=None,
                   help="Run Context project (default: name of the current directory)", **hidden)  # fmt: skip
    g.add_argument("--reveal-scenario", env_var="REVEAL_SCENARIO", default=None, help="Run Context scenario",
                   **hidden)  # fmt: skip
    g.add_argument("--reveal-environment", env_var="REVEAL_ENVIRONMENT", default=None,
                   help="Run Context environment name", **hidden)  # fmt: skip
    g.add_argument("--reveal-release", env_var="REVEAL_RELEASE", default=None,
                   help="Version of the system under test", **hidden)  # fmt: skip
    g.add_argument("--reveal-run-id", env_var="REVEAL_RUN_ID", default=None,
                   help="run_id for the first test of this process (default: a new ULID)", **hidden)  # fmt: skip
    g.add_argument("--reveal-tags", env_var="REVEAL_TAGS", default=None, help="Tags as key=value,key=value",
                   **hidden)  # fmt: skip
    g.add_argument("--reveal-spool-dir", env_var="REVEAL_SPOOL_DIR", default=None,
                   help=f"Where unacknowledged frames are kept (default: {default_spool_dir()})", **hidden)  # fmt: skip
    g.add_argument("--reveal-drain-timeout", env_var="REVEAL_DRAIN_TIMEOUT", type=float, default=30.0,
                   help="Seconds to wait at test stop for Reveal to acknowledge every frame (default 30)",
                   **hidden)  # fmt: skip
    g.add_argument("--reveal-ignore-abort", env_var="REVEAL_IGNORE_ABORT", action="store_true", default=False,
                   help="Keep running when Reveal asks to abort the test", **hidden)  # fmt: skip
    g.add_argument("--signalpilot-url", env_var="SIGNALPILOT_URL", default=None,
                   help="signalpilot ui base URL; notifies start and end of the test (POST /api/loadtest/runs)",
                   **hidden)  # fmt: skip
    g.add_argument("--signalpilot-token", env_var="SIGNALPILOT_TOKEN", default=None, help="SignalPilot token",
                   **hidden)  # fmt: skip
    g.add_argument("--signalpilot-namespace", env_var="SIGNALPILOT_NAMESPACE", default=None,
                   help="Kubernetes namespace under test (sut.k8s.namespace)", **hidden)  # fmt: skip
    g.add_argument("--signalpilot-context", env_var="SIGNALPILOT_CONTEXT", default=None,
                   help="Kubernetes context (sut.k8s.context)", **hidden)  # fmt: skip
    g.add_argument("--signalpilot-workloads", env_var="SIGNALPILOT_WORKLOADS", default=None,
                   help="Workloads under test, comma-separated (sut.k8s.workloads)", **hidden)  # fmt: skip


@dataclass(frozen=True)
class Config:
    reveal_url: str | None = None
    reveal_token: str | None = None
    ingest_out: str | None = None
    project: str = "locust"
    scenario: str | None = None
    environment: str | None = None
    release: str | None = None
    run_id: str | None = None
    tags: dict[str, str] = field(default_factory=dict)
    spool_dir: Path = field(default_factory=default_spool_dir)
    drain_timeout_s: float = 30.0
    ignore_abort: bool = False
    signalpilot_url: str | None = None
    signalpilot_token: str | None = None
    namespace: str | None = None
    k8s_context: str | None = None
    workloads: list[str] = field(default_factory=list)

    @property
    def active(self) -> bool:
        return bool(self.reveal_url or self.ingest_out or self.signalpilot_url)

    def to_message(self) -> dict[str, Any]:
        """What a worker needs (sent over Locust's master/worker channel, like Locust's own options)."""
        return {
            "reveal_url": self.reveal_url,
            "reveal_token": self.reveal_token,
            "ingest_out": self.ingest_out,
            "spool_dir": str(self.spool_dir),
            "drain_timeout_s": self.drain_timeout_s,
            "ignore_abort": self.ignore_abort,
        }

    @classmethod
    def from_message(cls, doc: Mapping[str, Any], project: str) -> Config:
        return cls(
            reveal_url=doc.get("reveal_url"),
            reveal_token=doc.get("reveal_token"),
            ingest_out=doc.get("ingest_out"),
            project=project,
            spool_dir=Path(str(doc.get("spool_dir") or default_spool_dir())),
            drain_timeout_s=float(doc.get("drain_timeout_s", 30.0)),
            ignore_abort=bool(doc.get("ignore_abort", False)),
        )


def _opt(options: Any, name: str) -> Any:
    return getattr(options, name, None)


def _text(options: Any, name: str) -> str | None:
    v = _opt(options, name)
    return v.strip() if isinstance(v, str) and v.strip() else None


def _parse_tags(raw: str | None) -> dict[str, str]:
    tags: dict[str, str] = {}
    if not raw:
        return tags
    for item in raw.split(","):
        item = item.strip()
        if not item:
            continue
        key, sep, value = item.partition("=")
        if not sep or not key.strip():
            raise ConfigError(f"--reveal-tags entry {item!r} is not key=value (got {raw!r})")
        tags[key.strip()] = value.strip()
    return tags


def config_from_options(options: Any) -> Config:
    """Reads and validates the parsed Locust options; raises :class:`ConfigError`."""
    reveal_url = _text(options, "reveal_url")
    if reveal_url and not reveal_url.startswith(("http://", "https://")):
        raise ConfigError(f"--reveal-url must start with http:// or https://, got {reveal_url!r}")
    signalpilot_url = _text(options, "signalpilot_url")
    if signalpilot_url and not signalpilot_url.startswith(("http://", "https://")):
        raise ConfigError(f"--signalpilot-url must start with http:// or https://, got {signalpilot_url!r}")
    namespace = _text(options, "signalpilot_namespace")
    if signalpilot_url and not namespace:
        raise ConfigError(
            f"--signalpilot-url {signalpilot_url} needs --signalpilot-namespace (or SIGNALPILOT_NAMESPACE): "
            "SignalPilot load-test mode requires sut.k8s.namespace in the Run Context"
        )
    ingest_out = _text(options, "reveal_ingest_out")
    if ingest_out and not ingest_out.endswith(SUFFIXES):
        raise ConfigError(f"--reveal-ingest-out {ingest_out!r} must end in .ndjson, .ndjson.gz or .ndjson.zst")
    drain = _opt(options, "reveal_drain_timeout")
    drain_s = 30.0 if drain is None else float(drain)
    if drain_s < 0:
        raise ConfigError(f"--reveal-drain-timeout must be >= 0 seconds, got {drain_s:g}")
    spool = _text(options, "reveal_spool_dir")
    workloads = [w.strip() for w in (_text(options, "signalpilot_workloads") or "").split(",") if w.strip()]
    return Config(
        reveal_url=reveal_url,
        reveal_token=_text(options, "reveal_token"),
        ingest_out=ingest_out,
        project=_text(options, "reveal_project") or Path.cwd().name or "locust",
        scenario=_text(options, "reveal_scenario"),
        environment=_text(options, "reveal_environment"),
        release=_text(options, "reveal_release"),
        run_id=_text(options, "reveal_run_id"),
        tags=_parse_tags(_text(options, "reveal_tags")),
        spool_dir=Path(spool) if spool else default_spool_dir(),
        drain_timeout_s=drain_s,
        ignore_abort=bool(_opt(options, "reveal_ignore_abort")),
        signalpilot_url=signalpilot_url,
        signalpilot_token=_text(options, "signalpilot_token"),
        namespace=namespace,
        k8s_context=_text(options, "signalpilot_context"),
        workloads=workloads,
    )


def _before_suffix(path: str, part: str) -> str:
    suffix = next(s for s in sorted(SUFFIXES, key=len, reverse=True) if path.endswith(s))
    return f"{path[: -len(suffix)]}.{safe_name(part)}{suffix}"


def ingest_path(template: str, run_id: str, producer: str | None) -> Path:
    """Fills ``{run_id}``/``{producer}`` (``producer`` None: the local runner, producer ``0``); a worker without
    ``{producer}`` in the template gets ``.<producer>`` before the suffix."""
    path = template.replace("{run_id}", safe_name(run_id))
    if producer is None:
        path = path.replace("{producer}", LOCAL_PRODUCER)
    elif "{producer}" in path:
        path = path.replace("{producer}", safe_name(producer))
    else:
        path = _before_suffix(path, producer)
    return Path(path)


def locust_settings(environment: Environment) -> LocustSettings:
    """What Locust declares about the test, read at test start (the master's view in distributed mode)."""
    options = environment.parsed_options
    runner = environment.runner
    shape = environment.shape_class
    users: int | None = None
    target = getattr(runner, "target_user_count", None)
    if isinstance(target, int) and target > 0 and shape is None:
        users = target
    elif isinstance(_opt(options, "num_users"), int):
        users = _opt(options, "num_users")
    spawn_rate = getattr(runner, "spawn_rate", None) if isinstance(runner, MasterRunner) else None
    if not isinstance(spawn_rate, (int, float)) or spawn_rate <= 0:
        raw_rate = _opt(options, "spawn_rate")
        spawn_rate = float(raw_rate) if isinstance(raw_rate, (int, float)) else None
    run_time = _opt(options, "run_time")
    if isinstance(run_time, str):  # Locust 2.20 leaves "-t 90s" as text until main() converts it
        run_time = _parse_timespan(run_time) if run_time.strip() else None
    paths: list[str] | None = None
    if hasattr(environment, "parsed_locustfiles"):
        paths = environment.parsed_locustfiles
    else:
        logger.info("reveal-locust: Locust %s does not report which locustfiles it loaded (2.31 and later do), so "
                    "the Run Context has no generator.plan_hash", version("locust"))  # fmt: skip
    hosts = [{"id": str(c.id)} for c in runner.clients.all] if isinstance(runner, MasterRunner) else [local_host()]
    return LocustSettings(
        locust_version=version("locust"),
        host=environment.host or None,
        users=users,
        spawn_rate=float(spawn_rate) if spawn_rate is not None else None,
        run_time_s=float(run_time) if isinstance(run_time, (int, float)) and run_time > 0 else None,
        shape_class=type(shape).__name__ if shape is not None else None,
        shape_uses_common_options=bool(getattr(shape, "use_common_options", False)) if shape is not None else False,
        user_classes=[c.__name__ for c in environment.user_classes],
        plan_hash=plan_hash(list(paths or [])),
        generator_hosts=hosts,
    )


def format_summary(summaries: list[LabelSummary]) -> str:
    """End-of-run table with the percentiles Reveal computes (sketch, within 0.5 %)."""
    lines = [
        "reveal-locust summary (percentiles from Reveal's sketch, within 0.5 % of exact):",
        f"{'label':<40} {'requests':>9} {'errors':>8} {'mean':>8} {'p50':>8} {'p95':>8} {'p99':>8} {'max':>8}",
    ]

    def ms(v: float | None) -> str:
        return "-" if v is None else f"{v:.0f}"

    for s in summaries:
        q = [s.sketch.quantile(x) for x in (0.5, 0.95, 0.99, 1.0)]
        mean = s.sum_el / s.n if s.n else None
        err = f"{100.0 * s.err / s.n:.2f}%" if s.n else "-"
        lines.append(f"{s.label[:40]:<40} {s.n:>9} {err:>8} {ms(mean):>8} " + " ".join(f"{ms(v):>8}" for v in q))
        if s.codes:
            top = ", ".join(f"{k} x{v}" for k, v in s.codes.most_common(3))
            lines.append(f"{'':<4}failures: {top}")
        if s.slowest:
            slow = ", ".join(
                f"{x.e} ms at {datetime.fromtimestamp(x.t / 1000, timezone.utc).strftime('%H:%M:%S.%f')[:-3]}Z"
                for x in s.slowest[:3]
            )
            lines.append(f"{'':<4}slowest: {slow}")
    return "\n".join(lines)


@dataclass
class _Run:
    """State of the current test on this process."""

    run_id: str
    run_context: dict[str, Any]
    config: Config
    producer: str | None
    writer: IngestWriter | None = None
    publisher: LivePublisher | None = None
    rollup: Rollup = field(default_factory=Rollup)
    started: datetime = field(default_factory=lambda: datetime.now(timezone.utc))
    signalpilot_run: str | None = None
    dropped_before_run: int = 0


class RevealLocust:
    """Per-process controller attached to one Locust :class:`~locust.env.Environment`."""

    def __init__(self, environment: Environment, config: Config) -> None:
        self.environment = environment
        self.config = config
        if environment.runner is None:
            raise ValueError("reveal-locust needs environment.runner; create the runner before firing init")
        self.runner: Runner = environment.runner
        self.role = (
            "master"
            if isinstance(self.runner, MasterRunner)
            else "worker"
            if isinstance(self.runner, WorkerRunner)
            else "local"
        )
        self._lock = threading.Lock()
        self._run: _Run | None = None
        self._first_test = True
        self._pending: list[IngestRecord] = []
        self._pending_dropped = 0
        self._waiting_for_run = False
        self._last_done: dict[str, Any] | None = None
        self._workers: set[str] = set()
        self._done: dict[str, dict[str, Any]] = {}
        self._done_event = threading.Event()
        self._expected: set[str] = set()
        self._abort_requested = False
        self._stop_lock = threading.Lock()
        self._ingest_used: set[Path] = set()
        self._drains: dict[str, threading.Thread] = {}
        self._done_payloads: dict[str, dict[str, Any]] = {}
        self._join_error: str | None = None
        self._unrecorded = 0
        self.last_result: PublishResult | None = None

        ev = environment.events
        ev.test_start.add_listener(self.on_test_start)  # type: ignore[no-untyped-call]
        ev.test_stop.add_listener(self.on_test_stop)  # type: ignore[no-untyped-call]
        ev.quitting.add_listener(self.on_quitting)  # type: ignore[no-untyped-call]
        if self.role != "master":
            ev.request.add_listener(self.on_request)  # type: ignore[no-untyped-call]
        if self.role == "master":
            self.runner.register_message(MSG_HELLO, self._on_hello)
            self.runner.register_message(MSG_DONE, self._on_done)
            self.runner.register_message(MSG_ABORT, self._on_worker_abort)
        elif self.role == "worker":
            self.runner.register_message(MSG_RUN, self._on_run)
            self.runner.register_message(MSG_LIVE, self._on_live)
            self.runner.register_message(MSG_FLUSH, self._on_flush)

    # -- helpers -----------------------------------------------------------------------------
    def _master(self) -> MasterRunner:
        if not isinstance(self.runner, MasterRunner):
            raise TypeError(f"reveal-locust: master-only step called on a {type(self.runner).__name__}")
        return self.runner

    def _ingest_target(self, template: str, run_id: str, producer: str | None) -> Path:
        path = ingest_path(template, run_id, producer)
        if path in self._ingest_used and "{run_id}" not in template:
            earlier = path
            path = Path(_before_suffix(str(path), run_id))
            logger.info("reveal-locust: %s holds an earlier test of this process; run %s is written to %s", earlier,
                        run_id, path)  # fmt: skip
        self._ingest_used.add(path)
        return path

    def _producer_id(self) -> str:
        return str(getattr(self.runner, "client_id", None) or socket.gethostname())

    def _publisher(self, run: _Run, producer: str, on_live_id: Callable[[str], None] | None) -> LivePublisher:
        cfg = run.config
        if cfg.reveal_url is None:
            raise ValueError("internal: publisher requested without --reveal-url")
        spool = FrameSpool.create(cfg.spool_dir, cfg.reveal_url, run.run_context, producer,
                                  owner=self.role != "worker")  # fmt: skip
        client = RevealClient(cfg.reveal_url, cfg.reveal_token)
        options = PublisherOptions(honor_abort=not cfg.ignore_abort)
        pub = LivePublisher(client, spool, options, on_abort=self._on_publisher_abort, on_live_id=on_live_id)
        pub.start()
        return pub

    def _mint(self) -> tuple[str, dict[str, Any]]:
        if self.config.run_id and self._first_test:
            run_id = self.config.run_id
        else:
            run_id = ulid()
            if self.config.run_id:
                logger.warning("reveal-locust: --reveal-run-id %s was used by the first test; this test is run %s",
                               self.config.run_id, run_id)  # fmt: skip
        self._first_test = False
        options = RunOptions(
            project=self.config.project,
            scenario=self.config.scenario,
            environment=self.config.environment,
            release=self.config.release,
            namespace=self.config.namespace,
            k8s_context=self.config.k8s_context,
            workloads=self.config.workloads,
            tags=self.config.tags,
        )
        ctx = build_run_context(run_id, locust_settings(self.environment), options, datetime.now(timezone.utc),
                                detect_ci(os.environ))  # fmt: skip
        return run_id, ctx

    # -- test lifecycle ----------------------------------------------------------------------
    def on_test_start(self, environment: Environment, **_: Any) -> None:
        if self.role == "worker":
            with self._lock:
                if self._run is not None:
                    return
                stale = len(self._pending) + self._pending_dropped
                self._pending, self._pending_dropped = [], 0
                self._join_error, self._unrecorded = None, 0
                self._waiting_for_run = True
            if stale:
                self._fail(f"dropped {stale} records of an earlier test that never reached a run")
            self.runner.send_message(MSG_HELLO, {})
            return
        if not self.config.active:
            return
        with self._stop_lock:  # the previous test's stop may still be collecting worker reports
            self._start_run()

    def _start_run(self) -> None:
        run_id, ctx = self._mint()
        run = _Run(run_id=run_id, run_context=ctx, config=self.config,
                   producer=LOCAL_PRODUCER if self.role == "local" else None)  # fmt: skip
        self._abort_requested = False
        if self.role == "local" and self.config.ingest_out:
            run.writer = IngestWriter(self._ingest_target(self.config.ingest_out, run_id, None), ctx)
        if self.role == "master":
            self._workers = set()
            self._expected = set()
            self._done = {}
            self._done_event.clear()
        on_live = self._broadcast_live if self.role == "master" else None
        if self.config.reveal_url:
            try:
                run.publisher = self._publisher(run, LOCAL_PRODUCER if self.role == "local" else MASTER_PRODUCER,
                                                on_live)  # fmt: skip
            except BaseException:
                if run.writer is not None:
                    run.writer.close()
                raise
        with self._lock:
            self._run = run
        logger.info("reveal-locust: run %s started (%s)%s%s", run_id, self.role,
                    f", live to {self.config.reveal_url}" if self.config.reveal_url else "",
                    f", ingest to {run.writer.path}" if run.writer else "")  # fmt: skip
        if self.role == "master":
            for client in list(self._master().clients.all):
                self._send_run(str(client.id), run)
        if self.config.signalpilot_url:
            sp = SignalPilotClient(self.config.signalpilot_url, self.config.signalpilot_token)
            try:
                run.signalpilot_run = sp.start(ctx)
            except ApiError as e:
                self._fail(f"SignalPilot was not told that run {run_id} started: {e}")
            else:
                logger.info("reveal-locust: SignalPilot is watching run %s in namespace %s", run_id,
                            self.config.namespace)  # fmt: skip

    def on_request(
        self,
        request_type: str,
        name: str,
        response_time: float,
        response_length: int,
        response: Any = None,
        exception: BaseException | None = None,
        start_time: float | None = None,
        **_: Any,
    ) -> None:
        run = self._run
        if run is None and not self._waiting_for_run:
            if self._join_error is not None:
                self._unrecorded += 1
            return
        users = getattr(self.runner, "user_count", None)
        rec = record_from_locust(
            name=name,
            response_time=response_time,
            response_length=response_length,
            response=response,
            exception=exception,
            start_time=start_time,
            users=users if isinstance(users, int) else None,
            generator=run.producer if run is not None and self.role == "worker" else None,
        )
        if run is None:
            with self._lock:
                if self._run is None:
                    if len(self._pending) < MAX_PENDING_RECORDS:
                        self._pending.append(rec)
                    else:
                        self._pending_dropped += 1
                    return
                run = self._run
            rec = _with_generator(rec, run.producer)
        self._record(run, rec)

    def _record(self, run: _Run, rec: IngestRecord) -> None:
        run.rollup.add(rec)
        if run.writer is not None:
            run.writer.write(rec)
        if run.publisher is not None:
            run.publisher.offer(rec)

    def on_test_stop(self, environment: Environment, **_: Any) -> None:
        if self.role == "worker":
            self._finish_worker()
            return
        self._stop_run()

    def on_quitting(self, environment: Environment, **_: Any) -> None:
        """Locust reads its exit code right after ``quitting`` and fires ``test_stop`` only later, so a test
        that is still running (Ctrl-C, SIGTERM) is stopped here: users first, then the drain."""
        if self._run is not None:
            self.runner.stop()  # stops the users and fires test_stop, which drains
        if self.role == "worker":
            self._finish_worker()
            for t in list(self._drains.values()):
                t.join()
            return
        self._stop_run()

    def _stop_run(self) -> None:
        ended = datetime.now(timezone.utc)
        with self._stop_lock:  # a quitting that interrupts a draining test_stop waits for it
            with self._lock:
                run = self._run
                self._run = None
            if run is None:
                return
            if self.role == "master":
                summaries, workers_ok = self._collect_workers(run)
            else:
                summaries, workers_ok = run.rollup.summary(), True
            error: str | None = None
            if run.publisher is not None:
                result = run.publisher.finish(run.config.drain_timeout_s, finish_run=workers_ok)
                self.last_result = result
                if self.role == "master":
                    frames = sum(int(d.get("frames", 0)) for d in self._done.values())
                    records = sum(int(d.get("records", 0)) for d in self._done.values())
                    source = f"from {len(self._done)} worker(s)"
                else:
                    frames, records = result.stats.frames_sent, result.stats.records_spooled
                    source = "from this process"
                if not result.drained:
                    kept = result.spool_dir
                    error = (f"Reveal live run {run.run_id} was not finished: {result.error}. Frames are kept in "
                             f"{kept}; send them with: reveal-locust replay {kept}")  # fmt: skip
                elif not workers_ok:
                    error = (f"Reveal live run {run.run_id} was not finished because not every worker delivered its "
                             "frames. Send the workers' spools with reveal-locust replay on their hosts, then finish "
                             f"the run with: reveal-locust replay {result.spool_dir}")  # fmt: skip
                else:
                    logger.info("reveal-locust: run %s finished in Reveal as report %s (%d frames, %d records %s)",
                                run.run_id, result.report_id, frames, records, source)  # fmt: skip
                if result.stats.records_dropped:
                    self._fail(f"{result.stats.records_dropped} records of run {run.run_id} were dropped (buffer or "
                               "spool full)")  # fmt: skip
            if run.writer is not None:
                run.writer.close()
                logger.info("reveal-locust: wrote %d records to %s", run.writer.records, run.writer.path)
            if summaries:
                logger.info("%s", format_summary(summaries))
            if run.signalpilot_run is not None and self.config.signalpilot_url:
                sp = SignalPilotClient(self.config.signalpilot_url, self.config.signalpilot_token)
                try:
                    analysis = sp.end(run.signalpilot_run, ended)
                except ApiError as e:
                    self._fail(f"SignalPilot was not told that run {run.run_id} ended: {e}")
                else:
                    logger.info("reveal-locust: SignalPilot analysis %s started for run %s", analysis, run.run_id)
            if error is not None:
                self._fail(error)

    def _fail(self, message: str) -> None:
        """Logs an integration failure and makes Locust exit with code 2 (unless an exit code is already set)."""
        logger.error("reveal-locust: %s", message)
        if self.environment.process_exit_code is None:
            self.environment.process_exit_code = 2

    # -- abort -------------------------------------------------------------------------------
    def _on_publisher_abort(self, reason: str) -> None:
        if self.role == "worker":
            run = self._run
            logger.error("reveal-locust: Reveal asked to abort the test: %s (telling the master)", reason)
            self.runner.send_message(MSG_ABORT, {"run_id": run.run_id if run else None,
                                                 "producer": self._producer_id(), "reason": reason})  # fmt: skip
            return
        self._abort(reason)

    def _on_worker_abort(self, environment: Environment, msg: Any, **_: Any) -> None:
        data = msg.data or {}
        self._abort(f"{data.get('reason')} (reported by worker {data.get('producer')})")

    def _abort(self, reason: str) -> None:
        if self._abort_requested:
            return
        self._abort_requested = True
        logger.error("reveal-locust: Reveal asked to abort the test, stopping Locust: %s", reason)
        if self.environment.process_exit_code is None:
            self.environment.process_exit_code = 1
        headless = bool(_opt(self.environment.parsed_options, "headless"))
        target = self.runner.quit if headless else self.runner.stop
        threading.Thread(target=target, name="reveal-locust-abort", daemon=True).start()

    # -- master ------------------------------------------------------------------------------
    def _send_run(self, client_id: str, run: _Run) -> None:
        live = run.publisher.live_id if run.publisher is not None else None
        self._workers.add(client_id)
        self.runner.send_message(
            MSG_RUN,
            {"run_context": run.run_context, "live_id": live, "config": run.config.to_message()},
            client_id=client_id,
        )

    def _broadcast_live(self, live_id: str) -> None:
        run = self._run
        if run is None:
            return
        for client_id in sorted(self._workers):
            self.runner.send_message(MSG_LIVE, {"run_id": run.run_id, "live_id": live_id}, client_id=client_id)

    def _on_hello(self, environment: Environment, msg: Any, **_: Any) -> None:
        run = self._run
        if run is not None:
            self._send_run(str(msg.node_id), run)

    def _on_done(self, environment: Environment, msg: Any, **_: Any) -> None:
        data = dict(msg.data or {})
        run = self._run
        if run is not None and data.get("run_id") not in (None, run.run_id):
            return
        self._done[str(msg.node_id)] = data
        self._done_event.set()

    def _connected(self) -> set[str]:
        return {str(c.id) for c in self._master().clients.all if c.state != STATE_MISSING}

    def _collect_workers(self, run: _Run) -> tuple[list[LabelSummary], bool]:
        """Asks every connected worker to deliver its frames and waits for their reports. The second value is
        whether every worker of the run delivered everything, so the run can be finished."""
        expected = self._workers & self._connected()
        self._expected = set(expected)
        for client_id in sorted(expected):
            self.runner.send_message(MSG_FLUSH, {"run_id": run.run_id}, client_id=client_id)
        wait_s = run.config.drain_timeout_s + MASTER_WAIT_MARGIN_S
        deadline = time.monotonic() + wait_s
        while (waiting := (expected & self._connected()) - set(self._done)) and time.monotonic() < deadline:
            self._done_event.wait(min(0.5, max(0.0, deadline - time.monotonic())))
            self._done_event.clear()
        ok = True
        left = sorted(self._workers - set(self._done) - (expected & self._connected()))
        if left:
            ok = False
            self._fail(f"worker(s) {', '.join(left)} left during run {run.run_id} without reporting; their frames "
                       "may be missing")  # fmt: skip
        if waiting:
            ok = False
            self._fail(f"no flush report from worker(s) {', '.join(sorted(waiting))} within {wait_s:.0f} s")
        merged: dict[str, LabelSummary] = {}
        for client_id, data in sorted(self._done.items()):
            if not data.get("drained", False):
                ok = False
                self._fail(f"worker {client_id} did not deliver every frame of run {run.run_id}: {data.get('error')}"
                           + (f"; they are kept in {data['spool_dir']} on that worker" if data.get("spool_dir")
                              else ""))  # fmt: skip
            if int(data.get("dropped", 0)):
                self._fail(f"worker {client_id} dropped {int(data['dropped'])} records of run {run.run_id}")
            for doc in data.get("summary", []):
                s = LabelSummary.from_json(doc)
                if s.label in merged:
                    merged[s.label].merge(s)
                else:
                    merged[s.label] = s
        return [merged[k] for k in sorted(merged)], ok

    # -- worker ------------------------------------------------------------------------------
    def _on_run(self, environment: Environment, msg: Any, **_: Any) -> None:
        data = msg.data or {}
        if data.get("inactive"):  # the master has no reveal-locust options
            with self._lock:
                self._pending, self._pending_dropped, self._waiting_for_run = [], 0, False
            return
        ctx = data.get("run_context")
        if not isinstance(ctx, dict) or not ctx.get("run_id"):
            raise ValueError(f"reveal-locust: run message from the master has no Run Context: {str(data)[:200]}")
        with self._lock:
            current = self._run
        if current is not None:
            if current.run_id == ctx["run_id"]:
                if data.get("live_id") and current.publisher is not None:
                    current.publisher.set_live_id(str(data["live_id"]))
                return
            self._finish_worker()
        producer = self._producer_id()
        run_id = str(ctx["run_id"])
        try:
            run = self._join(ctx, data, producer)
        except Exception as e:
            message = f"worker {producer} could not join run {run_id}: {type(e).__name__}: {e}"
            logger.error("reveal-locust: %s", message)
            with self._lock:
                self._join_error = message
                self._unrecorded += len(self._pending) + self._pending_dropped
                self._pending, self._pending_dropped, self._waiting_for_run = [], 0, False
            return
        with self._lock:
            pending, self._pending = self._pending, []
            run.dropped_before_run, self._pending_dropped = self._pending_dropped, 0
            self._waiting_for_run = False
            self._run = run
        for rec in pending:
            self._record(run, _with_generator(rec, producer))
        if run.dropped_before_run:
            logger.error("reveal-locust: dropped %d records seen before the master sent run %s",
                         run.dropped_before_run, run.run_id)  # fmt: skip
        logger.info("reveal-locust: worker %s joined run %s", producer, run.run_id)

    def _join(self, ctx: dict[str, Any], data: Mapping[str, Any], producer: str) -> _Run:
        cfg = Config.from_message(data.get("config") or {}, project=str(ctx.get("project")))
        run = _Run(run_id=str(ctx["run_id"]), run_context=ctx, config=cfg, producer=producer)
        if cfg.ingest_out:
            run.writer = IngestWriter(self._ingest_target(cfg.ingest_out, run.run_id, producer), ctx)
        try:
            if cfg.reveal_url:
                run.publisher = self._publisher(run, producer, None)
                if data.get("live_id"):
                    run.publisher.set_live_id(str(data["live_id"]))
        except BaseException:
            if run.writer is not None:
                run.writer.close()
            raise
        return run

    def _on_live(self, environment: Environment, msg: Any, **_: Any) -> None:
        data = msg.data or {}
        run = self._run
        if run is not None and run.publisher is not None and data.get("run_id") == run.run_id:
            run.publisher.set_live_id(str(data["live_id"]))

    def _finish_worker(self) -> None:
        """Hands the current run to a draining thread, so Locust's message loop (heartbeats) keeps running."""
        with self._lock:
            run = self._run
            self._run = None
            self._waiting_for_run = False
        if run is None:
            return
        t = threading.Thread(target=self._drain_worker, args=(run,), name="reveal-locust-drain", daemon=True)
        self._drains[run.run_id] = t
        t.start()

    def _drain_worker(self, run: _Run) -> None:
        payload: dict[str, Any] = {"run_id": run.run_id, "producer": run.producer, "drained": True, "error": None,
                                   "records": 0, "frames": 0, "dropped": run.dropped_before_run,
                                   "summary": []}  # fmt: skip
        try:
            self._drain_worker_into(run, payload)
        except Exception as e:
            payload.update(drained=False, error=f"finishing run {run.run_id} on worker {run.producer} failed: "
                                                f"{type(e).__name__}: {e}")  # fmt: skip
            logger.error("reveal-locust: %s", payload["error"])
        self._done_payloads[run.run_id] = payload

    def _drain_worker_into(self, run: _Run, payload: dict[str, Any]) -> None:
        if run.publisher is not None:
            result = run.publisher.finish(run.config.drain_timeout_s)
            self.last_result = result
            payload.update(drained=result.drained, error=result.error, records=result.stats.records_spooled,
                           frames=result.stats.frames_sent,
                           dropped=run.dropped_before_run + result.stats.records_dropped,
                           spool_dir=str(result.spool_dir) if result.spool_dir else None)  # fmt: skip
            if not result.drained:
                logger.error("reveal-locust: worker %s kept undelivered frames of run %s in %s: %s", run.producer,
                             run.run_id, result.spool_dir, result.error)  # fmt: skip
            if result.stats.records_dropped:
                logger.error("reveal-locust: worker %s dropped %d records of run %s (buffer or spool full)",
                             run.producer, result.stats.records_dropped, run.run_id)  # fmt: skip
        if run.writer is not None:
            run.writer.close()
            logger.info("reveal-locust: wrote %d records to %s", run.writer.records, run.writer.path)
        payload["summary"] = [s.to_json() for s in run.rollup.summary()]

    def _on_flush(self, environment: Environment, msg: Any, **_: Any) -> None:
        run_id = str((msg.data or {}).get("run_id"))
        self.runner.stop()  # fires test_stop (and so _finish_worker) if users are still running
        self._finish_worker()
        threading.Thread(target=self._report_done, args=(run_id,), name="reveal-locust-report", daemon=True).start()

    def _report_done(self, run_id: str) -> None:
        drain = self._drains.pop(run_id, None)
        if drain is not None:
            drain.join()
        payload = self._done_payloads.pop(run_id, None)
        if payload is None:  # this worker never had the run
            with self._lock:
                lost = len(self._pending) + self._pending_dropped + self._unrecorded
                self._pending, self._pending_dropped, self._unrecorded = [], 0, 0
                self._waiting_for_run = False
                error = self._join_error or (
                    f"{lost} records were recorded before run {run_id} reached this worker" if lost else None
                )
                self._join_error = None
            payload = {"run_id": run_id, "producer": self._producer_id(), "drained": error is None, "error": error,
                       "records": 0, "frames": 0, "dropped": lost, "summary": []}  # fmt: skip
        self.runner.send_message(MSG_DONE, payload)


def _with_generator(rec: IngestRecord, producer: str | None) -> IngestRecord:
    if producer is None or rec.g == producer:
        return rec
    return IngestRecord(t=rec.t, e=rec.e, l=rec.l, s=rec.s, c=rec.c, m=rec.m, b=rec.b, sb=rec.sb, u=rec.u,
                        tid=rec.tid, g=producer, lat=rec.lat, con=rec.con)  # fmt: skip


_registered: set[int] = set()


def _answer_inactive(master: MasterRunner) -> None:
    """Workers import reveal_locust too and ask for the run; tell them there is none."""

    def on_hello(environment: Environment, msg: Any, **_: Any) -> None:
        master.send_message(MSG_RUN, {"inactive": True}, client_id=msg.node_id)

    master.register_message(MSG_HELLO, on_hello)


def register(events: Events | None = None) -> None:
    """Adds the command-line options and attaches a :class:`RevealLocust` when Locust initialises. Idempotent."""
    ev = events or default_events
    if id(ev) in _registered:
        return
    _registered.add(id(ev))

    def on_parser(parser: Any, **_: Any) -> None:
        add_arguments(parser)

    def on_init(environment: Environment, **_: Any) -> None:
        if environment.parsed_options is None:
            return
        try:
            config = config_from_options(environment.parsed_options)
        except ConfigError as e:
            raise SystemExit(f"reveal-locust: {e}") from e
        runner = environment.runner
        if not config.active and isinstance(runner, MasterRunner):
            _answer_inactive(runner)
            return
        if not config.active and not isinstance(runner, WorkerRunner):
            return
        RevealLocust(environment, config)

    ev.init_command_line_parser.add_listener(on_parser)  # type: ignore[no-untyped-call]
    ev.init.add_listener(on_init)  # type: ignore[no-untyped-call]
