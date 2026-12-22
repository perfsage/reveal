"""``reveal-locust replay``: send frames that a run left in its spool, then finish the live run.

A run is finished only when its owner's spool (the local runner's or the master's) is among the replayed
spools, or with ``--finish``: workers' frames may still be on other hosts.
"""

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


def _replay_run(
    run_id: str, spools: list[FrameSpool], url: str | None, token: str | None, timeout_s: float, force_finish: bool
) -> bool:
    """Sends every producer's frames, then finishes the run once and deletes the spools. True when done."""
    busy = [s for s in spools if not s.acquire_lock()]
    if busy:
        for s in spools:
            s.release_lock()
        print(f"Run {run_id}: skipped, spool {busy[0].dir} is in use by a running process", file=sys.stderr)
        return False
    try:
        client = RevealClient(url or spools[0].reveal_url(), token)
        live_id = next((lid for s in spools if (lid := s.live_id())), None)
        try:
            if live_id is None:
                live_id = client.create_run(spools[0].run_context())
            for s in spools:
                if s.live_id() is None:
                    s.set_live_id(live_id)
        except ApiError as e:
            print(f"Run {run_id}: not delivered, creating the live run failed: {e}", file=sys.stderr)
            return False
        # owners last: no producer's frames may arrive after the run is finished
        for s in sorted(spools, key=lambda sp: sp.owner()):
            pending = s.pending_frames()
            pub = LivePublisher(client, s, PublisherOptions(honor_abort=False), on_abort=lambda reason: None,
                                allow_existing_run=True)  # fmt: skip
            pub.start()
            result = pub.finish(timeout_s, finish_run=False)
            if not result.drained:
                print(f"Run {run_id}, producer {s.producer()}: not delivered ({result.error}); kept in {s.dir}",
                      file=sys.stderr)  # fmt: skip
                return False
            print(f"Run {run_id}, producer {s.producer()}: sent {pending} frames to {client.base_url}")
        if not force_finish and not any(s.owner() for s in spools):
            for s in spools:
                s.delete_all()
            print(f"Run {run_id}: frames delivered; the run stays open until you replay the owner's spool "
                  "(on the master host) or run replay with --finish")  # fmt: skip
            return True
        try:
            report_id = client.finish(live_id)
        except ApiError as e:
            print(f"Run {run_id}: frames sent but finishing live run {live_id} failed: {e}; spools kept",
                  file=sys.stderr)  # fmt: skip
            return False
        for s in spools:
            s.delete_all()
        print(f"Run {run_id}: finished as report {report_id}")
        return True
    finally:
        for s in spools:
            s.release_lock()


def _replay(paths: list[Path], url: str | None, token: str | None, timeout_s: float, force_finish: bool) -> int:
    failures = 0
    by_run: dict[str, list[FrameSpool]] = defaultdict(list)
    for p in paths:
        try:
            spool = FrameSpool.open(p)
            by_run[spool.run_id()].append(spool)
        except (OSError, ValueError, KeyError) as e:
            print(f"Spool {p}: skipped: {e}", file=sys.stderr)
            failures += 1
    for run_id, run_spools in sorted(by_run.items()):
        try:
            done = _replay_run(run_id, run_spools, url, token, timeout_s, force_finish)
        except OSError as e:
            print(f"Run {run_id}: not delivered, spool I/O failed: {e}", file=sys.stderr)
            done = False
        if not done:
            failures += 1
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
    replay.add_argument("--finish", action="store_true",
                        help="Finish runs whose owner spool (local runner or master) is not replayed")  # fmt: skip
    args = parser.parse_args(argv)
    paths = find_spools(Path(args.path))
    if not paths:
        print(f"No reveal-locust spools under {args.path}")
        return 0
    return _replay(paths, args.reveal_url, args.reveal_token, args.timeout, args.finish)


if __name__ == "__main__":
    raise SystemExit(main())
