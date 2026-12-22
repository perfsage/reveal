"""End-to-end: real headless Locust processes against a local target and the fake Reveal server."""

from __future__ import annotations

import gzip
import hashlib
import inspect
import json
import socket
import subprocess
import sys
import threading
import time
from collections import Counter
from collections.abc import Iterator
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any

import pytest
from locust.env import Environment

from fake_reveal import FakeReveal
from helpers import assert_ingest_lines, assert_valid

LOCUST = str(Path(sys.executable).parent / "locust")

LOCUSTFILE = """
import reveal_locust  # noqa: F401
from locust import HttpUser, constant_throughput, task


class Shopper(HttpUser):
    wait_time = constant_throughput(10)

    @task(3)
    def home(self):
        self.client.get("/")

    @task(1)
    def broken(self):
        self.client.get("/fail")
"""

SHAPE_LOCUSTFILE = (
    LOCUSTFILE
    + """

from locust import LoadTestShape


class QuickShape(LoadTestShape):
    def tick(self):
        return (4, 4.0) if self.get_run_time() < 4 else None
"""
)


class Target(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, format: str, *args: Any) -> None:
        pass

    def do_GET(self) -> None:
        status = 503 if self.path.startswith("/fail") else 200
        body = b"ok" if status == 200 else b"unavailable"
        self.send_response(status)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


@pytest.fixture
def target() -> Iterator[str]:
    server = ThreadingHTTPServer(("127.0.0.1", 0), Target)
    server.daemon_threads = True
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    yield f"http://127.0.0.1:{server.server_address[1]}"
    server.shutdown()
    server.server_close()


@pytest.fixture
def fake() -> Iterator[FakeReveal]:
    f = FakeReveal(token="ingest-token").start()
    yield f
    f.stop()


def free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


def run_locust(args: list[str], cwd: Path, timeout: float = 90) -> subprocess.CompletedProcess[str]:
    return subprocess.run([LOCUST, *args], cwd=cwd, capture_output=True, text=True, timeout=timeout, check=False)


def common(lf: Path, target: str, fake: FakeReveal, tmp_path: Path) -> list[str]:
    return ["-f", str(lf), "--headless", "-H", target, "--exit-code-on-error", "0",
            "--reveal-url", fake.url, "--reveal-token", "ingest-token", "--reveal-project", "e2e",
            "--reveal-spool-dir", str(tmp_path / "spool"), "--reveal-drain-timeout", "20"]  # fmt: skip


def read_ndjson(path: Path) -> list[dict[str, Any]]:
    raw = path.read_bytes()
    if path.name.endswith(".gz"):
        raw = gzip.decompress(raw)
    return assert_ingest_lines(raw.decode("utf-8").splitlines())


def key(r: dict[str, Any]) -> tuple[Any, ...]:
    return (r["t"], r["e"], r["l"], r["s"], r.get("c"), r.get("g"))


def assert_contiguous(fake: FakeReveal, producer: str) -> None:
    seqs = [f.seq for f in fake.frames_of(producer)]
    assert seqs == list(range(len(seqs))), f"{producer}: {seqs}"


