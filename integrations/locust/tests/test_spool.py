from __future__ import annotations

import json
from pathlib import Path

import pytest

from reveal_locust.spool import MANIFEST_SCHEMA, FrameSpool, find_spools

RUN = {"schema": "perfsage.run-context/1.0", "run_id": "01/RUN", "project": "p"}


def test_create_write_read_delete(tmp_path: Path) -> None:
    s = FrameSpool.create(tmp_path, "http://reveal", RUN, "w:1", owner=True)
    assert s.dir == tmp_path / "01_RUN" / "w_1"
    assert s.oldest() is None and s.newest() is None
    s.write(0, b"a")
    s.write(1, b"bc")
    assert (s.oldest(), s.newest(), s.pending_frames(), s.pending_bytes()) == (0, 1, 2, 3)
    assert s.read(1) == b"bc"
    s.delete(0)
    assert (s.oldest(), s.pending_bytes()) == (1, 2)
    manifest = json.loads((s.dir / "manifest.json").read_text())
    assert manifest == {
        "schema": MANIFEST_SCHEMA,
        "reveal_url": "http://reveal",
        "run_id": "01/RUN",
        "producer": "w:1",
        "owner": True,
        "live_run_id": None,
        "finish_requested": False,
        "run_context": RUN,
    }


def test_reopen_keeps_pending_frames_and_live_id(tmp_path: Path) -> None:
    s = FrameSpool.create(tmp_path, "http://reveal", RUN, "0", owner=False)
    s.write(3, b"xyz")
    s.set_live_id("live-1")
    s.set_finish_requested(True)
    again = FrameSpool.open(s.dir)
    assert again.oldest() == 3
    assert again.live_id() == "live-1"
    assert again.finish_requested()
    assert again.run_context() == RUN
    assert again.producer() == "0"
    assert again.owner() is False
    assert again.reveal_url() == "http://reveal"


def test_create_refuses_a_directory_with_frames(tmp_path: Path) -> None:
    s = FrameSpool.create(tmp_path, "http://reveal", RUN, "0", owner=True)
    s.write(0, b"a")
    with pytest.raises(FileExistsError, match=r"already holds frames .*01/RUN"):
        FrameSpool.create(tmp_path, "http://reveal", RUN, "0", owner=True)


def test_open_rejects_foreign_manifest(tmp_path: Path) -> None:
    (tmp_path / "manifest.json").write_text('{"schema": "something-else"}')
    with pytest.raises(ValueError, match=r"perfsage\.reveal-locust\.spool/1"):
        FrameSpool.open(tmp_path)


def test_delete_all_removes_empty_run_directory(tmp_path: Path) -> None:
    a = FrameSpool.create(tmp_path, "u", RUN, "a", owner=True)
    b = FrameSpool.create(tmp_path, "u", RUN, "b", owner=False)
    a.write(0, b"1")
    a.delete_all()
    assert not a.dir.exists() and b.dir.exists()
    b.delete_all()
    assert not (tmp_path / "01_RUN").exists()


def test_find_spools(tmp_path: Path) -> None:
    a = FrameSpool.create(tmp_path, "u", RUN, "a", owner=True)
    b = FrameSpool.create(tmp_path, "u", {**RUN, "run_id": "two"}, "0", owner=True)
    assert find_spools(tmp_path) == sorted([a.dir, b.dir])
    assert find_spools(a.dir) == [a.dir]
    assert find_spools(tmp_path / "nope") == []


def test_lock_is_exclusive_until_released(tmp_path: Path) -> None:
    s = FrameSpool.create(tmp_path, "http://reveal", RUN, "0", owner=True)
    assert s.acquire_lock()
    other = FrameSpool.open(s.dir)
    assert not other.acquire_lock()
    s.release_lock()
    assert other.acquire_lock()
    other.release_lock()


def test_delete_all_tolerates_a_run_directory_removed_by_another_producer(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    s = FrameSpool.create(tmp_path, "http://reveal", RUN, "a", owner=True)
    real_rmdir = Path.rmdir

    def racing_rmdir(self: Path) -> None:
        real_rmdir(self)  # the other producer removes the run directory first
        real_rmdir(self)

    monkeypatch.setattr(Path, "rmdir", racing_rmdir)
    s.delete_all()
    assert not (tmp_path / "01_RUN").exists()
