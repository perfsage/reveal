"""A local stand-in for the Reveal live API and SignalPilot load-test API (perfsage-spec protocols v0).

Every request body is validated against the vendored spec schemas; invalid requests are answered with
400 and recorded in ``errors``. Responses are validated too, so the fake itself stays conformant.
Behaviour can be scripted per ``(producer, seq)``: throttling with ``Retry-After``, transient status
codes and abort requests.
"""

from __future__ import annotations

import gzip
import json
import threading
import time
from dataclasses import dataclass, field
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import Any
from urllib.parse import parse_qs, unquote, urlparse

import zstandard

from helpers import schema_errors


@dataclass
class Frame:
    live_id: str
    producer: str
    seq: int
    records: list[dict[str, Any]]
    encoding: str
    received_at: float


@dataclass
class Call:
    method: str
    path: str
    status: int
    at: float


@dataclass
class State:
    token: str | None = None
    runs: dict[str, str] = field(default_factory=dict)  # run_id -> live id
    contexts: dict[str, dict[str, Any]] = field(default_factory=dict)  # live id -> Run Context
    created: list[dict[str, Any]] = field(default_factory=list)
    frames: list[Frame] = field(default_factory=list)
    duplicates: list[tuple[str, int]] = field(default_factory=list)
    next_seq: dict[tuple[str, str], int] = field(default_factory=dict)
    finished: list[tuple[str, float]] = field(default_factory=list)
    loadtest_started: list[dict[str, Any]] = field(default_factory=list)
    loadtest_ended: list[tuple[str, dict[str, Any] | None]] = field(default_factory=list)
    calls: list[Call] = field(default_factory=list)
    errors: list[str] = field(default_factory=list)
    throttle: dict[tuple[str, int], int] = field(default_factory=dict)  # (producer, seq) -> Retry-After s
    fail: dict[tuple[str, int], int] = field(default_factory=dict)  # (producer, seq) -> status, once
    abort_at: dict[tuple[str, int], str] = field(default_factory=dict)  # (producer, seq) -> reason
    create_failures: int = 0  # answer POST /api/live/runs with 503 this many times
    finish_failures: int = 0  # answer POST .../finish with 503 this many times
    fail_retry_after: dict[tuple[str, int], int] = field(default_factory=dict)  # Retry-After for a ``fail`` entry


