"""The single-file ``integrations/locust/reveal_locust.py`` stays importable and in step with the package."""

from __future__ import annotations

import importlib.util
from pathlib import Path
from types import ModuleType, SimpleNamespace

from locust.event import Events

from reveal_locust import csvlog

LEGACY = Path(__file__).parent.parent / "reveal_locust.py"


def load_legacy() -> ModuleType:
    spec = importlib.util.spec_from_file_location("legacy_reveal_locust", LEGACY)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def drive(install: object, path: Path) -> None:
    events = Events()
    log = install(events, str(path))  # type: ignore[operator]
    events.init.fire(environment=SimpleNamespace(runner=SimpleNamespace(user_count=4)))
    events.request.fire(request_type="GET", name="/a", response_time=12.5, response_length=10, response=None,
                        exception=None, start_time=1_700_000_000.25, context={}, url="/a")  # fmt: skip
    events.request.fire(request_type="POST", name="/b,\"x\"", response_time=3.0, response_length=0, response=None,
                        exception=ValueError("bad"), start_time=1_700_000_001.0, context={}, url="/b")  # fmt: skip
    log.close()


def test_package_csv_log_matches_the_single_file(tmp_path: Path) -> None:
    legacy = load_legacy()
    assert legacy.COLUMNS == csvlog.COLUMNS
    drive(legacy.install, tmp_path / "legacy.csv")
    drive(csvlog.install, tmp_path / "package.csv")
    assert (tmp_path / "legacy.csv").read_bytes() == (tmp_path / "package.csv").read_bytes()
    lines = (tmp_path / "package.csv").read_text().splitlines()
    assert lines[0] == ",".join(csvlog.COLUMNS)
    assert lines[1] == "1700000000.250,/a,12.500,10,True,,GET,4"
    assert lines[2].endswith(",False,ValueError('bad'),POST,4")