def test_local_run_writes_ndjson_and_streams_frames(tmp_path: Path, target: str, fake: FakeReveal) -> None:
    lf = tmp_path / "locustfile.py"
    lf.write_text(LOCUSTFILE)
    out = tmp_path / "out" / "results.ndjson"
    proc = run_locust([*common(lf, target, fake, tmp_path), "-u", "5", "-r", "5", "-t", "5s",
                       "--reveal-ingest-out", str(out), "--reveal-tags", "suite=e2e"], tmp_path)  # fmt: skip
    log = proc.stdout + proc.stderr
    assert proc.returncode == 0, log
    assert not fake.state.errors, fake.state.errors

    docs = read_ndjson(out)
    header, records = docs[0], docs[1:]
    run = header["run"]
    assert_valid("run-context/1.0", run)
    assert run["generator"]["tool"] == "locust"
    if "parsed_locustfiles" in inspect.signature(Environment.__init__).parameters:  # Locust >= 2.31
        assert (
            run["generator"]["plan_hash"]
            == "sha256:" + hashlib.sha256(b"locustfile.py\0" + lf.read_bytes() + b"\0").hexdigest()
        )
    else:
        assert "plan_hash" not in run["generator"]
    assert run["load_profile"]["target_users"] == 5
    assert run["load_profile"]["spawn_rate"] == 5
    assert run["load_profile"]["run_time_s"] == 5
    assert run["load_profile"]["user_classes"] == ["Shopper"]
    assert run["sut"]["base_urls"] == [target]
    assert run["tags"] == {"suite": "e2e"}
    assert fake.state.created == [run]

    assert fake.producers() == {"0"}
    assert_contiguous(fake, "0")
    assert len(fake.frames_of("0")) >= 3
    live = fake.records("0")
    assert len(records) > 50
    assert Counter(map(key, live)) == Counter(map(key, records))
    assert {r["l"] for r in records} == {"/", "/fail"}
    assert all(r["s"] is False and r["c"] == "503" and r["m"].startswith("HTTPError") for r in records
               if r["l"] == "/fail")  # fmt: skip
    assert all(r["s"] is True and r["c"] == "200" and r["b"] == 2 for r in records if r["l"] == "/")
    assert all(0 <= r["u"] <= 5 and "g" not in r for r in records)

    assert len(fake.state.finished) == 1
    assert fake.state.finished[0][1] >= max(f.received_at for f in fake.frames_of("0"))
    assert not list((tmp_path / "spool").rglob("frame-*"))
    assert "reveal-locust summary" in log
    assert f"finished in Reveal as report report-live-{run['run_id']}" in log
    assert "ingest-token" not in log


