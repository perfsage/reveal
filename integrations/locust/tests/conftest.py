from __future__ import annotations

from collections.abc import Iterator
from pathlib import Path

import locust  # noqa: F401  # gevent monkey-patching must happen before any test starts threads
import pytest

import reveal_locust

PACKAGE_DIR = Path(__file__).parent.parent / "src" / "reveal_locust"


@pytest.fixture(autouse=True, scope="session")
def _package_is_not_shadowed() -> Iterator[None]:
    # integrations/locust/reveal_locust.py (the legacy single file) must not shadow the package.
    assert Path(reveal_locust.__file__).resolve().parent == PACKAGE_DIR.resolve(), reveal_locust.__file__
    yield
