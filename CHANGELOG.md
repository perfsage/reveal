# Changelog

All notable changes to **PerfSage Reveal** are documented here.
Version numbers follow [Semantic Versioning](https://semver.org/) and align with git tags (`v2.0.0`).

## [Unreleased]

### Added
- **`reveal-locust` 0.1.0** (`integrations/locust/`, published to PyPI separately on `reveal-locust-v*` tags): Run Context for Locust tests, `perfsage.ingest/0` NDJSON output, live frames for the Reveal live API with a disk spool, `Retry-After` handling, abort and `reveal-locust replay`, master/worker support and optional SignalPilot start/end notification. The single-file `reveal_locust.py` CSV listener is unchanged. See [integrations/locust/CHANGELOG.md](integrations/locust/CHANGELOG.md).

## [2.0.0] — 2026-12-20

A ground-up rewrite in Rust. One process replaces FastAPI, Redis and the arq worker.

### Added
- **20 GB files and beyond.** Results are streamed once, in parallel, into mergeable statistics (700 to 910 MB/s on 8 cores; a 20 GB file with 153 million samples takes 22 s at a peak of 870 MB). The 2 GB upload cap is gone; the default limit is 64 GiB.
- **k6, Locust and Gatling** next to JMeter: k6 JSON and CSV, Locust per-request logs (with a ready-made listener, `integrations/locust/reveal_locust.py`) and `--csv` stats history, Gatling `simulation.log`, and any CSV through an in-browser column mapping. `.gz` and `.zst` are decoded while streaming.
- **Charts in milliseconds.** All 29 charts are built from the in-memory summary in under 100 ms in total, even for a 20 GB file, sampled and down-sampled to the screen width. Charts load lazily as you scroll.
- **Global time brush and label filter**, synchronised to the URL, so a zoomed view can be shared.
- **Run comparison** (`/compare`, `GET /api/compare`): baseline against candidate, with regression rules (latency up more than 10 % and 5 ms, error rate up 0.5 points, throughput down more than 10 %).
- **CI gate**: `reveal analyze --fail-on-breach --junit slo.xml --json`; exit status 2 on a breached objective.
- **Chunked, resumable uploads** with live progress (SSE), cancel, and a clear message when a file cannot be recognised.
- Light and dark themes, report search and sorting, an SLO editor on every report, a rejected-rows panel, and charts that explain why they are unavailable for a source.
- Self-contained HTML export (works offline) and PDF export with vector charts, cached and regenerated when the name or SLO changes.
- `reveal migrate` converts 1.x reports in place; `reveal gen` produces synthetic data in every format; `scripts/bench.sh` and `scripts/smoke.sh`.
- Release binaries for Linux and macOS, and a multi-arch Docker image that no longer bundles Redis or supervisord.

### Changed
- **Apdex** is computed with the configured threshold T instead of a fixed 0.5 s.
- The headline **error rate** is the true overall rate (failed requests over all requests); 1.x averaged the per-label rates. The old figure is still available as `error_rate_label_mean_pct` in the analysis JSON.
- The **bytes chart** now plots bytes per second, labelled accordingly.
- Charts are rendered with ECharts instead of Plotly; chart ids are unchanged.
- Upload API: `202 {report_id, job_id}`; failures return `413` (too large), `415` (not a results file) and `422` (could not be parsed) with a `detail` message.
- Docker: `REDIS_URL`, `BROWSER_PATH` and `CHROME_PATH` are gone; PDF export uses `CHROME_BIN`.

### Removed
- The Python implementation, Redis and the worker process. WeasyPrint and Kaleido are no longer needed.

[2.0.0]: https://github.com/perfsage/reveal/releases/tag/v2.0.0

## [0.1.1] — 2026-05-27

### Changed
- 🏷 **Rebrand** from *PerfSage JMeter Analyser* → **PerfSage Reveal**
- GitHub repo: `perfsage/reveal` · Docker image: `perfsage/reveal`

## [0.1.0] — 2026-05-26

### Added
- 🚀 Single-container Docker image (Redis + arq worker + uvicorn via supervisord)
- 📊 **29 expert-grade visualizations** — scatter, heatmaps, CDF, APDEX, SLO gauges, and more
- 🧠 AI narrative insights (OpenAI, Anthropic, Gemini) with encrypted key storage
- 📄 Standalone **HTML** and **PDF** export (WeasyPrint + kaleido chart rendering)
- 🔍 Expert recommendations — tail latency, saturation knee, error spikes, SLO violations
- 📁 Persistent reports with Parquet storage and paginated report list
- 🧪 E2E tests including large-dataset (4,500+ row) PDF export validation

### Fixed
- 🐛 PDF chart export in Docker — supervisord now sets `HOME`, `BROWSER_PATH`, and `CHROME_PATH` for the `perfsage` user

[0.1.1]: https://github.com/perfsage/reveal/releases/tag/v0.1.1
[0.1.0]: https://github.com/perfsage/reveal/releases/tag/v0.1.0
