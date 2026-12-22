# Changelog

All notable changes to **PerfSage Reveal** are documented here.
Version numbers follow [Semantic Versioning](https://semver.org/) and align with git tags (`v2.0.0`).

## [2.1.0] — Unreleased

### Upgrading from 2.0
- **The server binds `127.0.0.1` by default** (was `0.0.0.0`).
- **Listening beyond the local machine needs authentication.** Set `PERFSAGE_ADMIN_PASSWORD` (or create a token, or configure an SSO proxy header), or set `REVEAL_INSECURE_NO_AUTH=true`. Docker and Compose users must add one of these or the container exits with an explanation. A `.env` copied from 2.0 contains `HOST=0.0.0.0`, so the same applies to it.
- Reverse proxies must pass the original `Host` header: browser posts with a mismatching `Origin` are refused.
- Without authentication, a loopback server answers only to `localhost`, `127.0.0.1` and `[::1]`; other `Host` names get `421`. A local reverse proxy needs `REVEAL_ALLOWED_HOSTS`.
- `GET`/`HEAD /healthz` is exempt from the `Host` restriction.
- With `REVEAL_TRUSTED_USER_HEADER` set, the same `Host` restriction applies to every request on any bind address: set `REVEAL_ALLOWED_HOSTS` to the public hostname.
- New bundles use the `RVL2` format, which 2.0 cannot read; 2.1 still reads `RVL1`.

### Added
- **Run metadata:** project, scenario, run id, release, git SHA, environment, testbed fingerprint, CI provider and build URL, branch, tags and a PerfSage Run Context document, accepted by every upload endpoint. `GET|PATCH /api/reports/{id}/metadata`, list filters `project`, `scenario`, `environment`, chips and an edit form on the report page, and new columns in the report list.
- `reveal analyze --project --scenario --release --env --tag --run-context`, with CI variables captured from GitHub Actions, GitLab CI and Jenkins, reported under `run` in `--json`.
- **Authentication:** scoped API tokens (`reveal token create|list|revoke`, only the secret's SHA-256 is stored), an admin sign-in form, a trusted SSO proxy header, and an Origin check on browser posts, a `Host` allow-list against DNS rebinding, and a per-address login rate limit (`REVEAL_TRUSTED_PROXY` behind a proxy). `reveal serve --insecure-no-auth`.
- **Share links:** expiring, revocable read-only links to one report (`/s/{token}`, 1 hour to 90 days), created from the report page or `POST /api/reports/{id}/shares`. They open without signing in, even with authentication on; only a hash of the link is stored.
- **Baseline:** the last passing run of the same project, scenario and environment (passing its uploaded CI gate, else the server's SLO check), with deltas on the report page, `GET /api/reports/{id}/baseline` and an upload field `gate`, shown on the report page next to the server's own verdict.
- **`perfsage.yaml` 0.1** in `reveal analyze` (`./perfsage.yaml`, `--config`, `--no-config`): SLOs with percentile method and window drive the gate and JUnit; project, scenario and environment defaults; an environment version probe fills the release; secret-looking values are warned about, and `token_env` cannot name a CI credential (`GITHUB_TOKEN`, `GH_TOKEN`, `ACTIONS_*`, `CI_JOB_TOKEN`).
- `reveal analyze --upload` / `--reveal-url`: uploads with a PerfSage Run Context 1.0 document and the gate (token from `REVEAL_TOKEN` or `integrations.reveal.token_env`), then reports the server's baseline (a server without baselines, such as 2.0, is a warning). `--baseline FILE.rvl`, `--fail-on-regression` (exit `3`; a usage error without a baseline or upload), `--markdown`, `--name`.
- **`perfsage.ingest/0`** NDJSON records (plain, `.gz`, `.zst`), auto-detected; a Run Context header supplies the run metadata, in `reveal analyze` and in uploads to the server, at the lowest precedence.
- **GitHub Action** (`uses: perfsage/reveal@v2.1.0`): checksum-verified binary download, gate, job summary, one pull-request comment with the verdict and the baseline delta (only its own comment is updated; `reveal` runs without the GitHub token). **GitLab CI template** with a merge-request note on the project's own merge request, JUnit and dotenv artifacts.
- **Windows:** x86_64 release zip, Windows in CI, Chrome and Edge found for PDF export.

### Changed
- With `perfsage.yaml` SLOs, `--junit` has one test case per SLO; without them it is unchanged. A breach is printed even without `--fail-on-breach`.
- Report bundles carry a schema version, so later releases can change the report layout without breaking stored ones.
- Reading a bundle is size-limited, so a corrupt file fails with an error instead of exhausting memory.

### Fixed
- **One implausible timestamp could exhaust memory.** A request stamped at `0`, before 2000 or near the 64-bit limit (in any format, e.g. a JTL `timeStamp=0`) made ingest allocate gigabytes or abort. Start times before 2000-01-01 or more than a year ahead are now rejected and reported with an example, and time series coarsen their buckets instead of allocating; a range even daily buckets cannot hold is an error.
- Server errors (`500`) no longer include file paths; they give a reference to the server log.
- **Run duration and throughput** now end at the last request to finish. 2.0 used the last start plus the longest response time of the whole run, so one slow request could stretch the duration and understate throughput. Reports analysed by 2.0 keep their stored values; upload the file again to recompute them.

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
