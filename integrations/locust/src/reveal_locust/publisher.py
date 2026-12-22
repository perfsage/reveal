"""Streams ingest records to a Reveal live run (perfsage-spec ``docs/protocols.md`` section 2).

* :meth:`LivePublisher.offer` only appends to an in-memory buffer and never waits for I/O. When the
  buffer is full the record is dropped and counted.
* A sealing thread turns the buffer into a gzip NDJSON frame once per flush interval (1 s), numbers
  frames ``0, 1, 2, ...`` per producer and writes each to the :class:`~reveal_locust.spool.FrameSpool`
  before anything is sent.
* A sending thread posts spooled frames in order and deletes each only after Reveal acknowledges it.
  Network errors, 5xx and 429 are retried with backoff (429 waits for ``Retry-After``), so an outage
  only grows the spool and the frames are replayed in order when Reveal is reachable again. Reveal
  ignores a repeated ``seq``, so delivery is exactly once.
* Errors a retry cannot fix (401, 403, other 4xx, malformed responses) stop sending and keep the spool
  for ``reveal-locust replay``. They are logged when they happen, and so is the start of an outage.

The owner of the run (the local runner or the master) creates the live run and finishes it once its
own frames are acknowledged; a worker waits for :meth:`set_live_id` and never creates or finishes.
A new test refuses a ``run_id`` that Reveal already has: Reveal would ignore its frames as repeats.
A run that Reveal lost (404) is recreated only while no frame has been acknowledged and no other
producer was given its live id; later, the earlier frames cannot be resent and the error is fatal.
Under Locust, gevent turns these threads into greenlets.
"""

from __future__ import annotations

import gzip
import logging
import random
import threading
import time
from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path

from .client import ApiError, RevealClient
from .ingest import IngestRecord, encode_record
from .spool import FrameSpool

logger = logging.getLogger(__name__)

MAX_RUN_RECREATIONS = 3
OUTAGE_REMINDER_S = 60.0


@dataclass(frozen=True)
class PublisherOptions:
    flush_interval_s: float = 1.0
    max_records_per_frame: int = 5_000
    max_buffered_bytes: int = 64 << 20
    honor_abort: bool = True
    min_backoff_s: float = 0.25
    max_backoff_s: float = 30.0
    max_retry_after_s: float = 60.0
    max_spool_bytes: int = 1 << 30

    def __post_init__(self) -> None:
        checks = {
            "flush_interval_s": self.flush_interval_s > 0,
            "max_records_per_frame": self.max_records_per_frame >= 1,
            "max_buffered_bytes": self.max_buffered_bytes >= 1,
            "min_backoff_s": self.min_backoff_s > 0,
            "max_backoff_s": self.max_backoff_s >= self.min_backoff_s,
            "max_retry_after_s": self.max_retry_after_s >= 0,
            "max_spool_bytes": self.max_spool_bytes >= 1,
        }
        bad = [k for k, ok in checks.items() if not ok]
        if bad:
            raise ValueError(f"Invalid publisher options ({', '.join(bad)}): {self}")


@dataclass(frozen=True)
class PublisherStats:
    records_offered: int
    records_dropped: int
    records_spooled: int
    frames_sealed: int
    frames_sent: int
    bytes_sent: int
    frames_pending: int
    throttled: int
    retries: int
    abort_reason: str | None
    last_error: str | None


@dataclass(frozen=True)
class PublishResult:
    """``drained``: every frame was acknowledged (and, for the owner, the run was finished)."""

    drained: bool
    live_id: str | None
    report_id: str | None
    error: str | None
    stats: PublisherStats
    spool_dir: Path | None


