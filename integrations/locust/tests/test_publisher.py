from __future__ import annotations

import logging
import time
from collections.abc import Iterator
from pathlib import Path

import pytest

from fake_reveal import FakeReveal
from reveal_locust.client import RevealClient
from reveal_locust.ingest import IngestRecord
from reveal_locust.publisher import LivePublisher, PublisherOptions
from reveal_locust.spool import FrameSpool

RUN = {"schema": "perfsage.run-context/1.0", "run_id": "01RUN", "project": "p"}
FAST = PublisherOptions(flush_interval_s=0.05, min_backoff_s=0.02, max_backoff_s=0.2)


@pytest.fixture
def fake() -> Iterator[FakeReveal]:
    f = FakeReveal().start()
    yield f
    f.stop()


def make(
    fake: FakeReveal,
    tmp_path: Path,
    producer: str = "0",
    owner: bool = True,
    options: PublisherOptions = FAST,
    aborts: list[str] | None = None,
) -> LivePublisher:
    spool = FrameSpool.create(tmp_path, fake.url, RUN, producer, owner=owner)
    sink = aborts if aborts is not None else []
    return LivePublisher(RevealClient(fake.url, None, timeout_s=2), spool, options, on_abort=sink.append)


def rec(i: int) -> IngestRecord:
    return IngestRecord(t=1_700_000_000_000 + i, e=i % 50, l=f"l{i % 3}", s=i % 7 != 0, c="200")


def wait_until(cond: object, timeout: float = 5.0) -> None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if callable(cond) and cond():
            return
        time.sleep(0.01)
    raise AssertionError("condition not met in time")


def test_create_frames_throttle_abort_finish(fake: FakeReveal, tmp_path: Path) -> None:
    fake.state.throttle[("0", 1)] = 1
    fake.state.abort_at[("0", 2)] = "p99 above 800 ms for 3 min"
    aborts: list[str] = []
    pub = make(fake, tmp_path, aborts=aborts)
    pub.start()
    sent = 0
    for _ in range(4):
        for _ in range(10):
            pub.offer(rec(sent))
            sent += 1
        time.sleep(0.08)
    result = pub.finish(timeout_s=10)
    assert result.drained, result.error
    assert result.report_id == "report-live-01RUN"
    assert result.live_id == "live-01RUN"
    assert aborts == ["p99 above 800 ms for 3 min"]
    frames = fake.frames_of("0")
    assert [f.seq for f in frames] == list(range(len(frames)))
    assert len(fake.records("0")) == sent == result.stats.records_offered
    assert [r["t"] for r in fake.records("0")] == [rec(i).t for i in range(sent)]
    statuses = [c.status for c in fake.state.calls]
    assert statuses[0] == 201 and 429 in statuses
    assert result.stats.throttled == 1
    assert result.stats.abort_reason == "p99 above 800 ms for 3 min"
    throttled_at = next(c.at for c in fake.state.calls if c.status == 429)
    retried_at = next(f.received_at for f in frames if f.seq == 1)
    assert retried_at - throttled_at >= 0.95, "Retry-After: 1 was not honoured"
    assert len(fake.state.finished) == 1
    assert fake.state.finished[0][1] >= frames[-1].received_at
    assert not result.spool_dir and not (tmp_path / "01RUN").exists()
    assert not fake.state.errors


def test_abort_can_be_ignored(fake: FakeReveal, tmp_path: Path, caplog: pytest.LogCaptureFixture) -> None:
    caplog.set_level(logging.WARNING, logger="reveal_locust")
    fake.state.abort_at[("0", 0)] = "stop"
    aborts: list[str] = []
    opts = PublisherOptions(flush_interval_s=0.05, honor_abort=False)
    pub = make(fake, tmp_path, options=opts, aborts=aborts)
    pub.start()
    pub.offer(rec(1))
    result = pub.finish(timeout_s=5)
    assert result.drained
    assert aborts == []
    assert result.stats.abort_reason == "stop"
    assert "Reveal asked to abort the test (stop); ignored because of --reveal-ignore-abort" in caplog.text


def test_outage_spools_frames_and_replays_them_in_order(fake: FakeReveal, tmp_path: Path) -> None:
    pub = make(fake, tmp_path)
    pub.start()
    pub.offer(rec(0))
    wait_until(lambda: len(fake.frames_of("0")) == 1)
    fake.stop()
    for i in range(1, 31):
        pub.offer(rec(i))
        if i % 10 == 0:
            time.sleep(0.08)
    wait_until(lambda: pub.stats().frames_pending >= 2)
    spool_dir = tmp_path / "01RUN" / "0"
    assert len(list(spool_dir.glob("frame-*.ndjson.gz"))) >= 2
    assert pub.stats().retries >= 1
    assert "failed" in (pub.stats().last_error or "")
    fake.restart()
    result = pub.finish(timeout_s=10)
    assert result.drained, result.error
    assert [f.seq for f in fake.frames_of("0")] == list(range(len(fake.frames_of("0"))))
    assert [r["t"] for r in fake.records("0")] == [rec(i).t for i in range(31)]
    assert not spool_dir.exists()


