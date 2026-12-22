"""HTTP clients for the Reveal live-run API and the SignalPilot load-test API (perfsage-spec protocols v0).

Outbound requests only. The bearer token is sent in a header and never appears in messages, and
credentials in a base URL are redacted.
"""

from __future__ import annotations

import json
import urllib.error
import urllib.request
from dataclasses import dataclass
from datetime import datetime, timezone
from email.utils import parsedate_to_datetime
from typing import Any
from urllib.parse import quote, urlsplit, urlunsplit

from .runcontext import rfc3339

RETRYABLE_STATUS = frozenset({0, 408, 425, 429, 500, 502, 503, 504})


class ApiError(Exception):
    """A request failed. ``status`` is 0 for network errors; ``retry_after_s`` comes from ``Retry-After``."""

    def __init__(self, message: str, status: int, retry_after_s: float | None = None, retryable: bool | None = None):
        super().__init__(message)
        self.status = status
        self.retry_after_s = retry_after_s
        self.retryable = status in RETRYABLE_STATUS if retryable is None else retryable


@dataclass(frozen=True)
class LiveRun:
    """``created`` is false when Reveal already had a live run with this ``run_id`` (HTTP 200 instead of 201)."""

    id: str
    created: bool


@dataclass(frozen=True)
class FrameAck:
    ack: int
    abort: bool
    reason: str | None


def parse_retry_after(value: str | None, now: datetime | None = None) -> float | None:
    """Seconds to wait from a ``Retry-After`` header (delta-seconds or HTTP-date); ``None`` if absent or invalid."""
    if value is None:
        return None
    text = value.strip()
    try:
        return max(0.0, float(int(text)))
    except ValueError:
        pass
    try:
        at = parsedate_to_datetime(text)
    except (TypeError, ValueError):
        return None
    if at.tzinfo is None:
        at = at.replace(tzinfo=timezone.utc)
    current = now or datetime.now(timezone.utc)
    return max(0.0, (at - current).total_seconds())


def redact(url: str) -> str:
    parts = urlsplit(url)
    if parts.username is None and parts.password is None:
        return url
    host = parts.hostname or ""
    if parts.port is not None:
        host = f"{host}:{parts.port}"
    return urlunsplit((parts.scheme, f"***@{host}", parts.path, parts.query, parts.fragment))


def _base_url(url: str) -> str:
    if not url or not url.strip():
        raise ValueError(f"A base URL is required, got {url!r}")
    u = url.strip().rstrip("/")
    if not (u.startswith("http://") or u.startswith("https://")):
        raise ValueError(f"Base URL must start with http:// or https://, got {redact(u)!r}")
    return u


def _snippet(raw: bytes) -> str:
    text = raw.decode("utf-8", "replace").strip()
    if not text:
        return ""
    return ": " + (text if len(text) <= 200 else text[:200] + "...")


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args: Any, **kwargs: Any) -> None:
        return None


class HttpClient:
    def __init__(self, base_url: str, token: str | None, timeout_s: float = 10.0) -> None:
        self.base_url = _base_url(base_url)
        self._token = token.strip() if token and token.strip() else None
        self.timeout_s = timeout_s
        self._opener = urllib.request.build_opener(_NoRedirect())

    def _post(self, path: str, body: bytes, content_type: str | None, encoding: str | None) -> object:
        return self._post_status(path, body, content_type, encoding)[1]

    def _post_status(
        self, path: str, body: bytes, content_type: str | None, encoding: str | None
    ) -> tuple[int, object]:
        shown = f"POST {redact(self.base_url)}{path}"
        req = urllib.request.Request(self.base_url + path, data=body, method="POST")
        req.add_header("Accept", "application/json")
        if content_type:
            req.add_header("Content-Type", content_type)
        if encoding:
            req.add_header("Content-Encoding", encoding)
        if self._token:
            req.add_header("Authorization", f"Bearer {self._token}")
        try:
            with self._opener.open(req, timeout=self.timeout_s) as resp:
                status = resp.status
                raw = resp.read()
        except urllib.error.HTTPError as e:
            raw = e.read() if e.fp is not None else b""
            retry = parse_retry_after(e.headers.get("Retry-After")) if e.headers else None
            raise ApiError(f"{shown} returned HTTP {e.code}{_snippet(raw)}", e.code, retry) from e
        except (urllib.error.URLError, OSError) as e:
            reason = e.reason if isinstance(e, urllib.error.URLError) else e
            raise ApiError(f"{shown} failed: {type(reason).__name__}: {reason}", 0) from e
        if not 200 <= status < 300:
            raise ApiError(f"{shown} returned HTTP {status}{_snippet(raw)}", status)
        if not raw:
            return status, {}
        try:
            return status, json.loads(raw)
        except ValueError as e:
            raise ApiError(f"{shown} returned HTTP {status} with a body that is not JSON{_snippet(raw)}", status,
                           retryable=False) from e  # fmt: skip

    def _post_json(self, path: str, doc: dict[str, Any]) -> object:
        return self._post_json_status(path, doc)[1]

    def _post_json_status(self, path: str, doc: dict[str, Any]) -> tuple[int, object]:
        body = json.dumps(doc, ensure_ascii=False, allow_nan=False, separators=(",", ":")).encode("utf-8")
        return self._post_status(path, body, "application/json", None)

    def _require_text(self, body: object, field: str, contract: str, path: str) -> str:
        value = body.get(field) if isinstance(body, dict) else None
        if not isinstance(value, str) or not value:
            raise ApiError(f"POST {path} response does not match {contract}: no non-empty '{field}' string in "
                           f"{str(body)[:200]}", 200, retryable=False)  # fmt: skip
        return value


