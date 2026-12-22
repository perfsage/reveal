from __future__ import annotations

import gzip
import json
import subprocess
import sys
from collections.abc import Iterator
from pathlib import Path

import pytest

from fake_reveal import FakeReveal
from helpers import assert_ingest_lines
from reveal_locust.cli import main
from reveal_locust.client import RevealClient
from reveal_locust.spool import FrameSpool

RUN = {"schema": "perfsage.run-context/1.0", "run_id": "01REPLAY", "project": "p"}


@pytest.fixture
def fake() -> Iterator[FakeReveal]:
    f = FakeReveal(token="tok").start()
    yield f
    f.stop()


def frame(*ts: int) -> bytes:
    return gzip.compress("".join(json.dumps({"t": t, "e": 1, "l": "a", "s": True}) + "\n" for t in ts).encode())


def test_replays_an_owner_spool_creates_and_finishes(fake: FakeReveal, tmp_path: Path,
                                                     capsys: pytest.CaptureFixture[str]) -> None:  # fmt: skip
    s = FrameSpool.create(tmp_path, "http://127.0.0.1:9", RUN, "0", owner=True)
    s.write(0, frame(1, 2))
    s.write(1, frame(3))
    code = main(["replay", str(tmp_path), "--reveal-url", fake.url, "--reveal-token", "tok", "--timeout", "10"])
    out = capsys.readouterr().out
    assert code == 0, out
    assert [r["t"] for r in fake.records("0")] == [1, 2, 3]
    assert len(fake.state.created) == 1 and len(fake.state.finished) == 1
    assert "01REPLAY" in out and "report-live-01REPLAY" in out
    assert not s.dir.exists()
    assert not fake.state.errors


def test_worker_spools_are_sent_then_the_run_is_refinalised(fake: FakeReveal, tmp_path: Path,
                                                            monkeypatch: pytest.MonkeyPatch) -> None:  # fmt: skip
    live = RevealClient(fake.url, "tok").create_run(RUN)
    for producer, ts in (("w1", (10, 11)), ("w2", (20,))):
        s = FrameSpool.create(tmp_path, fake.url, RUN, producer, owner=False)
        s.set_live_id(live)
        s.write(0, frame(*ts))
    monkeypatch.setenv("REVEAL_TOKEN", "tok")
    assert main(["replay", str(tmp_path), "--timeout", "10", "--finish"]) == 0
    assert fake.producers() == {"w1", "w2"}
    assert len(fake.state.finished) == 1
    assert not any(tmp_path.iterdir())


