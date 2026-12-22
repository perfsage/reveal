"""Write-ahead spool of sealed frames for one producer of one run.

Layout (the same as the Reveal Listener for JMeter): ``<root>/<run_id>/<producer>/frame-<seq>.ndjson.gz``
plus ``manifest.json`` holding the Reveal URL, the Run Context, the live run id once known, whether this
producer owns the run (creates and finishes it) and whether finish was requested. Frames are deleted
only after Reveal acknowledges them, so an outage or crash loses nothing. The manifest never holds secrets.

A process that sends a spool holds an exclusive ``flock`` on its ``lock`` file, so ``reveal-locust replay``
leaves spools of a running test alone. Windows has no ``flock``; there the lock always succeeds.
"""

from __future__ import annotations

import errno
import json
import os
import re
import shutil
import threading
from pathlib import Path
from typing import IO, Any

try:
    import fcntl
except ImportError:  # Windows
    fcntl = None  # type: ignore[assignment]

MANIFEST = "manifest.json"
LOCK = "lock"
MANIFEST_SCHEMA = "perfsage.reveal-locust.spool/1"
_FRAME = re.compile(r"frame-(\d{12})\.ndjson\.gz")


def safe_name(s: str) -> str:
    v = re.sub(r"[^A-Za-z0-9._-]", "_", s)
    return "_" + v.replace(".", "_") if v in ("", ".", "..") else v


def _atomic_write(path: Path, data: bytes) -> None:
    tmp = path.with_name(path.name + ".tmp")
    with open(tmp, "wb") as f:
        f.write(data)
        f.flush()
        os.fsync(f.fileno())
    os.replace(tmp, path)


class FrameSpool:
    def __init__(self, directory: Path, manifest: dict[str, Any]) -> None:
        self.dir = directory
        self._manifest = manifest
        self._lock = threading.Lock()
        self._pending: dict[int, int] = {}
        self._lock_file: IO[bytes] | None = None

    @classmethod
    def create(
        cls, root: str | Path, reveal_url: str, run_context: dict[str, Any], producer: str, *, owner: bool
    ) -> FrameSpool:
        run_id = str(run_context["run_id"])
        directory = Path(root) / safe_name(run_id) / safe_name(producer)
        directory.mkdir(parents=True, exist_ok=True)
        if any(_FRAME.fullmatch(p.name) for p in directory.iterdir()):
            raise FileExistsError(f"Spool directory {directory} already holds frames from an earlier run with run_id "
                                  f"{run_id}; replay it (reveal-locust replay) or remove it first")  # fmt: skip
        manifest: dict[str, Any] = {
            "schema": MANIFEST_SCHEMA,
            "reveal_url": reveal_url,
            "run_id": run_id,
            "producer": producer,
            "owner": owner,
            "live_run_id": None,
            "finish_requested": False,
            "run_context": run_context,
        }
        spool = cls(directory, manifest)
        spool._save()
        return spool

    @classmethod
    def open(cls, directory: str | Path) -> FrameSpool:
        d = Path(directory)
        path = d / MANIFEST
        try:
            manifest = json.loads(path.read_text(encoding="utf-8"))
        except (OSError, ValueError) as e:
            raise ValueError(f"Cannot read spool manifest {path}: {e}") from e
        if not isinstance(manifest, dict) or manifest.get("schema") != MANIFEST_SCHEMA:
            raise ValueError(f"{path} is not a reveal-locust spool manifest (expected schema {MANIFEST_SCHEMA})")
        spool = cls(d, manifest)
        for p in d.iterdir():
            m = _FRAME.fullmatch(p.name)
            if m:
                spool._pending[int(m.group(1))] = p.stat().st_size
        return spool

    def _frame_path(self, seq: int) -> Path:
        return self.dir / f"frame-{seq:012d}.ndjson.gz"

    def _save(self) -> None:
        _atomic_write(self.dir / MANIFEST, json.dumps(self._manifest, indent=2).encode("utf-8"))

    def write(self, seq: int, gz: bytes) -> None:
        """Durably stores frame ``seq`` (temporary file, then rename)."""
        with self._lock:
            _atomic_write(self._frame_path(seq), gz)
            self._pending[seq] = len(gz)

    def read(self, seq: int) -> bytes:
        with self._lock:
            return self._frame_path(seq).read_bytes()

    def delete(self, seq: int) -> None:
        with self._lock:
            self._frame_path(seq).unlink(missing_ok=True)
            self._pending.pop(seq, None)

    def oldest(self) -> int | None:
        with self._lock:
            return min(self._pending) if self._pending else None

    def newest(self) -> int | None:
        with self._lock:
            return max(self._pending) if self._pending else None

    def pending_frames(self) -> int:
        with self._lock:
            return len(self._pending)

    def pending_bytes(self) -> int:
        with self._lock:
            return sum(self._pending.values())

    def reveal_url(self) -> str:
        return str(self._manifest["reveal_url"])

    def run_id(self) -> str:
        return str(self._manifest["run_id"])

    def producer(self) -> str:
        return str(self._manifest["producer"])

    def owner(self) -> bool:
        return bool(self._manifest.get("owner", False))

    def run_context(self) -> dict[str, Any]:
        ctx = self._manifest["run_context"]
        if not isinstance(ctx, dict):
            raise ValueError(f"Spool manifest {self.dir / MANIFEST} has no run_context object")
        return ctx

    def live_id(self) -> str | None:
        with self._lock:
            v = self._manifest.get("live_run_id")
            return v if isinstance(v, str) else None

    def set_live_id(self, live_id: str) -> None:
        with self._lock:
            self._manifest["live_run_id"] = live_id
            self._save()

    def finish_requested(self) -> bool:
        with self._lock:
            return bool(self._manifest.get("finish_requested", False))

    def set_finish_requested(self, requested: bool) -> None:
        with self._lock:
            self._manifest["finish_requested"] = requested
            self._save()

    def holds_lock(self) -> bool:
        return self._lock_file is not None

    def acquire_lock(self) -> bool:
        """Takes the spool's exclusive lock; ``False`` when another process (or handle) holds it."""
        if self._lock_file is not None:
            return True
        f = open(self.dir / LOCK, "ab")  # noqa: SIM115  # held open until release_lock
        if fcntl is not None:
            try:
                fcntl.flock(f.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
            except OSError as e:
                f.close()
                if e.errno in (errno.EAGAIN, errno.EACCES, errno.EWOULDBLOCK):
                    return False
                raise
        self._lock_file = f
        return True

    def release_lock(self) -> None:
        if self._lock_file is not None:
            self._lock_file.close()  # closing releases the flock
            self._lock_file = None

    def delete_all(self) -> None:
        """Removes this spool directory and, when it is then empty, its run directory."""
        with self._lock:
            self.release_lock()
            shutil.rmtree(self.dir, ignore_errors=False)
            self._pending.clear()
            run_dir = self.dir.parent
            try:
                if not any(run_dir.iterdir()):
                    run_dir.rmdir()
            except FileNotFoundError:
                pass  # another producer of the run removed it first
            except OSError as e:
                if e.errno != errno.ENOTEMPTY:  # another producer of the run created its spool meanwhile
                    raise


def find_spools(root: str | Path) -> list[Path]:
    """Spool directories under ``root`` (or ``root`` itself when it is one), sorted by path."""
    r = Path(root)
    if not r.is_dir():
        return []
    if (r / MANIFEST).is_file():
        return [r]
    return sorted(p.parent for p in r.glob("*/*/" + MANIFEST)) + sorted(p.parent for p in r.glob("*/" + MANIFEST))