def test_unreachable_reveal_keeps_the_spool_for_replay(tmp_path: Path) -> None:
    spool = FrameSpool.create(tmp_path, "http://127.0.0.1:9", RUN, "0", owner=True)
    pub = LivePublisher(RevealClient("http://127.0.0.1:9", None, timeout_s=1), spool, FAST, on_abort=print)
    pub.start()
    pub.offer(rec(0))
    result = pub.finish(timeout_s=0.5)
    assert not result.drained
    assert result.spool_dir == spool.dir
    assert result.error is not None and "did not acknowledge every frame within 0.5 s" in result.error
    assert "1 frames pending" in result.error
    reopened = FrameSpool.open(spool.dir)
    assert reopened.pending_frames() == 1
    assert reopened.finish_requested()


def test_worker_waits_for_live_id_and_never_creates_or_finishes(fake: FakeReveal, tmp_path: Path) -> None:
    from reveal_locust.client import RevealClient as Client

    live = Client(fake.url, None).create_run(RUN)
    pub = make(fake, tmp_path, producer="worker-a", owner=False)
    pub.start()
    pub.offer(rec(0))
    time.sleep(0.2)
    assert fake.frames_of("worker-a") == []
    pub.set_live_id(live)
    pub.offer(rec(1))
    result = pub.finish(timeout_s=5)
    assert result.drained, result.error
    assert result.report_id is None
    assert len(fake.records("worker-a")) == 2
    assert len(fake.state.created) == 1
    assert fake.state.finished == []


def test_create_is_retried_until_reveal_is_ready(fake: FakeReveal, tmp_path: Path) -> None:
    fake.state.create_failures = 2
    seen: list[str] = []
    spool = FrameSpool.create(tmp_path, fake.url, RUN, "0", owner=True)
    pub = LivePublisher(RevealClient(fake.url, None), spool, FAST, on_abort=print, on_live_id=seen.append)
    pub.start()
    result = pub.finish(timeout_s=5)
    assert result.drained, result.error
    assert seen == ["live-01RUN"]
    assert [c.status for c in fake.state.calls][:3] == [503, 503, 201]


def test_fatal_error_stops_sending_and_keeps_spool(tmp_path: Path) -> None:
    fake = FakeReveal(token="right").start()
    try:
        spool = FrameSpool.create(tmp_path, fake.url, RUN, "0", owner=True)
        pub = LivePublisher(RevealClient(fake.url, "wrong"), spool, FAST, on_abort=print)
        pub.start()
        pub.offer(rec(0))
        result = pub.finish(timeout_s=2)
        assert not result.drained
        assert result.error is not None and "HTTP 401" in result.error
        assert result.spool_dir == spool.dir
    finally:
        fake.stop()


def test_large_batches_are_split_and_full_buffer_drops_are_counted(fake: FakeReveal, tmp_path: Path) -> None:
    opts = PublisherOptions(flush_interval_s=60, max_records_per_frame=4, max_buffered_bytes=400)
    pub = make(fake, tmp_path, options=opts)
    pub.start()
    for i in range(20):
        pub.offer(rec(i))
    result = pub.finish(timeout_s=5)
    assert result.drained
    assert result.stats.records_dropped > 0
    delivered = len(fake.records("0"))
    assert delivered + result.stats.records_dropped == 20
    assert all(len(f.records) <= 4 for f in fake.frames_of("0"))


def test_offer_after_finish_is_counted_as_dropped(fake: FakeReveal, tmp_path: Path) -> None:
    pub = make(fake, tmp_path)
    pub.start()
    first = pub.finish(timeout_s=5)
    pub.offer(rec(0))
    assert pub.finish(timeout_s=5) is first
    assert pub.stats().records_dropped == 1


def test_options_are_validated() -> None:
    with pytest.raises(ValueError, match="flush_interval_s"):
        PublisherOptions(flush_interval_s=0)
    with pytest.raises(ValueError, match="max_backoff_s"):
        PublisherOptions(min_backoff_s=2, max_backoff_s=1)


def test_a_run_id_reveal_already_has_is_refused(fake: FakeReveal, tmp_path: Path,
                                                caplog: pytest.LogCaptureFixture) -> None:  # fmt: skip
    caplog.set_level(logging.ERROR, logger="reveal_locust")
    RevealClient(fake.url, None).create_run(RUN)
    pub = make(fake, tmp_path)
    pub.start()
    pub.offer(rec(0))
    wait_until(lambda: "already has a live run for run_id 01RUN" in caplog.text)
    result = pub.finish(timeout_s=1)
    assert not result.drained
    assert result.error is not None and "already has a live run for run_id 01RUN" in result.error
    assert fake.state.frames == [] and fake.state.finished == []