class FakeReveal:
    def __init__(self, token: str | None = None) -> None:
        self.state = State(token=token)
        self.lock = threading.Lock()
        self._server: ThreadingHTTPServer | None = None
        self._thread: threading.Thread | None = None
        self.port = 0

    @property
    def url(self) -> str:
        return f"http://127.0.0.1:{self.port}"

    def start(self) -> FakeReveal:
        fake = self

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, format: str, *args: Any) -> None:
                pass

            def do_POST(self) -> None:
                fake._handle(self)

        self._server = ThreadingHTTPServer(("127.0.0.1", self.port), Handler)
        self._server.daemon_threads = True
        self.port = self._server.server_address[1]
        self._thread = threading.Thread(target=self._server.serve_forever, daemon=True)
        self._thread.start()
        return self

    def stop(self) -> None:
        if self._server is not None:
            self._server.shutdown()
            self._server.server_close()
            self._server = None

    def restart(self) -> None:
        """Starts again on the same port (after :meth:`stop`), keeping all recorded state."""
        self.start()

    # -- recorded data helpers ---------------------------------------------------------------
    def frames_of(self, producer: str) -> list[Frame]:
        with self.lock:
            return [f for f in self.state.frames if f.producer == producer]

    def records(self, producer: str | None = None) -> list[dict[str, Any]]:
        with self.lock:
            return [r for f in self.state.frames if producer is None or f.producer == producer for r in f.records]

    def producers(self) -> set[str]:
        with self.lock:
            return {f.producer for f in self.state.frames}

    def forget(self, run_id: str) -> None:
        """Drops a live run, as a Reveal server that lost its state would (frames and finish then get 404)."""
        with self.lock:
            live_id = self.state.runs.pop(run_id)
            self.state.contexts.pop(live_id)
            for k in [k for k in self.state.next_seq if k[0] == live_id]:
                del self.state.next_seq[k]

    # -- request handling --------------------------------------------------------------------
    def _respond(self, h: BaseHTTPRequestHandler, status: int, body: dict[str, Any] | None,
                 headers: dict[str, str] | None = None) -> None:  # fmt: skip
        raw = b"" if body is None else json.dumps(body).encode()
        h.send_response(status)
        for k, v in (headers or {}).items():
            h.send_header(k, v)
        h.send_header("Content-Type", "application/json")
        h.send_header("Content-Length", str(len(raw)))
        h.end_headers()
        h.wfile.write(raw)
        with self.lock:
            self.state.calls.append(Call("POST", h.path, status, time.time()))

    def _reject(self, h: BaseHTTPRequestHandler, status: int, message: str) -> None:
        with self.lock:
            self.state.errors.append(f"{h.path}: {message}")
        self._respond(h, status, {"detail": message})

    def _checked(self, contract: str, body: dict[str, Any]) -> dict[str, Any]:
        errors = schema_errors(contract, body)
        if errors:
            with self.lock:
                self.state.errors.append(f"fake response violates {contract}: {errors}")
        return body

    def _handle(self, h: BaseHTTPRequestHandler) -> None:
        length = int(h.headers.get("Content-Length") or 0)
        raw = h.rfile.read(length) if length else b""
        token = self.state.token
        if token is not None and h.headers.get("Authorization") != f"Bearer {token}":
            self._reject(h, 401, "missing or wrong bearer token")
            return
        url = urlparse(h.path)
        parts = [unquote(p) for p in url.path.strip("/").split("/")]
        query = parse_qs(url.query)
        if parts[:3] == ["api", "live", "runs"]:
            if len(parts) == 3:
                self._create(h, raw)
            elif len(parts) == 5 and parts[4] == "frames":
                self._frame(h, parts[3], query, raw)
            elif len(parts) == 5 and parts[4] == "finish":
                self._finish(h, parts[3], raw)
            else:
                self._reject(h, 404, f"no route {url.path}")
        elif parts[:3] == ["api", "loadtest", "runs"]:
            if len(parts) == 3:
                self._loadtest_start(h, raw)
            elif len(parts) == 5 and parts[4] == "end":
                self._loadtest_end(h, parts[3], raw)
            else:
                self._reject(h, 404, f"no route {url.path}")
        else:
            self._reject(h, 404, f"no route {url.path}")

    def _json_body(self, h: BaseHTTPRequestHandler, raw: bytes) -> dict[str, Any] | None:
        if h.headers.get("Content-Type", "").split(";")[0] != "application/json":
            self._reject(h, 415, f"Content-Type must be application/json, got {h.headers.get('Content-Type')!r}")
            return None
        try:
            doc = json.loads(raw)
        except ValueError as e:
            self._reject(h, 400, f"body is not JSON: {e}")
            return None
        if not isinstance(doc, dict):
            self._reject(h, 400, "body is not a JSON object")
            return None
        return doc

    def _create(self, h: BaseHTTPRequestHandler, raw: bytes) -> None:
        doc = self._json_body(h, raw)
        if doc is None:
            return
        errors = schema_errors("run-context/1.0", doc)
        if errors:
            self._reject(h, 400, f"Run Context invalid: {errors}")
            return
        with self.lock:
            if self.state.create_failures > 0:
                self.state.create_failures -= 1
                fail = True
            else:
                fail = False
                run_id = doc["run_id"]
                existing = self.state.runs.get(run_id)
                live_id = existing or f"live-{run_id}"
                if existing is None:
                    self.state.runs[run_id] = live_id
                    self.state.contexts[live_id] = doc
                    self.state.created.append(doc)
        if fail:
            self._respond(h, 503, {"detail": "starting up"})
            return
        self._respond(h, 200 if existing else 201, self._checked("live-run-created/0", {"id": live_id}))

    def _frame(self, h: BaseHTTPRequestHandler, live_id: str, query: dict[str, list[str]], raw: bytes) -> None:
        seq_values = query.get("seq", [])
        if len(seq_values) != 1 or not seq_values[0].isdigit():
            self._reject(h, 400, f"seq must be one non-negative integer, got {seq_values!r}")
            return
        seq = int(seq_values[0])
        producer = query.get("producer", ["0"])[0]
        with self.lock:
            known = live_id in self.state.contexts
        if not known:
            self._reject(h, 404, f"unknown live run {live_id}")
            return
        encoding = h.headers.get("Content-Encoding", "")
        try:
            if encoding == "gzip":
                text = gzip.decompress(raw)
            elif encoding == "zstd":
                text = zstandard.ZstdDecompressor().stream_reader(raw).read()
            elif encoding == "":
                text = raw
            else:
                self._reject(h, 415, f"unsupported Content-Encoding {encoding!r}")
                return
            lines = text.decode("utf-8").split("\n")
        except (OSError, UnicodeDecodeError, zstandard.ZstdError) as e:
            self._reject(h, 400, f"frame body does not decode: {e}")
            return
        if lines and lines[-1] == "":
            lines.pop()
        records: list[dict[str, Any]] = []
        for i, line in enumerate(lines):
            try:
                doc = json.loads(line)
            except ValueError as e:
                self._reject(h, 400, f"frame line {i + 1} is not JSON: {e}")
                return
            errors = schema_errors("ingest/0", doc)
            if errors or ("schema" in doc and i > 0):
                self._reject(h, 400, f"frame line {i + 1} invalid: {errors or 'header after line 1'}")
                return
            if "schema" not in doc:
                records.append(doc)
        key = (producer, seq)
        with self.lock:
            if key in self.state.fail:
                status = self.state.fail.pop(key)
                retry_after = self.state.fail_retry_after.pop(key, None)
            elif key in self.state.throttle:
                status = 429
                retry_after = self.state.throttle.pop(key)
            else:
                status = 200
                retry_after = None
        if status == 429:
            self._respond(h, 429, {"detail": "slow down"}, {"Retry-After": str(retry_after)})
            return
        if status != 200:
            headers = {"Retry-After": str(retry_after)} if retry_after is not None else None
            self._respond(h, status, {"detail": "scripted failure"}, headers)
            return
        with self.lock:
            expected = self.state.next_seq.get((live_id, producer), 0)
            if seq < expected:
                self.state.duplicates.append((producer, seq))
                gap = False
            elif seq > expected:
                gap = True
            else:
                gap = False
                self.state.next_seq[(live_id, producer)] = seq + 1
                self.state.frames.append(Frame(live_id, producer, seq, records, encoding, time.time()))
            reason = self.state.abort_at.get(key)
        if gap:
            self._reject(h, 409, f"producer {producer} sent seq {seq}, expected {expected}")
            return
        ack = {"ack": seq, "abort": reason is not None, "reason": reason}
        self._respond(h, 200, self._checked("live-frame-ack/0", ack))

    def _finish(self, h: BaseHTTPRequestHandler, live_id: str, raw: bytes) -> None:
        if raw:
            self._reject(h, 400, f"finish body must be empty, got {len(raw)} bytes")
            return
        with self.lock:
            known = live_id in self.state.contexts
            failing = known and self.state.finish_failures > 0
            if failing:
                self.state.finish_failures -= 1
            elif known:
                self.state.finished.append((live_id, time.time()))
        if failing:
            self._respond(h, 503, {"detail": "busy"})
            return
        if not known:
            self._reject(h, 404, f"unknown live run {live_id}")
            return
        self._respond(h, 200, self._checked("live-run-finished/0", {"report_id": f"report-{live_id}"}))

    def _loadtest_start(self, h: BaseHTTPRequestHandler, raw: bytes) -> None:
        doc = self._json_body(h, raw)
        if doc is None:
            return
        errors = schema_errors("loadtest-start/0", doc)
        if errors:
            self._reject(h, 400, f"load-test start invalid: {errors}")
            return
        with self.lock:
            self.state.loadtest_started.append(doc)
        self._respond(h, 201, self._checked("loadtest-started/0", {"run_id": doc["run_id"]}))

    def _loadtest_end(self, h: BaseHTTPRequestHandler, run_id: str, raw: bytes) -> None:
        body: dict[str, Any] | None = None
        if raw:
            body = self._json_body(h, raw)
            if body is None:
                return
            errors = schema_errors("loadtest-end/0", body)
            if errors:
                self._reject(h, 400, f"load-test end invalid: {errors}")
                return
        with self.lock:
            started = any(d["run_id"] == run_id for d in self.state.loadtest_started)
            if started:
                self.state.loadtest_ended.append((run_id, body))
        if not started:
            self._reject(h, 404, f"unknown load-test run {run_id}")
            return
        self._respond(h, 202, self._checked("loadtest-ended/0", {"run_id": run_id, "analysis_id": f"a-{run_id}"}))
