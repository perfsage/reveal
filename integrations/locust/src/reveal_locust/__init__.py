"""reveal-locust: stream Locust runs to PerfSage Reveal.

``import reveal_locust`` in a locustfile registers the ``--reveal-*`` and ``--signalpilot-*`` options.
``install`` is the per-request CSV log of the original ``reveal_locust.py`` single file.
"""

from __future__ import annotations

import os

from locust import events as _events

from .csvlog import COLUMNS, RequestLog, install
from .plugin import Config, RevealLocust, register

__version__ = "0.1.0"
__all__ = ["COLUMNS", "Config", "RequestLog", "RevealLocust", "__version__", "install", "register"]

register(_events)

if os.environ.get("REVEAL_LOCUST_LOG"):
    install(_events)