def test_an_existing_run_is_accepted_when_allowed(fake: FakeReveal, tmp_path: Path) -> None:
    RevealClient(fake.url, None).create_run(RUN)
    spool = FrameSpool.create(tmp_path, fake.url, RUN, "0", owner=True)
    pub = LivePublisher(RevealClient(fake.url, None), spool, FAST, on_abort=print, allow_existing_run=True)
    pub.start()
    pub.offer(rec(0))
    assert pub.finish(timeout_s=5).drained


def test_lost_run_is_recreated_only_before_any_frame_was_acknowledged(fake: FakeReveal, tmp_path: Path) -> None:
    pub = make(fake, tmp_path)
    pub.start()
    wait_until(lambda: len(fake.state.created) == 1)
    fake.forget("01RUN")
    pub.offer(rec(0))
    wait_until(lambda: len(fake.frames_of("0")) == 1)
    assert len(fake.state.created) == 2
    fake.forget("01RUN")
    pub.offer(rec(1))
    result = pub.finish(timeout_s=2)
    assert not result.drained
    assert result.error is not None and "HTTP 404" in result.error and "frames already acknowledged" in result.error
    assert len(fake.state.created) == 2


def test_lost_run_at_finish_is_not_recreated(fake: FakeReveal, tmp_path: Path) -> None:
    pub = make(fake, tmp_path)
    pub.start()
    wait_until(lambda: len(fake.state.created) == 1)
    fake.forget("01RUN")
    result = pub.finish(timeout_s=2)
    assert not result.drained
    assert result.error is not None and "finish" in result.error and "HTTP 404" in result.error
    assert len(fake.state.created) == 1


def test_retry_after_is_honoured_on_503(fake: FakeReveal, tmp_path: Path) -> None:
    fake.state.fail[("0", 0)] = 503
    fake.state.fail_retry_after[("0", 0)] = 1
    pub = make(fake, tmp_path)
    pub.start()
    pub.offer(rec(0))
    assert pub.finish(timeout_s=5).drained
    frame_calls = [c for c in fake.state.calls if "/frames" in c.path]
    assert [c.status for c in frame_calls] == [503, 200]
    assert frame_calls[1].at - frame_calls[0].at >= 0.9


def test_finish_without_finishing_the_run_keeps_the_spool(fake: FakeReveal, tmp_path: Path) -> None:
    pub = make(fake, tmp_path)
    pub.start()
    pub.offer(rec(0))
    result = pub.finish(timeout_s=5, finish_run=False)
    assert result.drained and result.report_id is None
    assert result.spool_dir is not None and (result.spool_dir / "manifest.json").exists()
    assert len(fake.records("0")) == 1 and fake.state.finished == []
    assert FrameSpool.open(result.spool_dir).pending_frames() == 0


def test_errors_are_logged_when_they_happen(tmp_path: Path, caplog: pytest.LogCaptureFixture) -> None:
    caplog.set_level(logging.WARNING, logger="reveal_locust")
    spool = FrameSpool.create(tmp_path, "http://127.0.0.1:9", RUN, "0", owner=True)
    pub = LivePublisher(RevealClient("http://127.0.0.1:9", None, timeout_s=1), spool, FAST, on_abort=print)
    pub.start()
    pub.offer(rec(0))
    wait_until(lambda: "cannot reach Reveal" in caplog.text)
    time.sleep(0.5)
    assert caplog.text.count("cannot reach Reveal") == 1
    pub.finish(timeout_s=0.1)


def test_the_spool_is_locked_while_publishing(fake: FakeReveal, tmp_path: Path) -> None:
    pub = make(fake, tmp_path)
    pub.start()
    assert not FrameSpool.open(pub.spool.dir).acquire_lock()
    result = pub.finish(timeout_s=5, finish_run=False)
    assert result.spool_dir is not None
    other = FrameSpool.open(result.spool_dir)
    assert other.acquire_lock()
    other.release_lock()


def test_a_lock_taken_by_the_caller_is_left_to_the_caller(fake: FakeReveal, tmp_path: Path) -> None:
    spool = FrameSpool.create(tmp_path, fake.url, RUN, "0", owner=True)
    assert spool.acquire_lock()
    pub = LivePublisher(RevealClient(fake.url, None), spool, FAST, on_abort=print)
    pub.start()
    pub.finish(timeout_s=5, finish_run=False)
    assert not FrameSpool.open(spool.dir).acquire_lock()
    spool.release_lock()
