"""End-to-end: real headless Locust processes against a local target and the fake Reveal server."""

from __future__ import annotations

import gzip
import hashlib
import inspect
import json
import signal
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


def test_sigterm_with_reveal_down_exits_2_and_keeps_the_spool(tmp_path: Path, target: str) -> None:
    lf = tmp_path / "locustfile.py"
    lf.write_text(LOCUSTFILE)
    spool = tmp_path / "spool"
    out = tmp_path / "results.ndjson"
    proc = subprocess.Popen(
        [LOCUST, "-f", str(lf), "--headless", "-H", target, "-u", "2", "-r", "2", "-t", "60s",
         "--exit-code-on-error", "0", "--reveal-url", f"http://127.0.0.1:{free_port()}",
         "--reveal-spool-dir", str(spool), "--reveal-drain-timeout", "3", "--reveal-ingest-out", str(out)],
        cwd=tmp_path, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
    )  # fmt: skip
    time.sleep(4)
    proc.send_signal(signal.SIGTERM)
    log = proc.communicate(timeout=60)[0]
    assert proc.returncode == 2, log
    assert "was not finished" in log
    assert list(spool.rglob("frame-*.ndjson.gz"))
    # every request Locust counted is in the results file: users stop before the drain. The last
    # "Aggregated" line is Locust's final percentile table, whose last column is the request count.
    (aggregated,) = [ln.split() for ln in log.splitlines() if ln.strip().startswith("Aggregated")][-1:]
    assert len(read_ndjson(out)) - 1 == int(aggregated[-1])


def test_a_run_id_reveal_already_has_fails_the_test(tmp_path: Path, target: str, fake: FakeReveal) -> None:
    from reveal_locust.client import RevealClient

    RevealClient(fake.url, "ingest-token").create_run(
        {"schema": "perfsage.run-context/1.0", "run_id": "01FIXED", "project": "e2e"}
    )
    lf = tmp_path / "locustfile.py"
    lf.write_text(LOCUSTFILE)
    proc = run_locust([*common(lf, target, fake, tmp_path), "-u", "2", "-r", "2", "-t", "3s",
                       "--reveal-run-id", "01FIXED", "--reveal-drain-timeout", "3"], tmp_path)  # fmt: skip
    log = proc.stdout + proc.stderr
    assert proc.returncode == 2, log
    assert "already has a live run for run_id 01FIXED" in log
    assert fake.state.frames == [] and fake.state.finished == []


def start_workers(lf: Path, port: int, n: int, cwd: Path) -> list[subprocess.Popen[str]]:
    cmd = [LOCUST, "-f", str(lf), "--worker", "--master-host", "127.0.0.1", "--master-port", str(port)]
    return [subprocess.Popen(cmd, cwd=cwd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
            for _ in range(n)]  # fmt: skip


def stop_workers(workers: list[subprocess.Popen[str]]) -> list[str]:
    logs = []
    for w in workers:
        try:
            logs.append(w.communicate(timeout=60)[0])
        finally:
            if w.poll() is None:
                w.kill()
    return logs


def master_args(port: int, n: int) -> list[str]:
    return ["--master", "--expect-workers", str(n), "--master-bind-host", "127.0.0.1",
            "--master-bind-port", str(port)]  # fmt: skip


def test_a_worker_that_cannot_join_keeps_the_run_open(tmp_path: Path, target: str, fake: FakeReveal) -> None:
    lf = tmp_path / "locustfile.py"
    lf.write_text(LOCUSTFILE)
    (tmp_path / "blocker").write_text("a file where the results directory should be")
    port = free_port()
    workers = start_workers(lf, port, 1, tmp_path)
    try:
        proc = run_locust([*common(lf, target, fake, tmp_path), *master_args(port, 1), "-u", "2", "-r", "2",
                           "-t", "3s", "--reveal-ingest-out", str(tmp_path / "blocker" / "r.ndjson")],
                          tmp_path)  # fmt: skip
    finally:
        worker_logs = stop_workers(workers)
    log = proc.stdout + proc.stderr
    assert proc.returncode == 2, log + "\n".join(worker_logs)
    assert "did not deliver every frame" in log
    assert fake.state.finished == []
    assert "not finished" in log and "reveal-locust replay" in log
    assert list((tmp_path / "spool").rglob("manifest.json"))
    from reveal_locust.cli import main

    assert main(["replay", str(tmp_path / "spool"), "--reveal-token", "ingest-token", "--timeout", "10"]) == 0
    assert len(fake.state.finished) == 1


def test_a_master_without_reveal_options_leaves_workers_alone(tmp_path: Path, target: str) -> None:
    lf = tmp_path / "locustfile.py"
    lf.write_text(LOCUSTFILE)
    port = free_port()
    workers = start_workers(lf, port, 1, tmp_path)
    try:
        proc = run_locust(["-f", str(lf), "--headless", "-H", target, "--exit-code-on-error", "0",
                           *master_args(port, 1), "-u", "2", "-r", "2", "-t", "3s"], tmp_path)  # fmt: skip
    finally:
        worker_logs = stop_workers(workers)
    log = proc.stdout + proc.stderr + "\n".join(worker_logs)
    assert proc.returncode == 0, log
    assert "Unknown message type" not in log and "reveal-locust" not in log


def test_a_worker_that_leaves_does_not_stall_the_master(tmp_path: Path, target: str, fake: FakeReveal) -> None:
    lf = tmp_path / "locustfile.py"
    lf.write_text(LOCUSTFILE)
    port = free_port()
    workers = start_workers(lf, port, 2, tmp_path)
    started = time.monotonic()
    try:
        master = subprocess.Popen(
            [LOCUST, *common(lf, target, fake, tmp_path), *master_args(port, 2), "-u", "4", "-r", "4", "-t", "8s"],
            cwd=tmp_path, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
        )  # fmt: skip
        time.sleep(4)
        workers[0].kill()
        log = master.communicate(timeout=90)[0]
    finally:
        stop_workers(workers)
    elapsed = time.monotonic() - started
    assert master.returncode == 2, log
    assert elapsed < 25, log
    assert "left during run" in log
    assert fake.state.finished == []
