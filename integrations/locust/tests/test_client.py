from __future__ import annotations

import gzip
from collections.abc import Iterator
from datetime import datetime, timezone

import pytest

from fake_reveal import FakeReveal
from reveal_locust.client import ApiError, FrameAck, LiveRun, RevealClient, SignalPilotClient, parse_retry_after

RUN = {"schema": "perfsage.run-context/1.0", "run_id": "01RUN", "project": "p"}
FRAME = gzip.compress(b'{"t":1,"e":2,"l":"a","s":true}\n')


@pytest.fixture
def fake() -> Iterator[FakeReveal]:
    f = FakeReveal(token="s3cret").start()
    yield f
    f.stop()
    assert not f.state.errors, f.state.errors


def test_create_is_idempotent_and_sends_bearer_token(fake: FakeReveal) -> None:
    c = RevealClient(fake.url + "/", "s3cret", timeout_s=5)
    assert c.create_run(RUN) == "live-01RUN"
    assert c.create_run(RUN) == "live-01RUN"
    assert [call.status for call in fake.state.calls] == [201, 200]
    assert len(fake.state.created) == 1


def test_frame_ack_and_finish(fake: FakeReveal) -> None:
    c = RevealClient(fake.url, "s3cret", timeout_s=5)
    live = c.create_run(RUN)
    fake.state.abort_at[("w 1", 0)] = "p99 breached"
    assert c.post_frame(live, 0, "w 1", FRAME) == FrameAck(ack=0, abort=True, reason="p99 breached")
    assert fake.frames_of("w 1")[0].records == [{"t": 1, "e": 2, "l": "a", "s": True}]
    assert fake.frames_of("w 1")[0].encoding == "gzip"
    assert c.finish(live) == "report-live-01RUN"
    assert c.finish(live) == "report-live-01RUN"


def test_wrong_token_is_not_retryable_and_never_leaks(fake: FakeReveal) -> None:
    c = RevealClient(fake.url, "wrong-token", timeout_s=5)
    with pytest.raises(ApiError) as info:
        c.create_run(RUN)
    assert info.value.status == 401
    assert not info.value.retryable
    assert "POST http://127.0.0.1" in str(info.value) and "/api/live/runs" in str(info.value)
    assert "wrong-token" not in str(info.value)
    fake.state.errors.clear()


def test_throttle_carries_retry_after(fake: FakeReveal) -> None:
    c = RevealClient(fake.url, "s3cret", timeout_s=5)
    live = c.create_run(RUN)
    fake.state.throttle[("0", 0)] = 7
    with pytest.raises(ApiError) as info:
        c.post_frame(live, 0, "0", FRAME)
    assert (info.value.status, info.value.retry_after_s, info.value.retryable) == (429, 7.0, True)


def test_network_failure_is_retryable() -> None:
    c = RevealClient("http://127.0.0.1:9", None, timeout_s=2)
    with pytest.raises(ApiError) as info:
        c.finish("x")
    assert info.value.status == 0
    assert info.value.retryable
    assert "POST http://127.0.0.1:9/api/live/runs/x/finish failed" in str(info.value)


def test_malformed_ack_is_a_protocol_error() -> None:
    class Stub(RevealClient):
        def _post(self, path: str, body: bytes, content_type: str | None, encoding: str | None) -> object:
            return {"ack": "0", "abort": False, "reason": None}

    with pytest.raises(ApiError, match=r"frame-ack.*'ack'") as info:
        Stub("http://x", None).post_frame("l", 0, "0", FRAME)
    assert not info.value.retryable


def test_base_url_is_validated_and_credentials_redacted() -> None:
    with pytest.raises(ValueError, match="http:// or https://"):
        RevealClient("ftp://x", None)
    with pytest.raises(ValueError, match="A base URL is required"):
        RevealClient(" ", None)
    c = RevealClient("http://user:pw@127.0.0.1:9", None, timeout_s=1)
    with pytest.raises(ApiError) as info:
        c.finish("x")
    assert "pw" not in str(info.value)
    assert "http://***@127.0.0.1:9" in str(info.value)


def test_parse_retry_after() -> None:
    now = datetime(2026, 12, 23, 10, 0, 0, tzinfo=timezone.utc)
    assert parse_retry_after("3", now) == 3.0
    assert parse_retry_after("-4", now) == 0.0
    assert parse_retry_after("Wed, 23 Dec 2026 10:00:05 GMT", now) == 5.0
    assert parse_retry_after("soon", now) is None
    assert parse_retry_after(None, now) is None


def test_signalpilot_start_and_end(fake: FakeReveal) -> None:
    sp = SignalPilotClient(fake.url, "s3cret", timeout_s=5)
    run = {**RUN, "sut": {"k8s": {"namespace": "shop"}}}
    assert sp.start(run) == "01RUN"
    end = datetime(2026, 12, 23, 10, 5, tzinfo=timezone.utc)
    assert sp.end("01RUN", end) == "a-01RUN"
    assert fake.state.loadtest_ended == [("01RUN", {"end": "2026-12-23T10:05:00Z"})]


def test_signalpilot_start_needs_namespace() -> None:
    sp = SignalPilotClient("http://127.0.0.1:9", None)
    with pytest.raises(ValueError, match=r"sut\.k8s\.namespace.*--signalpilot-namespace.*01RUN"):
        sp.start(RUN)


def test_open_run_says_whether_reveal_created_the_run(fake: FakeReveal) -> None:
    c = RevealClient(fake.url, "s3cret", timeout_s=5)
    assert c.open_run(RUN) == LiveRun(id="live-01RUN", created=True)
    assert c.open_run(RUN) == LiveRun(id="live-01RUN", created=False)


def test_retry_after_is_read_from_any_status(fake: FakeReveal) -> None:
    c = RevealClient(fake.url, "s3cret", timeout_s=5)
    live = c.create_run(RUN)
    fake.state.fail[("0", 0)] = 503
    fake.state.fail_retry_after[("0", 0)] = 7
    with pytest.raises(ApiError) as info:
        c.post_frame(live, 0, "0", FRAME)
    assert (info.value.status, info.value.retry_after_s, info.value.retryable) == (503, 7.0, True)