def test_without_the_owner_spool_frames_are_sent_but_the_run_stays_open(
    fake: FakeReveal, tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    live = RevealClient(fake.url, "tok").create_run(RUN)
    worker = FrameSpool.create(tmp_path / "worker-host", fake.url, RUN, "w1", owner=False)
    worker.set_live_id(live)
    worker.write(0, frame(1))
    master = FrameSpool.create(tmp_path / "master-host", fake.url, RUN, "master", owner=True)
    master.set_live_id(live)
    args = ["--reveal-token", "tok", "--timeout", "10"]
    assert main(["replay", str(tmp_path / "worker-host"), *args]) == 0
    assert len(fake.records("w1")) == 1 and fake.state.finished == []
    assert "replay the owner's spool" in capsys.readouterr().out
    assert not worker.dir.exists()
    assert main(["replay", str(tmp_path / "master-host"), *args]) == 0
    assert len(fake.state.finished) == 1 and not master.dir.exists()


def test_worker_frames_are_sent_before_the_owner_finishes(fake: FakeReveal, tmp_path: Path) -> None:
    owner = FrameSpool.create(tmp_path, fake.url, RUN, "a-master", owner=True)
    worker = FrameSpool.create(tmp_path, fake.url, RUN, "node-1", owner=False)
    worker.write(0, frame(5, 6))
    assert main(["replay", str(tmp_path), "--reveal-token", "tok", "--timeout", "10"]) == 0
    assert len(fake.records("node-1")) == 2
    assert len(fake.state.finished) == 1
    assert fake.state.finished[0][1] >= fake.frames_of("node-1")[-1].received_at
    assert not owner.dir.exists() and not worker.dir.exists()


def test_spools_are_kept_until_the_run_is_finished(fake: FakeReveal, tmp_path: Path) -> None:
    live = RevealClient(fake.url, "tok").create_run(RUN)
    s = FrameSpool.create(tmp_path, fake.url, RUN, "w1", owner=False)
    s.set_live_id(live)
    s.write(0, frame(1))
    fake.state.finish_failures = 1
    args = ["replay", str(tmp_path), "--reveal-token", "tok", "--timeout", "10", "--finish"]
    assert main(args) == 1
    assert len(fake.records("w1")) == 1 and fake.state.finished == []
    assert s.dir.exists() and FrameSpool.open(s.dir).pending_frames() == 0
    assert main(args) == 0
    assert len(fake.state.finished) == 1 and not s.dir.exists()


def test_a_bad_spool_does_not_stop_the_others(fake: FakeReveal, tmp_path: Path,
                                              capsys: pytest.CaptureFixture[str]) -> None:  # fmt: skip
    bad = tmp_path / "01BAD" / "0"
    bad.mkdir(parents=True)
    (bad / "manifest.json").write_text("{not json")
    good = FrameSpool.create(tmp_path, fake.url, RUN, "0", owner=True)
    good.write(0, frame(1))
    assert main(["replay", str(tmp_path), "--reveal-token", "tok", "--timeout", "10"]) == 1
    assert "Cannot read spool manifest" in capsys.readouterr().err
    assert len(fake.records("0")) == 1 and not good.dir.exists()


def test_a_spool_in_use_is_skipped(fake: FakeReveal, tmp_path: Path, capsys: pytest.CaptureFixture[str]) -> None:
    s = FrameSpool.create(tmp_path, fake.url, RUN, "0", owner=True)
    s.write(0, frame(1))
    assert s.acquire_lock()
    try:
        assert main(["replay", str(tmp_path), "--reveal-token", "tok", "--timeout", "10"]) == 1
    finally:
        s.release_lock()
    assert "in use by a running process" in capsys.readouterr().err
    assert fake.state.frames == [] and s.dir.exists()


def test_an_unwritable_spool_is_reported_not_raised(fake: FakeReveal, tmp_path: Path,
                                                    capsys: pytest.CaptureFixture[str]) -> None:  # fmt: skip
    s = FrameSpool.create(tmp_path, fake.url, RUN, "0", owner=True)
    s.write(0, frame(1))
    s.dir.chmod(0o500)
    try:
        assert main(["replay", str(tmp_path), "--reveal-token", "tok", "--timeout", "10"]) == 1
    finally:
        s.dir.chmod(0o700)
    assert "Run 01REPLAY:" in capsys.readouterr().err


def test_unreachable_reveal_keeps_spools_and_fails(tmp_path: Path, capsys: pytest.CaptureFixture[str]) -> None:
    s = FrameSpool.create(tmp_path, "http://127.0.0.1:9", RUN, "0", owner=True)
    s.write(0, frame(1))
    assert main(["replay", str(tmp_path), "--timeout", "0.5"]) == 1
    assert "not delivered" in capsys.readouterr().err
    assert FrameSpool.open(s.dir).pending_frames() == 1


def test_nothing_to_replay(tmp_path: Path, capsys: pytest.CaptureFixture[str]) -> None:
    assert main(["replay", str(tmp_path)]) == 0
    assert "No reveal-locust spools" in capsys.readouterr().out


def test_locust_outage_then_replay_end_to_end(tmp_path: Path, fake: FakeReveal) -> None:
    import threading
    from http.server import ThreadingHTTPServer

    from test_e2e import LOCUSTFILE, Target

    server = ThreadingHTTPServer(("127.0.0.1", 0), Target)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    lf = tmp_path / "locustfile.py"
    lf.write_text(LOCUSTFILE)
    spool = tmp_path / "spool"
    out = tmp_path / "results.ndjson"
    bin_dir = Path(sys.executable).parent
    try:
        proc = subprocess.run(
            [str(bin_dir / "locust"), "-f", str(lf), "--headless", "-u", "3", "-r", "3", "-t", "3s",
             "-H", f"http://127.0.0.1:{server.server_address[1]}", "--exit-code-on-error", "0",
             "--reveal-url", "http://127.0.0.1:9", "--reveal-spool-dir", str(spool), "--reveal-drain-timeout", "1",
             "--reveal-ingest-out", str(out)],
            cwd=tmp_path, capture_output=True, text=True, timeout=90, check=False,
        )  # fmt: skip
    finally:
        server.shutdown()
        server.server_close()
    log = proc.stdout + proc.stderr
    assert proc.returncode == 2, log
    assert "was not finished" in log and "reveal-locust replay" in log
    assert list(spool.rglob("frame-*.ndjson.gz"))

    replay = subprocess.run(
        [str(bin_dir / "reveal-locust"), "replay", str(spool), "--reveal-url", fake.url, "--timeout", "20"],
        capture_output=True, text=True, timeout=60, check=False, env={"REVEAL_TOKEN": "tok", "PATH": str(bin_dir)},
    )  # fmt: skip
    assert replay.returncode == 0, replay.stdout + replay.stderr
    file_records = assert_ingest_lines(out.read_text().splitlines())[1:]
    assert len(fake.records("0")) == len(file_records) > 0
    assert [f.seq for f in fake.frames_of("0")] == list(range(len(fake.frames_of("0"))))
    assert len(fake.state.created) == 1 and len(fake.state.finished) == 1
    assert not list(spool.rglob("frame-*"))
    assert not fake.state.errors


def test_version_matches_the_package_metadata(capsys: pytest.CaptureFixture[str]) -> None:
    import re
    from importlib.metadata import version

    from reveal_locust import __version__

    pyproject = (Path(__file__).parents[1] / "pyproject.toml").read_text()
    declared = re.search(r'^version = "([^"]+)"$', pyproject, re.MULTILINE)
    assert declared is not None
    assert __version__ == declared.group(1) == version("reveal-locust")
    with pytest.raises(SystemExit) as exit_info:
        main(["--version"])
    assert exit_info.value.code == 0
    assert capsys.readouterr().out.strip() == f"reveal-locust {__version__}"
