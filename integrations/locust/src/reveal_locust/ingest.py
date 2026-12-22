"""``perfsage.ingest/0`` records: encoding, conversion from Locust's ``request`` event, and file output."""

from __future__ import annotations

import gzip
import io
import json
import math
import threading
import time
from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path
from types import TracebackType
from typing import IO, Any

SCHEMA = "perfsage.ingest/0"
#: Substituted for empty Locust names, because the protocol requires a non-empty ``l``.
EMPTY_LABEL = "(empty label)"
SUFFIXES = (".ndjson", ".ndjson.gz", ".ndjson.zst")


@dataclass(frozen=True)
class IngestRecord:
    """One request. ``None`` fields are omitted from the encoded line."""

    t: int
    e: int
    l: str  # noqa: E741  # the wire name
    s: bool
    c: str | None = None
    m: str | None = None
    b: int | None = None
    sb: int | None = None
    u: int | None = None
    tid: str | None = None
    g: str | None = None
    lat: int | None = None
    con: int | None = None


def _dumps(doc: dict[str, Any]) -> str:
    return json.dumps(doc, ensure_ascii=False, allow_nan=False, separators=(",", ":"))


def record_json(r: IngestRecord) -> dict[str, Any]:
    doc: dict[str, Any] = {"t": r.t, "e": max(0, r.e), "l": r.l or EMPTY_LABEL, "s": r.s}
    if r.c:
        doc["c"] = r.c
    if not r.s and r.m:
        doc["m"] = r.m
    for key in ("b", "sb", "u"):
        v = getattr(r, key)
        if v is not None and v >= 0:
            doc[key] = v
    if r.tid:
        doc["tid"] = r.tid
    if r.g:
        doc["g"] = r.g
    for key in ("lat", "con"):
        v = getattr(r, key)
        if v is not None and v >= 0:
            doc[key] = v
    return doc


def encode_record(r: IngestRecord) -> str:
    """One NDJSON line without the trailing newline."""
    return _dumps(record_json(r))


def encode_header(run_context: dict[str, Any] | None) -> str:
    doc: dict[str, Any] = {"schema": SCHEMA}
    if run_context is not None:
        doc["run"] = run_context
    return _dumps(doc)


def record_from_locust(
    *,
    name: str,
    response_time: float,
    response_length: int | None,
    response: Any,
    exception: BaseException | None,
    start_time: float | None,
    users: int | None,
    generator: str | None,
    now: Callable[[], float] = time.time,
) -> IngestRecord:
    """Converts the arguments of Locust's ``request`` event.

    ``start_time`` (epoch seconds) is the request start; without it the start is derived from the
    current time minus ``response_time``. ``c`` is written only for a real status code (> 0).
    """
    if response_time is None or not math.isfinite(response_time):
        raise ValueError(f"Locust reported response_time={response_time!r} for request {name!r}; expected finite ms")
    t = math.floor(start_time * 1000.0) if start_time is not None else math.floor(now() * 1000.0 - response_time)
    status = getattr(response, "status_code", None)
    code = str(status) if isinstance(status, int) and not isinstance(status, bool) and status > 0 else None
    message = None
    if exception is not None:
        text = str(exception)
        message = f"{type(exception).__name__}: {text}" if text else type(exception).__name__
    length = int(response_length) if response_length else None
    return IngestRecord(
        t=max(0, t),
        e=max(0, round(response_time)),
        l=name or EMPTY_LABEL,
        s=exception is None,
        c=code,
        m=message,
        b=length,
        u=users,
        g=generator,
    )


class IngestWriter:
    """Thread-safe ``perfsage.ingest/0`` file writer; the compression follows the suffix.

    ``.ndjson.zst`` needs the ``zstandard`` package (``pip install 'reveal-locust[zstd]'``).
    """

    def __init__(self, path: str | Path, run_context: dict[str, Any] | None) -> None:
        self.path = Path(path)
        name = self.path.name
        if not name.endswith(SUFFIXES):
            raise ValueError(f"Ingest output {self.path} must end in .ndjson, .ndjson.gz or .ndjson.zst")
        self._lock = threading.Lock()
        self._closers: list[IO[bytes] | gzip.GzipFile] = []
        self.path.parent.mkdir(parents=True, exist_ok=True)
        raw: IO[bytes] = open(self.path, "wb")  # noqa: SIM115  # closed in close()
        binary: IO[bytes] | gzip.GzipFile
        if name.endswith(".gz"):
            binary = gzip.GzipFile(fileobj=raw, mode="wb")
            self._closers = [binary, raw]
        elif name.endswith(".zst"):
            try:
                import zstandard
            except ImportError as e:
                raw.close()
                self.path.unlink(missing_ok=True)
                raise ValueError(
                    f"Writing {self.path} needs the zstandard package: pip install 'reveal-locust[zstd]'"
                ) from e
            binary = zstandard.ZstdCompressor().stream_writer(raw, closefd=True)
            self._closers = [binary]
        else:
            binary = raw
            self._closers = [raw]
        self._text = io.TextIOWrapper(binary, encoding="utf-8", newline="\n", write_through=False)
        self._closed = False
        self.records = 0
        self._text.write(encode_header(run_context) + "\n")

    def write(self, record: IngestRecord) -> None:
        line = encode_record(record) + "\n"
        with self._lock:
            if self._closed:
                raise RuntimeError(f"Ingest output {self.path} is closed; cannot write record for {record.l!r}")
            self._text.write(line)
            self.records += 1

    def close(self) -> None:
        with self._lock:
            if self._closed:
                return
            self._closed = True
            self._text.flush()
            self._text.detach()
            for f in self._closers:
                f.close()

    def __enter__(self) -> IngestWriter:
        return self

    def __exit__(
        self, exc_type: type[BaseException] | None, exc: BaseException | None, tb: TracebackType | None
    ) -> None:
        self.close()
