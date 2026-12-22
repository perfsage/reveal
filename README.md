<div align="center">

# PerfSage Reveal

### Uncover what your load test really means

**Your load tool reports data. Reveal explains what to do next.** JMeter, k6, Locust and Gatling results from files of 20 GB and more, 29 expert charts, SLO verdicts, tail-latency callouts and plain-English recommendations.

<br />

[![Docker Hub](https://img.shields.io/docker/v/aashu3201/reveal?label=Docker%20Hub&logo=docker&color=2496ED)](https://hub.docker.com/r/aashu3201/reveal)
[![GitHub release](https://img.shields.io/github/v/release/perfsage/reveal?label=release&color=7c6af7)](https://github.com/perfsage/reveal/releases)
[![Rust](https://img.shields.io/badge/rust-stable-000000?logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![License: MIT](https://img.shields.io/badge/license-MIT-0B1F3A)](LICENSE)
[![Website](https://img.shields.io/badge/perfsage.com-reveal-00d4aa)](https://perfsage.com/reveal/)

<br />

[Try it in 60 seconds](#try-it-in-60-seconds) ·
[Symptom → chart](#symptom--chart--kpi) ·
[What you get](#what-you-get) ·
[Formats](#supported-formats) ·
[CI gate](#use-it-as-a-ci-gate) ·
[Install](#installation) ·
[Docs](https://perfsage.com/reveal/) ·
[Playbook](https://perfsage.com/blog/perfsage-reveal-analysis-playbook-which-chart-when/)

<br />

<img src="docs/assets/readme/verdict.png" alt="PerfSage Reveal 2.0 — SLO verdict, KPI cards and time brush for a 400,000-sample JMeter run" width="860" />

<sub>Synthetic 400,000-sample JMeter run generated with <code>reveal gen</code> — verdict, KPIs and findings on one screen.</sub>

</div>

---

## Try it in 60 seconds

One container, one process. No Redis, no workers.

```bash
docker pull aashu3201/reveal:latest

docker run -d \
  --name perfsage-reveal \
  -p 8000:8000 \
  -v perfsage-reveal-data:/app/data \
  -e PERFSAGE_SECRET="change-me-to-a-32-char-random-string" \
  -e PERFSAGE_ADMIN_PASSWORD="choose-a-password" \
  aashu3201/reveal:latest
```

From 2.1 the server refuses to listen beyond the local machine without authentication; see [Securing Reveal](#securing-reveal).

Open **[http://localhost:8000](http://localhost:8000)** → drop a results file → get answers.

> Prefer a single binary or compose? Jump to [Installation](#installation).

---

## Built for big files

Reveal 2.0 is a Rust rewrite. A results file is streamed once, in parallel, into a few megabytes of mergeable statistics; every chart is then built from those statistics, never from the raw rows.

| | |
|---|---|
| Largest file | **20 GB and more**, streamed and never held in memory (1.x topped out around 2 GB) |
| Ingest speed | **700 to 910 MB/s** on an 8-core laptop |
| A 20 GB file (153 million samples) | **22 s**, peak memory 870 MB |
| Building all 29 charts | **under 100 ms even for that 20 GB file**, from the in-memory summary |
| Browser payload per chart | under 400 KB, sampled and down-sampled to the screen width |

Measured on an Apple M1 (8 cores, 16 GB) with `scripts/bench.sh`; run it yourself with `scripts/bench.sh 20GB`. Percentiles are exact per label and within 0.5 % for time buckets.

---

## Why Reveal?

Load tests produce **millions of rows**. Stakeholders need a **release decision** — not another HTML dump of averages.

| JMeter HTML report | PerfSage Reveal |
|--------------------|-----------------|
| Tables & graphs | **Symptom → chart → KPI** triage |
| Averages look green | **p99 / tail ratio** called out |
| You narrate the story | **Recommendations + optional AI** |
| Hard to share cleanly | **One-click HTML / PDF** |

**Mission:** make perf data impossible to ignore and easy to act on.

---

## Symptom → chart → KPI

Stop guessing which tab to open first.

| Symptom | Open first | KPI to decide |
|---------|------------|---------------|
| Users say it's slow, average looks OK | Response time scatter | **p99 ÷ median** (tail ratio) |
| Need a release yes / no | SLO gauges + Apdex | SLO verdict, error % |
| Error rate > 0 | Error sunburst | Errors by label + status |
| Flaky / inconsistent | IQR outlier scatter | CV, outliers beyond IQR |
| Capacity headroom? | RT vs throughput | req/s at knee, p90 at plateau |

Full decision tree → [Field Notes #2 — The Reveal Playbook](https://perfsage.com/blog/perfsage-reveal-analysis-playbook-which-chart-when/)

<p align="center">
  <img src="docs/assets/readme/p99-zoom.png" alt="Percentile bands zoomed to the degradation window with a label filter applied" width="420" />
  &nbsp;
  <img src="docs/assets/readme/compare.png" alt="Run comparison: baseline against candidate with noise thresholds" width="420" />
</p>
<p align="center">
  <img src="docs/assets/readme/small-multiples.png" alt="Per-endpoint latency small multiples showing the same saturation knee" width="560" />
</p>

---

## What you get

| | |
|---|---|
| **29 expert visualizations** | Scatter, heatmaps, CDF, APDEX, SLO gauges, correlation matrices, error sunburst |
| **Smart recommendations** | Tail-latency ratio, saturation knee, error spikes, SLO violations |
| **SLO tracking** | Configurable thresholds, burn-rate timeline, compliance gauges |
| **Optional AI narrative** | GPT-4, Claude, or Gemini — keys encrypted at rest |
| **Shareable exports** | Self-contained HTML (works offline) or print-quality PDF with vector charts |
| **Persistent reports** | Survive restarts: SQLite plus a compact `report.rvl` bundle per run |
| **Compare runs** | Baseline vs candidate: regressions in latency, errors and throughput, per label |
| **Zoom anywhere** | Global time brush and label filter; every chart reloads for the selection |
| **One process** | A single static binary, or one Docker image; no Redis, no queue |

---

## Installation

### Option 1: Docker Hub *(fastest)*

See [Try it in 60 seconds](#try-it-in-60-seconds) above.

Image: [`aashu3201/reveal`](https://hub.docker.com/r/aashu3201/reveal) · tags: `latest`, semver (`2.1.0`), `sha-…` · `linux/amd64` and `linux/arm64`

### Option 2: Docker Compose *(teams / durable config)*

```bash
git clone https://github.com/perfsage/reveal.git
cd reveal

cp .env.example .env
# Set PERFSAGE_SECRET to a random 32+ character string and PERFSAGE_ADMIN_PASSWORD

docker compose up -d
```

Open **http://localhost:8000** · logs: `docker compose logs -f`

### Option 3: Single binary

Download `reveal-<version>-<platform>.tar.gz` from [Releases](https://github.com/perfsage/reveal/releases) (Linux and macOS, x86_64 and arm64; `windows-x86_64.zip` for Windows), check it against the `.sha256` next to it, then:

```bash
PERFSAGE_SECRET="$(openssl rand -hex 24)" ./reveal serve
```

PDF export needs Chrome or Chromium (on Windows also Edge) on the machine (found automatically, or set `CHROME_BIN`). Everything else is built in.

### Option 4: Build from source

```bash
git clone https://github.com/perfsage/reveal.git && cd reveal
cargo build --release -p reveal-cli      # needs a stable Rust toolchain
PERFSAGE_SECRET="$(openssl rand -hex 24)" target/release/reveal serve
```

### Upgrading from 1.x

```bash
reveal migrate --data-dir ./data         # converts existing reports in place, once
```

Reports keep their names, SLO overrides and AI insights. See the [CHANGELOG](CHANGELOG.md) for the three numbers that are computed differently in 2.0.

---

## Usage

```
1. Upload   →  Drop a results file (any size), or paste a snippet
2. Analyse  →  Streamed once; live progress, cancel any time
3. Explore  →  Verdict, KPIs, 29 charts; brush a time range, filter labels
4. Compare  →  Pick two runs and see what regressed
5. Export   →  HTML or PDF from the report page
```

**AI (optional):** Settings → provider + API key → **Generate AI Insights** on any report.

---

## Configuration

| Variable | Default | Description |
|----------|---------|-------------|
| `PERFSAGE_SECRET` | *(required)* | Encrypts AI API keys — **must** be set |
| `DATABASE_URL` | `sqlite:///./data/perfsage.db` | Report metadata |
| `DATA_DIR` | `data` | Report bundles and exports: **mount a volume** |
| `MAX_UPLOAD_BYTES` | `68719476736` (64 GiB) | Max upload size; files are streamed, not buffered |
| `HOST` / `PORT` | `127.0.0.1` / `8000` | Bind address (the Docker image sets `0.0.0.0`) |
| `PERFSAGE_ADMIN_PASSWORD` | unset | Enables the browser sign-in form |
| `REVEAL_TRUSTED_USER_HEADER` | unset | Header an SSO proxy sets to the signed-in user |
| `REVEAL_INSECURE_NO_AUTH` | `false` | Listen beyond this machine without authentication |
| `REVEAL_ALLOWED_HOSTS` | unset | Extra `Host` names served while authentication is off or an SSO header is configured (`name` or `name:port`, comma-separated) |
| `REVEAL_TRUSTED_PROXY` | `false` | Behind a reverse proxy: rate-limit logins by the last `X-Forwarded-For` entry instead of the peer |
| `CHROME_BIN` | auto-detected | Chrome, Chromium or (Windows) Edge for PDF export |
| `DEBUG` | `false` | Verbose logging |

---

## Securing Reveal

On `127.0.0.1` (the default) Reveal needs no sign-in. To listen on any other address, configure authentication, or it refuses to start. `--insecure-no-auth` / `REVEAL_INSECURE_NO_AUTH=true` overrides that: anyone who can reach the port can then read and delete reports.

While authentication is off on `127.0.0.1`, Reveal answers only requests addressed to `localhost`, `127.0.0.1` or `[::1]` (anything else but `/healthz` is `421`), which stops DNS-rebinding web pages. Behind a local reverse proxy, list the public name: `REVEAL_ALLOWED_HOSTS=reveal.corp.example`. Setting it also restricts an insecure non-loopback server to those names (`localhost`, `127.0.0.1` and `[::1]` stay allowed).

> **Warning:** a non-loopback server with `REVEAL_INSECURE_NO_AUTH=true`, including a Docker container published only on your own `localhost`, can be read and changed by any web page you visit, through DNS rebinding, unless `REVEAL_ALLOWED_HOSTS` is set. Set it, for example `REVEAL_ALLOWED_HOSTS=localhost`, or configure authentication.

An entry without a port matches any port; an entry with a port must match it exactly. Browsers omit default ports from `Host`, so list `reveal.corp` rather than `reveal.corp:443`. Write IPv6 addresses in brackets (`[2001:db8::1]`).

- **Browser sign-in:** set `PERFSAGE_ADMIN_PASSWORD`. Sessions last 12 hours and end when the password changes. Password checks from one client address run one at a time; after 5 failures in a minute its delay doubles (up to 8 s), and more than 4 waiting attempts from it (32 overall) answer `429`. Other addresses are not delayed (IPv6 clients are grouped by /64). A distributed flood from many addresses can still fill the overall limit and make new sign-ins return `429` for everyone; existing sessions and API tokens are unaffected. Behind a reverse proxy every client has the proxy's address, so set `REVEAL_TRUSTED_PROXY=true` there, and only there: the proxy must append to `X-Forwarded-For`, and clients must not be able to reach Reveal directly.
- **Sessions are stateless.** "Sign out" removes the cookie from that browser but does **not** revoke a copy of it, which stays valid until its 12-hour expiry. To end every session at once, change the password, or rotate `PERFSAGE_SECRET`: stop the server, set a new random value (`openssl rand -hex 24`), start it again. Rotating the secret also makes saved AI provider keys unreadable, so enter them again under Settings.
- **API tokens** for CI and scripts, sent as `Authorization: Bearer <token>`:

  ```bash
  reveal token create --name ci --scope ingest   # prints rvl_<id>_<secret> once
  reveal token list
  reveal token revoke <id>
  ```

  | Scope | Allows |
  |-------|--------|
  | `read` | every `GET` |
  | `ingest` | upload, cancel an upload, `read` |
  | `write` | run metadata, SLO, rename, AI insights, `read` |
  | `admin` | everything, including delete, flush and settings |

  Run `token` commands with the same `DATABASE_URL` as the server (in Docker: `docker exec perfsage-reveal reveal token create …`). Creating the first token turns authentication on, even on `127.0.0.1`; with tokens alone the browser UI is closed, so set a password too.
- Only bearer tokens starting `rvl_` are read by Reveal; a proxy's own ID token in `Authorization` is ignored.
- **SSO proxy** (oauth2-proxy, Pomerium, Cloudflare Access): set `REVEAL_TRUSTED_USER_HEADER=X-Forwarded-User` (or the header your proxy sends). A request carrying it is signed in as admin, so the proxy **must** be the only way to reach Reveal and **must** strip any client-supplied copy of the header before setting its own. With the header configured, every request (whatever the bind address, tokens included) must be addressed to `localhost`, `127.0.0.1`, `[::1]` or a name in `REVEAL_ALLOWED_HOSTS`, else it gets `421`: this stops a DNS-rebinding page sending the header itself. Set `REVEAL_ALLOWED_HOSTS` to the public hostname and have the proxy forward the original `Host` (browser posts whose `Origin` does not match `Host` are refused). API clients that use an IP address need an allowed `Host` too; `GET`/`HEAD /healthz` is exempt, so Kubernetes `httpGet` probes and load-balancer checks work with any `Host`.

Use HTTPS (a reverse proxy) on anything but a trusted network; the session cookie is marked `Secure` when the first value of `X-Forwarded-Proto` is `https`. `GET`/`HEAD /healthz` needs no credentials and no particular `Host`; it returns only the status and version.

---

## Run metadata

Say which project, scenario, release and environment a run belongs to: on upload, on the report page ("Edit run details"), or through the API.

```bash
curl -H "Authorization: Bearer $REVEAL_TOKEN" \
     -F project=checkout -F scenario=peak -F release_version=1.4.3 -F environment=perf-lab \
     -F 'tags={"nightly":"yes"}' -F file=@results.jtl \
     http://localhost:8000/api/uploads/upload
```

Fields: `project`, `scenario`, `run_id` (unique; a repeat is `409`), `release_version`, `git_sha`, `environment`, `testbed_fingerprint`, `ci_provider`, `ci_build_url`, `branch`, `tags`, and `run_context` (a PerfSage Run Context JSON document, kept as sent). They work as form fields or query parameters on every upload endpoint.

Limits (beyond them the request is `422`, naming the field): `project`, `scenario`, `release_version`, `environment` 200 characters; `run_id`, `git_sha` 128; `ci_provider` 64; `branch` 255; `ci_build_url` 2048 and `http(s)` only; `testbed_fingerprint` must be `sha256:` plus 64 lower-case hex digits; up to 64 tags with keys of 64 and values of 256 characters; `run_context` 64 KiB. No control characters.

A `run_context` document needs `schema` (`perfsage.run-context/1.x`), `run_id` and `project`. `field_sources` in the metadata is keyed by Run Context path (`release.version`, `environment.name`, `ci.url`, …) with `probe`, `ci`, `signalpilot`, `manual`, `flag` or `derived`; a field with no known origin has no entry.

- `GET` / `PATCH /api/reports/{id}/metadata`: read or partially update (`null` clears).
- `GET /api/reports?project=…&scenario=…&environment=…`: filter the list.

### Baseline

The baseline of a run is the most recently uploaded earlier run (by upload time, `created_at`, not by when the test ran) of the same project, scenario and environment that passed: its CI gate when it was uploaded with one (`reveal analyze --upload` sends it), else the server's SLO check. The report page shows it with the p95, p99, error-rate and throughput deltas and a **Compare with baseline** link; a run without a project, or with no earlier passing run, says why.

- `GET /api/reports/{id}/baseline`: `{criteria, baseline, reason, comparison}` (the comparison has the baseline as A).
- Upload field `gate`: a JSON object with a boolean `passed` (and anything else you want to keep), shown under `gate` in `GET /api/reports/{id}`.

---

## Share a report

**Share** on a report page creates a read-only link for people without an account: it opens that one report, as the self-contained HTML export, and nothing else. Links expire after 1 hour to 90 days (7 days by default) and can be revoked at any time; the URL is shown once, only a hash of it is stored. Opening a link needs no sign-in, even when authentication is on; creating and revoking needs the `write` scope or the admin session.

- `POST /api/reports/{id}/shares` `{"expires_in_hours": 168}` → `201` with `url` (once), `expires_at`; `GET` lists, `DELETE /api/reports/{id}/shares/{share_id}` revokes.
- `GET /s/{token}`: the report; `410` once expired or revoked, `404` for an unknown link. Responses are `no-store`, `noindex` and cannot be framed.

---

## Architecture

```
Browser  (HTMX + ECharts, all vendored: works offline)
    │  HTTP / SSE
    ▼
reveal serve  (axum)  ── one process
    ├─ ingest   streaming parse → mergeable rollups  (all cores)
    ├─ engine   report.rvl bundle → analysis → chart payloads
    ├─ SQLite   report list, jobs, settings
    └─ LLM providers (OpenAI / Anthropic / Gemini), optional
```

Three crates: `reveal-engine` (parsers, rollups, analysis, charts), `reveal-app` (server and UI) and `reveal-cli` (the `reveal` binary).

---

## Use it as a CI gate

```bash
reveal analyze results.jtl --p90-ms 800 --p99-ms 2500 --error-rate-pct 1 \
       --fail-on-breach --junit slo.xml
```

Exit status `2` means an objective was breached; `1` is an error (bad input, unreadable file). `--junit` writes one test case for the whole run and one per label, so CI shows which transactions failed. `--json` prints the full analysis on stdout, with the verdict under `gate`; `--markdown summary.md` writes a summary for job pages and pull-request comments.

### `perfsage.yaml`

Put the project, scenarios, environments and SLOs next to your test (the PerfSage project file, version 0.1; contract `perfsage.perfsage-yaml/0.1` in [perfsage/spec](https://github.com/perfsage/spec)). `reveal analyze` reads `./perfsage.yaml` when it exists (`--config FILE`, `--no-config`):

```yaml
version: 0.1
project: checkout
scenarios:
  - name: peak
    load_profile: {declared_model: open, target_rps: 400}
environments:
  - name: staging
    base_url: https://staging.example.com
    version_probe: {url: https://staging.example.com/version, json_path: $.build.version}
slos:
  - {name: checkout-p95, label: "POST /checkout", metric: p95, threshold: 800, comparison: lte, percentile_method: nearest-rank, window: steady-state}
  - {name: errors, label: "*", metric: error_rate_pct, threshold: 1, comparison: lte}
integrations:
  reveal: {url: https://reveal.example.com, token_env: REVEAL_TOKEN}
```

- **SLOs** become the gate and the JUnit test cases, one per SLO. `metric` is `p50`, `p90`, `p95`, `p99` (with `percentile_method` `nearest-rank`, `linear` or `ddsketch`), `error_rate_pct`, `throughput_rps` or `apdex`; `window` is `steady-state` (default, warm-up excluded) or `full`. `nearest-rank` is the smallest value with at least q·n values at or below it, `linear` interpolates between ranks. `ddsketch` is accepted but not approximated: Reveal evaluates it like `linear` on its own distribution, and the result says how it was computed (`exact (linear)`). Percentiles are exact unless the steady-state window cuts a bucket, which is said in the result (`sketch (≤0.5 % relative error)`).
- **Defaults:** `project`, and the scenario or environment when the file defines exactly one. A `--scenario` or `--env` the file does not define is an error.
- **Version probe:** before the run is recorded, Reveal asks the environment's `version_probe` for the release (10 s timeout, optional bearer token from `token_env`), recorded as `field_sources.release.version: probe`. A failing probe is a warning; `--release` skips it.
- **Secrets do not belong in the file**, which is committed: keys such as `token`, `password` or `secret` anywhere (extensions included), and credentials in URLs, are warned about; name an environment variable instead (`token_env`, `url_env`). Unknown keys are warned about too. `token_env` must not name a CI system's own credential (`GITHUB_TOKEN`, `GH_TOKEN`, `ACTIONS_*`, `CI_JOB_TOKEN`, `CI_JOB_JWT*`): anyone who can change the file could send it to a URL of their choice.

Precedence, lowest first: `perfsage.ingest/0` header, CI variables, `perfsage.yaml`, version probe, `--run-context` file, flags.

### Upload to a Reveal server

```bash
REVEAL_TOKEN=rvl_… reveal analyze results.jtl --reveal-url https://reveal.example.com --markdown summary.md
```

`--reveal-url` (or `--upload` with `integrations.reveal.url`) sends the file with a PerfSage Run Context document (run id, project, scenario, release, environment, CI, the system under test and load profile from `perfsage.yaml`, the run window) and the gate, waits for the server, and prints the report URL and the server's baseline (a server without baselines, such as 2.0, or a failed lookup is a warning; the gate still decides). The token, with the `ingest` scope, comes from `REVEAL_TOKEN` or the variable `token_env` names. `--baseline earlier.rvl` compares with a local bundle instead; `--fail-on-regression` exits `3` when an overall metric regressed (a breach, `2`, wins); without `--baseline` or an upload it is a usage error.

### GitHub Actions

```yaml
permissions:
  pull-requests: write   # for the comment
steps:
  - uses: perfsage/reveal@v2.1.0
    with:
      results: results/run.jtl
      reveal-url: https://reveal.example.com      # optional
      reveal-token: ${{ secrets.REVEAL_TOKEN }}   # optional
```

The action downloads the release binary for the runner (Linux, macOS, Windows), checks its sha256, runs `reveal analyze` with `./perfsage.yaml`, writes the job summary, keeps one pull-request comment up to date with the verdict and the delta against the baseline, and fails on a breach. Inputs: `config`, `baseline`, `upload`, `fail-on-breach` (default `true`), `fail-on-regression`, `comment`, `args`, `version`, `download-url`. Outputs: `verdict` (`passed`, `breached`, `regressed`), `exit-code`, `report-url`, and the paths of `summary`, `json`, `junit` and `bundle`. See [`action.yml`](action.yml).

The sha256 file comes from the same release (or `download-url`) as the archive, so the check proves the download is complete and unaltered on the way, not who built it: someone who can replace the release assets can replace both. Pin the action to a full commit SHA to be sure its scripts are the ones you reviewed. `reveal` runs without the GitHub token; only `gh` gets it, for the comment, and only a comment written by the same identity (`github-actions[bot]` for the job token) is updated.

### GitLab CI

```yaml
include:
  - remote: https://raw.githubusercontent.com/perfsage/reveal/v2.1.0/integrations/gitlab/reveal.gitlab-ci.yml

performance:
  extends: .perfsage-reveal
  variables:
    REVEAL_RESULTS: results/run.jtl
```

Same steps, with a merge-request note (set `REVEAL_GITLAB_TOKEN`, a project access token with the `api` scope), JUnit and a dotenv report (`REVEAL_VERDICT`, `REVEAL_EXIT_CODE`, `REVEAL_REPORT_URL`). Variables are listed in [the template](integrations/gitlab/reveal.gitlab-ci.yml). Only the token's own note is updated, on a merge request of this project (not a fork's branch with the same name); `reveal` runs without the GitLab token and `CI_JOB_TOKEN`.

### Run metadata from the command line

Record what was tested; `--json` returns it under `run`:

```bash
reveal analyze results.jtl --project checkout --scenario peak --release 1.4.3 \
       --env perf-lab --tag nightly=yes --run-context run-context.json --json
```

Commit, branch and build URL are picked up from GitHub Actions, GitLab CI and Jenkins (`BRANCH_NAME`, else `GIT_BRANCH`). An unusable CI value is skipped with a warning; a bad flag or file is an error.

Other commands: `reveal token` (API tokens), `reveal gen` (synthetic data in every format), `reveal chart` (chart payloads as JSON), `reveal migrate`.

---

## Supported formats

| Tool | Input |
|------|-------|
| **JMeter** | CSV and XML JTL, 2.x to 5.6, any column order |
| **k6** | `--out json` and `--out csv` |
| **Locust** | per-request log ([`integrations/locust/reveal_locust.py`](integrations/locust/reveal_locust.py)) or `--csv` stats history |
| **Gatling** | `simulation.log` |
| **PerfSage ingest** | `perfsage.ingest/0` NDJSON records, optionally with a Run Context header ([docs/FORMATS.md](docs/FORMATS.md)) |
| **Anything else** | any CSV, with a column mapping in the upload form |

`.gz` and `.zst` files are decoded while streaming. Charts that a source cannot support (for example per-request scatter for aggregated Locust data) are listed as unavailable with the reason. Details: [docs/FORMATS.md](docs/FORMATS.md).

*Apache JMeter is a trademark of the Apache Software Foundation.*

---

## Field Notes & related tools

| Resource | Why open it |
|----------|-------------|
| [Reveal product page](https://perfsage.com/reveal/) | Positioning, FAQ, quick start |
| [Launch story](https://perfsage.com/blog/introducing-perfsage-reveal-jmeter-analysis/) | Why Reveal exists |
| [The Reveal Playbook](https://perfsage.com/blog/perfsage-reveal-analysis-playbook-which-chart-when/) | Which chart when |
| [The P99 Trap](https://perfsage.com/blog/the-p99-trap-why-your-load-test-passed-production-failed/) | Why averages lie |
| [SLO Reporter](https://github.com/perfsage/perfsage-slo-reporter) | CI gate inside JMeter |
| [SignalPilot](https://perfsage.com/signalpilot/) | Post-deploy K8s RCA (companion) |

---

## Versioning & releases

| File | Purpose |
|------|---------|
| [`VERSION`](VERSION) | Current semver, used for Docker tags |
| [`CHANGELOG.md`](CHANGELOG.md) | Release notes |
| Git tags | `v2.1.0`, … → GitHub release binaries and Hub tags |

```bash
# Bump VERSION, workspace version in Cargo.toml and CHANGELOG, commit, tag
git tag v2.1.0 && git push origin main --tags
# Actions publish release binaries and aashu3201/reveal:2.1.0 + :latest
```

---

## Tests

```bash
cargo test --workspace            # unit, parser, engine, API and CLI tests
cargo clippy --workspace --all-targets -- -D warnings
scripts/smoke.sh                  # end-to-end against target/release/reveal
scripts/test-integrations.sh      # the GitHub and GitLab scripts against a fake gh and GitLab API
scripts/bench.sh 2GB              # ingest and chart-build timings
```

---

## CI / CD

| Workflow | Trigger | Action |
|----------|---------|--------|
| **rust** | Push & PR | fmt, clippy, tests (Linux, macOS, Windows), end-to-end smoke test, the CI scripts against a fake `gh` and GitLab API |
| **action** | Push & PR | The GitHub Action against a local build: pass, breach, tampered checksum, upload with baseline (Linux, macOS, Windows) |
| **Release** | Tag `v*`; PR (dry run) | Binaries for Linux and macOS (x86_64, arm64) and Windows (x86_64), checked, packaged with sha256 files and installed the way the action does; attached to a GitHub release on tags only |
| **Docker Publish** | `main` or tag `v*` | Multi-arch image → Docker Hub + README sync |

Secrets: `DOCKERHUB_USERNAME`, `DOCKERHUB_TOKEN`; see [`docs/GITHUB_SECRETS.md`](docs/GITHUB_SECRETS.md).

---

## License

MIT — see [LICENSE](LICENSE).

---

<div align="center">

**Stop staring at green averages. Start deciding.**

```bash
docker pull aashu3201/reveal:latest
```

<br />

Built by [**PerfSage**](https://perfsage.com) — *Make Systems Blazing Fast*

[Website](https://perfsage.com/reveal/) ·
[Docker Hub](https://hub.docker.com/r/aashu3201/reveal) ·
[Issues](https://github.com/perfsage/reveal/issues) ·
[hello@perfsage.com](mailto:hello@perfsage.com)

<sub>JMeter is a trademark of the Apache Software Foundation.</sub>

</div>
