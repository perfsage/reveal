# Changelog

All notable changes to **reveal-locust** are documented here. Versions follow [Semantic Versioning](https://semver.org/); release tags are `reveal-locust-v<version>`.

## [0.1.0] — Unreleased

First release as a package (`pip install reveal-locust`), built from the single-file `reveal_locust.py` in the Reveal repository.

### Added
- `import reveal_locust` registers `--reveal-*` and `--signalpilot-*` Locust options, each with an environment variable.
- Run Context (`perfsage.run-context/1.0`) for every test: users, spawn rate, run time, `LoadTestShape` class, user classes, host, a SHA-256 of the locustfiles, generator hosts and CI variables (GitHub Actions, GitLab, Jenkins, Azure Pipelines, CircleCI, Buildkite).
- `--reveal-ingest-out`: every request as `perfsage.ingest/0` NDJSON (`.ndjson`, `.ndjson.gz`, `.ndjson.zst` with the `zstd` extra).
- `--reveal-url`: live frames to Reveal's live API, one gzip frame per second per producer, numbered per producer. 429 `Retry-After` is honoured and retries back off. Frames are written to a disk spool before sending and replayed in order after an outage. An `abort` in a frame acknowledgement stops Locust with exit code 1 and logs the reason.
- `reveal-locust replay`: sends frames left in the spool and finishes their live runs once the owner's spool is replayed (or with `--finish`). Spools in use by a running test are locked and skipped.
- Distributed runs: the master creates the live run and finishes it once every worker has delivered its frames; each worker posts its own frames as a producer and writes its worker id and user count in every record.
- A `run_id` that Reveal already has is refused, since Reveal would ignore the new frames as repeats.
- `--signalpilot-url`: notifies SignalPilot's load-test mode at test start and end.
- End-of-run table with mean, p50, p95, p99, max, failures by reason and the slowest requests per label, using Reveal's sketch.
- Exit code 2 when live frames are left undelivered, a worker leaves or does not report, records are dropped or SignalPilot cannot be notified, including when Locust is stopped with Ctrl-C or SIGTERM.
- Locust 2.20 to 2.30 are supported; `generator.plan_hash` needs Locust 2.31 or later.

### Unchanged
- `install(events, path)` and `REVEAL_LOCUST_LOG` write the same per-request CSV as the single file, which still works on its own.

[0.1.0]: https://github.com/perfsage/reveal/tree/main/integrations/locust
