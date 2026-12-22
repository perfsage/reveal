"""Per-request CSV log readable by PerfSage Reveal (the format of ``integrations/locust/reveal_locust.py``).

Kept for existing users of ``from reveal_locust import install``; new setups should prefer
``--reveal-ingest-out`` (``perfsage.ingest/0``), which also carries the Run Context.
"""

from __future__ import annotations

import atexit
import csv
import os
import threading
import time
from typing import Any, TextIO

COLUMNS = (
    "timestamp",
    "name",
    "response_time",
    "response_length",
    "success",
    "exception",
    "request_type",
    "user_count",
)


class RequestLog:
    """Thread-safe CSV writer; one row per finished request."""

    def __init__(self, path: str) -> None:
        self._lock = threading.Lock()
        self._file: TextIO = open(path, "w", newline="", encoding="utf-8")  # noqa: SIM115
        self._writer = csv.writer(self._file)
        self._writer.writerow(COLUMNS)
        self.environment: Any = None
        atexit.register(self.close)

    def on_request(
        self,
        request_type: str,
        name: str,
        response_time: float,
        response_length: int,
        exception: BaseException | None = None,
        start_time: float | None = None,
        **_: Any,
    ) -> None:
        runner = getattr(self.environment, "runner", None)
        users = getattr(runner, "user_count", 0) if runner is not None else 0
        ts = start_time if start_time is not None else time.time() - response_time / 1000.0
        row = (
            f"{ts:.3f}",
            name,
            f"{response_time:.3f}",
            int(response_length or 0),
            "False" if exception else "True",
            repr(exception) if exception else "",
            request_type,
            users,
        )
        with self._lock:
            self._writer.writerow(row)

    def close(self) -> None:
        with self._lock:
            if not self._file.closed:
                self._file.close()


def install(events: Any, path: str | None = None) -> RequestLog:
    """Registers the listener on Locust's ``events`` and returns the log."""
    target = path or os.environ.get("REVEAL_LOCUST_LOG")
    if not target:
        raise ValueError("reveal_locust.install needs a path argument or the REVEAL_LOCUST_LOG environment variable")
    log = RequestLog(target)
    events.request.add_listener(log.on_request)

    def bind(environment: Any, **_: Any) -> None:
        log.environment = environment

    events.init.add_listener(bind)
    return log
