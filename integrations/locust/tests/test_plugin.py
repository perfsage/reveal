from __future__ import annotations

import logging
import time
from datetime import datetime, timedelta, timezone
from pathlib import Path

import pytest
from locust import HttpUser, LoadTestShape, constant, task
from locust.argument_parser import get_empty_argument_parser, setup_parser_arguments
from locust.env import Environment

from fake_reveal import FakeReveal
from reveal_locust.plugin import (
    Config,
    ConfigError,
    RevealLocust,
    add_arguments,
    config_from_options,
    default_spool_dir,
    format_summary,
    ingest_path,
    locust_settings,
)
from reveal_locust.rollup import Rollup


def parse(args: list[str], env: dict[str, str] | None = None, monkeypatch: pytest.MonkeyPatch | None = None) -> Config:
    if env and monkeypatch:
        for k, v in env.items():
            monkeypatch.setenv(k, v)
    parser = get_empty_argument_parser()
    setup_parser_arguments(parser)
    add_arguments(parser)
    return config_from_options(parser.parse_args(args))


def test_defaults_mean_inactive(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> None:
    for k in ("REVEAL_URL", "REVEAL_INGEST_OUT", "REVEAL_PROJECT", "SIGNALPILOT_URL"):
        monkeypatch.delenv(k, raising=False)
    monkeypatch.chdir(tmp_path)
    cfg = parse([])
    assert not cfg.active
    assert cfg.project == tmp_path.name
    assert cfg.drain_timeout_s == 30.0
    assert cfg.spool_dir == default_spool_dir()


def test_command_line_options(tmp_path: Path) -> None:
    cfg = parse([
        "--reveal-url", "http://reveal:8000", "--reveal-token", "t0k",
        "--reveal-ingest-out", str(tmp_path / "r.ndjson"),
        "--reveal-project", "shop", "--reveal-scenario", "browse", "--reveal-environment", "staging",
        "--reveal-release", "1.2.3", "--reveal-run-id", "01FIXED", "--reveal-tags", "team=perf, tier=web",
        "--reveal-spool-dir", str(tmp_path / "spool"), "--reveal-drain-timeout", "5", "--reveal-ignore-abort",
        "--signalpilot-url", "http://sp:8080", "--signalpilot-token", "sp", "--signalpilot-namespace", "shop",
        "--signalpilot-context", "kind", "--signalpilot-workloads", "deploy/api,deploy/web",
    ])  # fmt: skip
    assert cfg.active
    assert cfg.reveal_url == "http://reveal:8000"
    assert cfg.reveal_token == "t0k"
    assert cfg.ingest_out == str(tmp_path / "r.ndjson")
    assert (cfg.project, cfg.scenario, cfg.environment, cfg.release) == ("shop", "browse", "staging", "1.2.3")
    assert cfg.run_id == "01FIXED"
    assert cfg.tags == {"team": "perf", "tier": "web"}
    assert cfg.spool_dir == tmp_path / "spool"
    assert cfg.drain_timeout_s == 5.0
    assert cfg.ignore_abort
    assert (cfg.signalpilot_url, cfg.signalpilot_token, cfg.namespace) == ("http://sp:8080", "sp", "shop")
    assert (cfg.k8s_context, cfg.workloads) == ("kind", ["deploy/api", "deploy/web"])


def test_environment_variables(monkeypatch: pytest.MonkeyPatch) -> None:
    cfg = parse(
        [],
        {"REVEAL_URL": "https://r", "REVEAL_TOKEN": "x", "REVEAL_PROJECT": "p", "REVEAL_IGNORE_ABORT": "true",
         "SIGNALPILOT_URL": "http://sp", "SIGNALPILOT_NAMESPACE": "ns"},
        monkeypatch,
    )  # fmt: skip
    assert (cfg.reveal_url, cfg.reveal_token, cfg.project, cfg.ignore_abort) == ("https://r", "x", "p", True)
    assert (cfg.signalpilot_url, cfg.namespace) == ("http://sp", "ns")


@pytest.mark.parametrize(
    ("args", "message"),
    [
        (["--signalpilot-url", "http://sp"], r"--signalpilot-namespace"),
        (["--reveal-tags", "novalue"], r"--reveal-tags.*'novalue'.*key=value"),
        (["--reveal-url", "reveal:8000"], r"--reveal-url.*http:// or https://"),
        (["--reveal-drain-timeout", "-1"], r"--reveal-drain-timeout.*-1"),
        (["--reveal-ingest-out", "x.csv"], r"--reveal-ingest-out.*x\.csv.*\.ndjson"),
    ],
)
def test_invalid_options_raise(args: list[str], message: str, monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.delenv("SIGNALPILOT_NAMESPACE", raising=False)
    with pytest.raises(ConfigError, match=message):
        parse(args)


def test_ingest_path_placeholders_and_worker_suffix() -> None:
    assert ingest_path("out/r.ndjson", "01R", None) == Path("out/r.ndjson")
    assert ingest_path("out/{run_id}.ndjson.gz", "01R", None) == Path("out/01R.ndjson.gz")
    assert ingest_path("out/r.ndjson.zst", "01R", "host_ab:1") == Path("out/r.host_ab_1.ndjson.zst")
    assert ingest_path("out/{producer}-{run_id}.ndjson", "01R", "w1") == Path("out/w1-01R.ndjson")
    assert ingest_path("out/{producer}.ndjson", "01R", None) == Path("out/0.ndjson")


class WebsiteUser(HttpUser):
    host = "http://127.0.0.1:1"
    wait_time = constant(1)

    @task
    def index(self) -> None:
        self.client.get("/")


class StepShape(LoadTestShape):
    def tick(self) -> tuple[int, float] | None:
        return (10, 2.0) if self.get_run_time() < 30 else None


def test_locust_settings_from_a_local_environment(tmp_path: Path) -> None:
    lf = tmp_path / "locustfile.py"
    lf.write_text("# test\n")
    parser = get_empty_argument_parser()
    setup_parser_arguments(parser)
    add_arguments(parser)
    opts = parser.parse_args(["-f", str(lf), "-u", "20", "-r", "4", "-t", "90s", "-H", "http://sut:8080"])
    env = Environment(user_classes=[WebsiteUser], host="http://sut:8080", parsed_options=opts)
    env.parsed_locustfiles = [str(lf)]  # Locust >= 2.31 sets this from -f
    env.create_local_runner()
    s = locust_settings(env)
    assert s.host == "http://sut:8080"
    assert (s.users, s.spawn_rate, s.run_time_s) == (20, 4.0, 90)
    assert s.shape_class is None
    assert s.user_classes == ["WebsiteUser"]
    assert s.plan_hash is not None and s.plan_hash.startswith("sha256:")
    assert s.generator_hosts and s.generator_hosts[0]["id"]


def test_no_plan_hash_when_locust_does_not_report_its_locustfiles(caplog: pytest.LogCaptureFixture) -> None:
    caplog.set_level(logging.INFO, logger="reveal_locust")
    env = Environment(user_classes=[WebsiteUser], host="http://sut:8080")
    if hasattr(env, "parsed_locustfiles"):
        del env.parsed_locustfiles  # as on Locust < 2.31
    env.create_local_runner()
    assert locust_settings(env).plan_hash is None
    assert "does not report which locustfiles it loaded (2.31 and later do)" in caplog.text


def test_locust_settings_name_the_shape_class() -> None:
    parser = get_empty_argument_parser()
    setup_parser_arguments(parser)
    opts = parser.parse_args([])
    env = Environment(user_classes=[WebsiteUser], shape_class=StepShape(), parsed_options=opts)
    env.create_local_runner()
    s = locust_settings(env)
    assert s.shape_class == "StepShape"
    assert s.shape_uses_common_options is False
    assert s.plan_hash is None


def test_format_summary_lists_sketch_percentiles() -> None:
    r = Rollup(top_k=1)
    from reveal_locust.ingest import IngestRecord

    for i in range(100):
        r.add(IngestRecord(t=i, e=i + 1, l="/cart", s=i != 5, c="200" if i != 5 else "503"))
    text = format_summary(r.summary())
    assert "/cart" in text
    assert "100" in text and "1.00%" in text
    assert "p95" in text and "p99" in text
    assert "503" in text
    assert "0.5 %" in text


def local_env(args: list[str]) -> tuple[Environment, Config]:
    parser = get_empty_argument_parser()
    setup_parser_arguments(parser)
    add_arguments(parser)
    opts = parser.parse_args(["--headless", *args])
    env = Environment(user_classes=[WebsiteUser], host="http://127.0.0.1:1", parsed_options=opts)
    env.create_local_runner()
    return env, config_from_options(opts)


def fire_request(env: Environment) -> None:
    env.events.request.fire(request_type="GET", name="/", response_time=5, response_length=2, response=None,
                            context={}, exception=None, start_time=time.time())  # fmt: skip


def test_each_test_in_a_process_gets_its_own_results_file(tmp_path: Path) -> None:
    env, cfg = local_env(["--reveal-ingest-out", str(tmp_path / "r.ndjson")])
    RevealLocust(env, cfg)
    for _ in range(2):
        env.events.test_start.fire(environment=env)
        fire_request(env)
        env.events.test_stop.fire(environment=env)
    files = sorted(tmp_path.glob("r*.ndjson"))
    assert len(files) == 2 and tmp_path / "r.ndjson" in files
    assert all(len(f.read_text().splitlines()) == 2 for f in files)


def test_quitting_drains_the_run_before_locust_reads_the_exit_code(tmp_path: Path) -> None:
    env, cfg = local_env(["--reveal-url", "http://127.0.0.1:9", "--reveal-drain-timeout", "0.5",
                          "--reveal-spool-dir", str(tmp_path / "spool")])  # fmt: skip
    RevealLocust(env, cfg)
    env.events.test_start.fire(environment=env)
    fire_request(env)
    env.events.quitting.fire(environment=env)
    assert env.process_exit_code == 2
    assert list((tmp_path / "spool").rglob("frame-*"))


def test_signalpilot_end_is_when_the_load_stopped_not_after_the_drain(tmp_path: Path) -> None:
    fake = FakeReveal().start()
    try:
        env, cfg = local_env(["--reveal-url", "http://127.0.0.1:9", "--reveal-drain-timeout", "1.5",
                              "--reveal-spool-dir", str(tmp_path / "spool"), "--signalpilot-url", fake.url,
                              "--signalpilot-namespace", "shop"])  # fmt: skip
        RevealLocust(env, cfg)
        env.events.test_start.fire(environment=env)
        stopped = datetime.now(timezone.utc)
        env.events.test_stop.fire(environment=env)
        ((_, body),) = fake.state.loadtest_ended
        assert body is not None
        end = datetime.fromisoformat(str(body["end"]).replace("Z", "+00:00"))
        assert end - stopped < timedelta(seconds=0.5)
        assert env.process_exit_code == 2
    finally:
        fake.stop()


def test_quitting_stops_the_users_before_draining(tmp_path: Path) -> None:
    env, cfg = local_env(["--reveal-url", "http://127.0.0.1:9", "--reveal-drain-timeout", "0.5",
                          "--reveal-spool-dir", str(tmp_path / "spool")])  # fmt: skip
    plugin = RevealLocust(env, cfg)
    env.events.test_start.fire(environment=env)
    order: list[str] = []

    def stop() -> None:
        order.append(f"stop (run active: {plugin._run is not None})")
        env.events.test_stop.fire(environment=env)

    env.runner.stop = stop  # type: ignore[method-assign, union-attr]
    env.events.quitting.fire(environment=env)
    assert order == ["stop (run active: True)"]
    assert env.process_exit_code == 2


def test_a_failed_worker_drain_is_reported_as_not_delivered(monkeypatch: pytest.MonkeyPatch) -> None:
    from reveal_locust.plugin import _Run

    env, _ = local_env([])
    plugin = RevealLocust(env, Config())
    run = _Run(run_id="01W", run_context={}, config=Config(), producer="w1")

    def broken_summary() -> list[object]:
        raise OSError("No space left on device")

    monkeypatch.setattr(run.rollup, "summary", broken_summary)
    plugin._drain_worker(run)
    payload = plugin._done_payloads["01W"]
    assert payload["drained"] is False
    assert "No space left on device" in payload["error"]