def test_distributed_run_one_producer_per_worker(tmp_path: Path, target: str, fake: FakeReveal) -> None:
    lf = tmp_path / "locustfile.py"
    lf.write_text(LOCUSTFILE)
    port = free_port()
    out = tmp_path / "out" / "results.ndjson.gz"
    worker_cmd = [LOCUST, "-f", str(lf), "--worker", "--master-host", "127.0.0.1", "--master-port", str(port)]
    workers = [
        subprocess.Popen(worker_cmd, cwd=tmp_path, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
        for _ in range(2)
    ]
    try:
        proc = run_locust([*common(lf, target, fake, tmp_path), "--master", "--expect-workers", "2",
                           "--master-bind-host", "127.0.0.1", "--master-bind-port", str(port),
                           "-u", "6", "-r", "6", "-t", "5s", "--reveal-ingest-out", str(out)], tmp_path)  # fmt: skip
        worker_logs = [w.communicate(timeout=60)[0] for w in workers]
    finally:
        for w in workers:
            if w.poll() is None:
                w.kill()
    log = proc.stdout + proc.stderr
    assert proc.returncode == 0, log + "\n".join(worker_logs)
    assert not fake.state.errors, fake.state.errors
    assert all(w.returncode == 0 for w in workers), worker_logs

    assert len(fake.state.created) == 1
    run = fake.state.created[0]
    assert run["load_profile"]["target_users"] == 6
    assert len(run["generator"]["hosts"]) == 2
    producers = fake.producers()
    assert producers == {h["id"] for h in run["generator"]["hosts"]}
    total = 0
    for producer in producers:
        assert_contiguous(fake, producer)
        live = fake.records(producer)
        assert live and all(r["g"] == producer and 0 <= r["u"] <= 6 for r in live)
        path = out.with_name(f"results.{producer}.ndjson.gz")
        docs = read_ndjson(path)
        assert docs[0]["run"]["run_id"] == run["run_id"]
        assert Counter(map(key, docs[1:])) == Counter(map(key, live))
        total += len(live)
    assert len(fake.state.finished) == 1
    assert fake.state.finished[0][1] >= max(f.received_at for f in fake.state.frames)
    assert not list((tmp_path / "spool").rglob("frame-*"))
    assert "reveal-locust summary" in log
    summary_lines = [ln for ln in log.splitlines() if ln.startswith(("/ ", "/fail "))]
    assert sum(int(ln.split()[1]) for ln in summary_lines) == total
    assert f"{total} records from 2 worker(s)" in log


def test_abort_in_ack_stops_a_local_run(tmp_path: Path, target: str, fake: FakeReveal) -> None:
    lf = tmp_path / "locustfile.py"
    lf.write_text(LOCUSTFILE)
    fake.state.abort_at[("0", 1)] = "p99 above 800 ms for 3 min"
    started = time.monotonic()
    proc = run_locust([*common(lf, target, fake, tmp_path), "-u", "2", "-r", "2", "-t", "60s"], tmp_path)
    elapsed = time.monotonic() - started
    log = proc.stdout + proc.stderr
    assert elapsed < 30, log
    assert proc.returncode == 1, log
    assert "Reveal asked to abort the test, stopping Locust: p99 above 800 ms for 3 min" in log
    assert len(fake.state.finished) == 1
    assert not fake.state.errors


def test_abort_from_a_worker_stops_the_distributed_run(tmp_path: Path, target: str, fake: FakeReveal) -> None:
    lf = tmp_path / "locustfile.py"
    lf.write_text(LOCUSTFILE)
    port = free_port()

    class AbortAnyProducer(dict[tuple[str, int], str]):
        def get(self, k: tuple[str, int], default: Any = None) -> Any:  # type: ignore[override]
            return "error budget exhausted" if k[1] == 1 else default

    fake.state.abort_at = AbortAnyProducer()
    worker = subprocess.Popen([LOCUST, "-f", str(lf), "--worker", "--master-port", str(port)], cwd=tmp_path,
                              stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)  # fmt: skip
    started = time.monotonic()
    try:
        proc = run_locust([*common(lf, target, fake, tmp_path), "--master", "--expect-workers", "1",
                           "--master-bind-port", str(port), "-u", "2", "-r", "2", "-t", "60s"], tmp_path)  # fmt: skip
        worker_log = worker.communicate(timeout=60)[0]
    finally:
        if worker.poll() is None:
            worker.kill()
    elapsed = time.monotonic() - started
    log = proc.stdout + proc.stderr
    assert elapsed < 40, log
    assert proc.returncode == 1, log + worker_log
    assert "error budget exhausted (reported by worker" in log
    assert len(fake.state.finished) == 1
    assert not fake.state.errors


def test_load_test_shape_and_signalpilot_notification(tmp_path: Path, target: str, fake: FakeReveal) -> None:
    lf = tmp_path / "locustfile.py"
    lf.write_text(SHAPE_LOCUSTFILE)
    proc = run_locust([*common(lf, target, fake, tmp_path), "--signalpilot-url", fake.url,
                       "--signalpilot-token", "ingest-token", "--signalpilot-namespace", "shop",
                       "--reveal-release", "2.4.0"], tmp_path)  # fmt: skip
    log = proc.stdout + proc.stderr
    assert proc.returncode == 0, log
    assert not fake.state.errors, fake.state.errors
    (started,) = fake.state.loadtest_started
    assert_valid("loadtest-start/0", started)
    assert started["sut"]["k8s"]["namespace"] == "shop"
    lp = started["load_profile"]
    assert lp["executor"] == "locust:LoadTestShape"
    assert lp["shape_class"] == "QuickShape"
    assert "target_users" not in lp
    assert started["release"]["version"] == "2.4.0"
    assert fake.state.created[0]["run_id"] == started["run_id"]
    ((run_id, body),) = fake.state.loadtest_ended
    assert run_id == started["run_id"]
    assert body is not None and body["end"] >= started["window"]["start"]
    assert len(fake.state.finished) == 1
    assert fake.records("0")
    assert json.dumps(started).find("ingest-token") == -1