class RevealClient(HttpClient):
    """``POST /api/live/runs``, ``.../frames?seq=N&producer=P`` and ``.../finish``."""

    def open_run(self, run_context: dict[str, Any]) -> LiveRun:
        """Creates the live run, or re-attaches when Reveal already has its ``run_id``."""
        path = "/api/live/runs"
        status, body = self._post_json_status(path, run_context)
        return LiveRun(self._require_text(body, "id", "perfsage.live.run-created/0", path), created=status == 201)

    def create_run(self, run_context: dict[str, Any]) -> str:
        """Like :meth:`open_run`, returning only the live id."""
        return self.open_run(run_context).id

    def post_frame(self, live_id: str, seq: int, producer: str, gz_ndjson: bytes) -> FrameAck:
        path = f"/api/live/runs/{quote(live_id, safe='')}/frames?seq={seq}&producer={quote(producer, safe='')}"
        body = self._post(path, gz_ndjson, "application/x-ndjson", "gzip")
        ack = body.get("ack") if isinstance(body, dict) else None
        abort = body.get("abort") if isinstance(body, dict) else None
        reason = body.get("reason") if isinstance(body, dict) else None
        if not isinstance(ack, int) or isinstance(ack, bool) or ack < 0:
            raise ApiError(f"POST {path} response does not match perfsage.live.frame-ack/0: 'ack' must be a "
                           f"non-negative integer, got {ack!r}", 200, retryable=False)  # fmt: skip
        if not isinstance(abort, bool):
            raise ApiError(f"POST {path} response does not match perfsage.live.frame-ack/0: 'abort' must be a "
                           f"boolean, got {abort!r}", 200, retryable=False)  # fmt: skip
        if reason is not None and not isinstance(reason, str):
            raise ApiError(f"POST {path} response does not match perfsage.live.frame-ack/0: 'reason' must be a "
                           f"string or null, got {reason!r}", 200, retryable=False)  # fmt: skip
        return FrameAck(ack=ack, abort=abort, reason=reason)

    def finish(self, live_id: str) -> str:
        """Finalises the live run (repeatable); returns the report id."""
        path = f"/api/live/runs/{quote(live_id, safe='')}/finish"
        return self._require_text(self._post(path, b"", None, None), "report_id", "perfsage.live.run-finished/0",
                                  path)  # fmt: skip


class SignalPilotClient(HttpClient):
    """``POST /api/loadtest/runs`` and ``POST /api/loadtest/runs/{run_id}/end`` on ``signalpilot ui``."""

    def start(self, run_context: dict[str, Any]) -> str:
        sut = run_context.get("sut")
        k8s = sut.get("k8s") if isinstance(sut, dict) else None
        namespace = k8s.get("namespace") if isinstance(k8s, dict) else None
        if not isinstance(namespace, str) or not namespace.strip():
            raise ValueError(
                "SignalPilot load-test mode needs sut.k8s.namespace in the Run Context (set --signalpilot-namespace "
                f"or SIGNALPILOT_NAMESPACE) for run {run_context.get('run_id')}"
            )
        path = "/api/loadtest/runs"
        return self._require_text(self._post_json(path, run_context), "run_id", "perfsage.loadtest.started/0", path)

    def end(self, run_id: str, end: datetime) -> str:
        """Ends the load-test window; returns the analysis id."""
        path = f"/api/loadtest/runs/{quote(run_id, safe='')}/end"
        body = self._post_json(path, {"end": rfc3339(end)})
        return self._require_text(body, "analysis_id", "perfsage.loadtest.ended/0", path)
