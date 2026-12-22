from __future__ import annotations

from collections.abc import Iterator
from pathlib import Path

import locust  # noqa: F401  # gevent monkey-patching must happen before any test starts threads
import pytest

import reveal_locust


@pytest.fixture(autouse=True, scope="session")
def _package_is_not_shadowed() -> Iterator[None]:
    # integrations/locust/reveal_locust.py (the legacy single file) must not shadow the package,
    # which may be the editable src/ tree or an installed wheel.
    assert Path(reveal_locust.__file__).name == "__init__.py", reveal_locust.__file__
    yield