class LivePublisher:
    def __init__(
        self,
        client: RevealClient,
        spool: FrameSpool,
        options: PublisherOptions,
        on_abort: Callable[[str], None],
        on_live_id: Callable[[str], None] | None = None,
        *,
        allow_existing_run: bool = False,
    ) -> None:
        self.client = client
        self.spool = spool
        self.producer = spool.producer()
        self.owner = spool.owner()
        self.options = options
        self._on_abort = on_abort
        self._on_live_id = on_live_id
        self._allow_existing_run = allow_existing_run
        newest = spool.newest()
        self._next_seq = 0 if newest is None else newest + 1
        self._live_id = spool.live_id()

        self._buf_lock = threading.Lock()
        self._current: list[str] = []
        self._chunks: list[list[str]] = []
        self._buffered = 0
        self._seal_lock = threading.Lock()
        self._wake = threading.Condition()
        self._wake_pending = False
        self._stop = threading.Event()
        self._live_known = threading.Event()
        if self._live_id is not None:
            self._live_known.set()
        self._finish_lock = threading.Lock()

        self._offered = 0
        self._dropped = 0
        self._spooled = 0
        self._sealed = 0
        self._sent = 0
        self._bytes_sent = 0
        self._throttled = 0
        self._retries = 0
        self._abort_reason: str | None = None
        self._abort_fired = False
        self._last_error: str | None = None
        self._fatal: str | None = None
        self._report_id: str | None = None
        self._closed = False
        self._sealing_done = False
        self._finish_run = True
        self._create_uncertain = False
        self._acked_for_live = 0
        self._live_shared = False
        self._outage_logged_at: float | None = None
        self._owns_lock = False
        self._done = threading.Event()
        self._result: PublishResult | None = None
        self._sealer: threading.Thread | None = None
        self._sender: threading.Thread | None = None

    # -- producer side ---------------------------------------------------------------------
    def start(self) -> None:
        if self._sender is not None:
            raise RuntimeError(f"LivePublisher for {self.spool.dir} was already started")
        self._owns_lock = not self.spool.holds_lock()
        if not self.spool.acquire_lock():
            raise RuntimeError(f"Spool {self.spool.dir} is in use by another process (its lock file is held)")
        self._sealer = threading.Thread(target=self._run_sealer, name="reveal-locust-seal", daemon=True)
        self._sender = threading.Thread(target=self._run_sender, name="reveal-locust-send", daemon=True)
        self._sealer.start()
        self._sender.start()

    def offer(self, record: IngestRecord) -> None:
        """Queues one record. Never blocks on I/O; drops and counts the record when the buffer is full."""
        line = encode_record(record)
        with self._buf_lock:
            self._offered += 1
            if self._closed or self._buffered + len(line) + 1 > self.options.max_buffered_bytes:
                self._dropped += 1
                return
            self._buffered += len(line) + 1
            self._current.append(line)
            if len(self._current) >= self.options.max_records_per_frame:
                self._chunks.append(self._current)
                self._current = []

    def set_live_id(self, live_id: str) -> None:
        """For producers that do not own the run: the live id the owner obtained from Reveal."""
        if self._live_id is None:
            self._live_id = live_id
            self.spool.set_live_id(live_id)
        self._live_known.set()
        self._signal()

    @property
    def live_id(self) -> str | None:
        return self._live_id

    def stats(self) -> PublisherStats:
        with self._buf_lock:
            return PublisherStats(
                records_offered=self._offered,
                records_dropped=self._dropped,
                records_spooled=self._spooled,
                frames_sealed=self._sealed,
                frames_sent=self._sent,
                bytes_sent=self._bytes_sent,
                frames_pending=self.spool.pending_frames(),
                throttled=self._throttled,
                retries=self._retries,
                abort_reason=self._abort_reason,
                last_error=self._last_error,
            )

    # -- sealing ---------------------------------------------------------------------------
    def _run_sealer(self) -> None:
        while not self._stop.wait(self.options.flush_interval_s):
            if self._sealing_done:
                return
            try:
                self.seal()
            except Exception as e:  # keep sealing; the error is reported in stats and the result
                self._last_error = f"Sealing a frame for producer {self.producer!r} failed: {type(e).__name__}: {e}"

    def seal(self) -> None:
        """Turns everything buffered into spooled frames now."""
        with self._seal_lock:
            with self._buf_lock:
                chunks = self._chunks
                self._chunks = []
                if self._current:
                    chunks.append(self._current)
                    self._current = []
                self._buffered = 0
            for chunk in chunks:
                if self.spool.pending_bytes() >= self.options.max_spool_bytes:
                    with self._buf_lock:
                        self._dropped += len(chunk)
                    self._last_error = (f"Spool {self.spool.dir} reached its limit of {self.options.max_spool_bytes} "
                                        f"bytes; dropped a frame of {len(chunk)} records")  # fmt: skip
                    continue
                body = gzip.compress(("\n".join(chunk) + "\n").encode("utf-8"), compresslevel=6)
                try:
                    self.spool.write(self._next_seq, body)
                except OSError as e:
                    with self._buf_lock:
                        self._dropped += len(chunk)
                    self._last_error = f"Writing frame {self._next_seq} to spool {self.spool.dir} failed: {e}"
                    continue
                self._next_seq += 1
                with self._buf_lock:
                    self._sealed += 1
                    self._spooled += len(chunk)
            if chunks:
                self._signal()

    # -- sending ---------------------------------------------------------------------------
    def _signal(self) -> None:
        with self._wake:
            self._wake_pending = True
            self._wake.notify_all()

    def _wait_for_work(self, timeout: float) -> None:
        with self._wake:
            if not self._wake_pending:
                self._wake.wait(timeout)
            self._wake_pending = False

    def _set_fatal(self, message: str) -> None:
        self._fatal = message
        logger.error("reveal-locust: live frames for producer %r stopped: %s; frames stay in %s", self.producer,
                     message, self.spool.dir)  # fmt: skip

    def _note_retry(self, e: ApiError) -> None:
        if e.status == 429:
            return  # throttling is part of normal operation; counted in the stats
        now = time.monotonic()
        if self._outage_logged_at is not None and now - self._outage_logged_at < OUTAGE_REMINDER_S:
            return
        self._outage_logged_at = now
        what = "cannot reach Reveal" if e.status == 0 else "Reveal is not accepting frames"
        logger.warning("reveal-locust: %s (%s); %d frames of producer %r are kept in %s and retried", what, e,
                       self.spool.pending_frames(), self.producer, self.spool.dir)  # fmt: skip

    def _note_success(self) -> None:
        if self._outage_logged_at is not None:
            self._outage_logged_at = None
            logger.info("reveal-locust: Reveal accepts frames again; sending %d spooled frames of producer %r",
                        self.spool.pending_frames(), self.producer)  # fmt: skip

    def _open_run(self) -> str:
        try:
            run = self.client.open_run(self.spool.run_context())
        except ApiError as e:
            if e.retryable:
                self._create_uncertain = True  # Reveal may have created the run before the error
            raise
        if not run.created and not self._allow_existing_run and not self._create_uncertain:
            raise ApiError(f"Reveal already has a live run for run_id {self.spool.run_id()} (live run {run.id}, "
                           "HTTP 200); it would ignore this test's frames as repeats. Use a new --reveal-run-id",
                           200, retryable=False)  # fmt: skip
        return run.id

    def _run_sender(self) -> None:
        backoff = self.options.min_backoff_s
        recreations = 0
        while not self._stop.is_set():
            stage = "create"
            try:
                live = self._live_id
                if live is None:
                    if not self.owner:
                        self._live_known.wait(self.options.flush_interval_s)
                        continue
                    live = self._open_run()
                    self._live_id = live
                    self._acked_for_live = 0
                    self.spool.set_live_id(live)
                    self._live_known.set()
                    if self._on_live_id is not None:
                        self._live_shared = True
                        self._on_live_id(live)
                seq = self.spool.oldest()
                if seq is None:
                    if self._sealing_done:
                        if self._finish_run:
                            if self.owner:
                                stage = "finish"
                                self._report_id = self.client.finish(live)
                            if self._stop.is_set():
                                return  # finish() gave up waiting and reported the spool as kept
                            self.spool.delete_all()
                        self._done.set()
                        return
                    self._wait_for_work(self.options.flush_interval_s)
                    continue
                stage = "frame"
                body = self.spool.read(seq)
                ack = self.client.post_frame(live, seq, self.producer, body)
                if ack.ack != seq:
                    self._set_fatal(f"Reveal acknowledged seq {ack.ack} for frame {seq} of producer "
                                    f"{self.producer!r} in live run {live}; stopped sending")  # fmt: skip
                    return
                self.spool.delete(seq)
                self._acked_for_live += 1
                with self._buf_lock:
                    self._sent += 1
                    self._bytes_sent += len(body)
                backoff = self.options.min_backoff_s
                recreations = 0
                self._note_success()
                if ack.abort:
                    self._handle_abort(ack.reason)
            except ApiError as e:
                self._last_error = str(e)
                if e.status == 404 and stage == "frame":
                    if self.owner and self._acked_for_live == 0 and not self._live_shared and \
                            recreations < MAX_RUN_RECREATIONS:  # fmt: skip
                        recreations += 1
                        self._create_uncertain = True
                        self._live_id = None
                        continue
                    self._set_fatal(f"{e}; Reveal no longer knows live run {self._live_id}, and frames already "
                                    f"acknowledged ({self._acked_for_live}) or sent by other producers cannot be "
                                    "resent to a new run")  # fmt: skip
                    return
                if stage == "finish" and not e.retryable:
                    self._set_fatal(f"Finishing live run {self._live_id} failed: {e}")
                    return
                if not e.retryable:
                    self._set_fatal(str(e))
                    return
                with self._buf_lock:
                    self._retries += 1
                    if e.status == 429:
                        self._throttled += 1
                self._note_retry(e)
                if e.retry_after_s is not None:
                    delay = min(e.retry_after_s, self.options.max_retry_after_s)
                else:
                    delay = backoff / 2 + random.uniform(0, backoff / 2)
                backoff = min(backoff * 2, self.options.max_backoff_s)
                if self._stop.wait(delay):
                    return
            except OSError as e:
                self._set_fatal(f"Spool I/O in {self.spool.dir} failed: {e}")
                return

    def _handle_abort(self, reason: str | None) -> None:
        text = reason or "Reveal requested an abort"
        self._abort_reason = text
        if self._abort_fired:
            return
        self._abort_fired = True
        if self.options.honor_abort:
            self._on_abort(text)
        else:
            logger.warning("reveal-locust: Reveal asked to abort the test (%s); ignored because of "
                           "--reveal-ignore-abort", text)  # fmt: skip

    # -- shutdown --------------------------------------------------------------------------
    def finish(self, timeout_s: float, *, finish_run: bool = True) -> PublishResult:
        """Seals what is buffered and waits up to ``timeout_s`` for every frame to be acknowledged (and, for
        the owner, for the run to be finished). With ``finish_run=False`` the frames are delivered but the
        run is not finished and the spool is kept, for ``reveal-locust replay`` to finish later.
        Idempotent: later calls return the first result."""
        with self._finish_lock:
            if self._result is not None:
                return self._result
            with self._buf_lock:
                self._closed = True
            try:
                self.seal()
            except Exception as e:
                self._last_error = f"Sealing the last frame for producer {self.producer!r} failed: {e}"
            try:
                self.spool.set_finish_requested(True)
            except OSError as e:
                self._last_error = f"Recording finish in {self.spool.dir} failed: {e}"
            self._finish_run = finish_run
            self._sealing_done = True
            self._signal()
            deadline = time.monotonic() + max(0.0, timeout_s)
            sender = self._sender
            while sender is not None and sender.is_alive() and time.monotonic() < deadline:
                sender.join(min(0.05, max(0.0, deadline - time.monotonic())))
            drained = self._done.is_set()
            self._stop.set()
            self._live_known.set()
            self._signal()
            if sender is not None:
                sender.join(2.0)
            if self._owns_lock and (sender is None or not sender.is_alive()):
                self.spool.release_lock()  # a sender still in a request keeps it until the process exits
            error = None
            if not drained:
                error = self._fatal or (
                    f"Reveal did not acknowledge every frame within {timeout_s:g} s ({self.spool.pending_frames()} "
                    f"frames pending for producer {self.producer!r}"
                    + (f"; last error: {self._last_error}" if self._last_error else "")
                    + ")"
                )
            self._result = PublishResult(
                drained=drained,
                live_id=self._live_id,
                report_id=self._report_id,
                error=error,
                stats=self.stats(),
                spool_dir=None if drained and finish_run else self.spool.dir,
            )
            return self._result
