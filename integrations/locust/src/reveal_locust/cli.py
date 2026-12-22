"""``reveal-locust replay``: send frames that a run left in its spool, then finish the live run."""

from __future__ import annotations

import argparse
import os
import sys
from collections import defaultdict
from pathlib import Path

from . import __version__
from .client import ApiError, RevealClient
from .plugin import default_spool_dir
from .publisher import LivePublisher, PublisherOptions
from .spool import FrameSpool, find_spools


def _replay(paths: list[Path], url: str | None, token: str | None, timeout_s: float) -> int:
    spools = [FrameSpool.open(p) for p in paths]
    by_run: dict[str, list[FrameSpool]] = defaultdict(list)
    for s in spools:
        by_run[s.run_id()].append(s)
    failures = 0
    for run_id, run_spools in sorted(by_run.items()):
        base = url or run_spools[0].reveal_url()
        client = RevealClient(base, token)
        live_id: str | None = next((s.live_id() for s in run_spools if s.live_id()), None)
        try:
            if live_id is None:
                live_id = client.create_run(run_spools[0].run_context())
            for s in run_spools:
                if s.live_id() is None:
                    s.set_live_id(live_id)
        except ApiError as e:
            print(f"Run {run_id}: not delivered, creating the live run failed: {e}", file=sys.stderr)
            failures += 1
            continue
        delivered = True
        report_id: str | None = None
        for s in run_spools:
            pending = s.pending_frames()
            pub = LivePublisher(client, s, PublisherOptions(honor_abort=False), on_abort=lambda reason: None)
            pub.start()
            result = pub.finish(timeout_s)
            if result.drained:
                report_id = result.report_id or report_id
                print(f"Run {run_id}, producer {s.producer()}: sent {pending} frames to {client.base_url}")
            else:
                delivered = False
                print(f"Run {run_id}, producer {s.producer()}: not delivered ({result.error}); kept in {s.dir}",
                      file=sys.stderr)  # fmt: skip
        if not delivered:
            failures += 1
            continue
        try:
            report_id = client.finish(live_id) if report_id is None else report_id
        except ApiError as e:
            print(f"Run {run_id}: frames sent but finishing live run {live_id} failed: {e}", file=sys.stderr)
            failures += 1
            continue
        print(f"Run {run_id}: finished as report {report_id}")
    return 1 if failures else 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(prog="reveal-locust", description="PerfSage Reveal integration for Locust")
    parser.add_argument("--version", action="version", version=f"reveal-locust {__version__}")
    sub = parser.add_subparsers(dest="command", required=True)
    replay = sub.add_parser("replay", help="Send spooled frames to Reveal and finish their live runs")
    replay.add_argument("path", nargs="?", default=str(default_spool_dir()),
                        help=f"Spool root or one spool directory (default: {default_spool_dir()})")  # fmt: skip
    replay.add_argument("--reveal-url", default=os.environ.get("REVEAL_URL"),
                        help="Reveal base URL (default: REVEAL_URL, then the URL recorded in the spool)")  # fmt: skip
    replay.add_argument("--reveal-token", default=os.environ.get("REVEAL_TOKEN"),
                        help="Token with the ingest scope (default: REVEAL_TOKEN)")  # fmt: skip
    replay.add_argument("--timeout", type=float, default=60.0, help="Seconds to wait per producer (default 60)")
    args = parser.parse_args(argv)
    paths = find_spools(Path(args.path))
    if not paths:
        print(f"No reveal-locust spools under {args.path}")
        return 0
    return _replay(paths, args.reveal_url, args.reveal_token, args.timeout)


if __name__ == "__main__":
    raise SystemExit(main())
