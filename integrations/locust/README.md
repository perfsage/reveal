# reveal-locust

Send [Locust](https://locust.io) results to [PerfSage Reveal](https://github.com/perfsage/reveal): one record per request, with a Run Context that says what was tested, how and by which pipeline.

Locust is its own project, maintained by the Locust team. This package is a plugin built on Locust's public event hooks. It is not part of Locust and is not endorsed by its maintainers.

## What you get

- **Run Context** for every test (`perfsage.run-context/1.0`): users, spawn rate, run time, the `LoadTestShape` class if there is one, the user classes, target host, a SHA-256 of the locustfiles, the generator hosts and CI variables (GitHub Actions, GitLab, Jenkins, Azure Pipelines, CircleCI, Buildkite).
- **A results file** (`--reveal-ingest-out`): every request as `perfsage.ingest/0` NDJSON, optionally gzip or zstd compressed.
- **Live frames** (`--reveal-url`): each second's requests posted to Reveal's live API while the test runs. Throttling (429 with `Retry-After`) is honoured, retries back off, and frames that cannot be delivered are written to disk and sent when Reveal is back. If Reveal answers a frame with `abort`, Locust stops and logs the reason.
- **Distributed runs**: the master and each worker play their part; see [Distributed runs](#distributed-runs).
- **SignalPilot** (`--signalpilot-url`): optionally tells SignalPilot's load-test mode when the test starts and ends, so it analyses the Kubernetes side of exactly that window.
- **An end-of-run table** in the Locust log with mean, p50, p95, p99 and max per label, failures by reason and the slowest requests.

### Which Reveal version

| Output | Reveal |
|---|---|
| Per-request CSV (`install()`, see [CSV log](#csv-log-from-the-single-file)) | 2.0 and later |
| `--reveal-ingest-out` NDJSON | written to the `perfsage.ingest/0` contract; Reveal has not scheduled a release that reads it |
| `--reveal-url` live frames | Reveal 2.4 (planned); earlier servers answer 404 |

The live API and the NDJSON format are version 0 contracts of the PerfSage spec (0.1.0). This package was tested against a test server that validates every request and response with the spec's JSON Schemas, not against a released Reveal server.

## Install

```bash
pip install reveal-locust            # Python 3.10+, Locust 2.20+
pip install "reveal-locust[zstd]"    # to write .ndjson.zst files
```

## Use

Import the package in your locustfile. Nothing else changes:

```python
import reveal_locust  # noqa: F401  registers the --reveal-* and --signalpilot-* options
from locust import HttpUser, task


class Shopper(HttpUser):
    @task
    def home(self) -> None:
        self.client.get("/")
```

Write a results file:

```bash
locust -f locustfile.py --headless -u 50 -r 10 -t 10m -H https://shop.example \
  --reveal-ingest-out results.ndjson.gz --reveal-scenario checkout --reveal-release 4.12.0
```

Stream to Reveal while the test runs:

```bash
export REVEAL_TOKEN=...   # a token with the ingest scope
locust -f locustfile.py --headless -u 50 -r 10 -t 10m -H https://shop.example \
  --reveal-url http://reveal.internal:8080 --reveal-environment staging
```

Without `--reveal-url`, `--reveal-ingest-out` or `--signalpilot-url` the plugin records nothing. (A distributed master without them only tells its workers that there is no run.)

If you kept the old single-file `reveal_locust.py` next to your locustfile, delete it: Python imports it instead of the package, and Locust then rejects the `--reveal-*` options as unrecognized.

### Options

Every option can also be set with the environment variable next to it, or in a Locust config file. The options are not shown in Locust's web UI.

| Option | Environment | Meaning |
|---|---|---|
| `--reveal-url` | `REVEAL_URL` | Reveal base URL; enables live frames |
| `--reveal-token` | `REVEAL_TOKEN` | Bearer token with the ingest scope. Prefer the environment variable so the token stays out of shell history |
| `--reveal-ingest-out` | `REVEAL_INGEST_OUT` | Results file ending in `.ndjson`, `.ndjson.gz` or `.ndjson.zst`. `{run_id}` and `{producer}` (`0` for a local run, the worker id on workers) are replaced. Later tests of the same Locust process (web UI) without `{run_id}` get `.<run_id>` before the suffix instead of overwriting the first file |
| `--reveal-project` | `REVEAL_PROJECT` | Run Context `project` (default: name of the current directory) |
| `--reveal-scenario` | `REVEAL_SCENARIO` | Run Context `scenario` |
| `--reveal-environment` | `REVEAL_ENVIRONMENT` | Run Context `environment.name` |
| `--reveal-release` | `REVEAL_RELEASE` | Version of the system under test (`release.version`) |
| `--reveal-run-id` | `REVEAL_RUN_ID` | `run_id` of the first test in this Locust process (default: a new ULID). Later tests started from the web UI get new ids. Reveal must not know the id yet: a reused id is refused, because Reveal would ignore the new frames as repeats |
| `--reveal-tags` | `REVEAL_TAGS` | `key=value,key=value` |
| `--reveal-spool-dir` | `REVEAL_SPOOL_DIR` | Where undelivered frames are kept (default: `$XDG_CACHE_HOME/reveal-locust/spool`, else `~/.cache/reveal-locust/spool`) |
| `--reveal-drain-timeout` | `REVEAL_DRAIN_TIMEOUT` | Seconds to wait at the end of the test for Reveal to acknowledge every frame (default 30) |
| `--reveal-ignore-abort` | `REVEAL_IGNORE_ABORT` | Keep running when Reveal asks to abort |
| `--signalpilot-url` | `SIGNALPILOT_URL` | `signalpilot ui` base URL; enables start and end notifications |
| `--signalpilot-token` | `SIGNALPILOT_TOKEN` | SignalPilot token |
| `--signalpilot-namespace` | `SIGNALPILOT_NAMESPACE` | Kubernetes namespace under test; required with `--signalpilot-url` |
| `--signalpilot-context` | `SIGNALPILOT_CONTEXT` | Kubernetes context |
| `--signalpilot-workloads` | `SIGNALPILOT_WORKLOADS` | Workloads under test, comma-separated |

Invalid options stop Locust before the test starts, with the option and the value in the message.

### Exit codes

| Code | When |
|---|---|
| 1 | Reveal aborted the test (unless `--reveal-ignore-abort`). The reason is logged |
| 2 | Live frames were not all delivered, Reveal already had the `run_id`, a worker left or did not report back, records were dropped, or SignalPilot could not be notified. The log says which, and where undelivered frames are kept |

Otherwise Locust's own exit codes apply. Code 2 replaces Locust's `--exit-code-on-error` result, but an exit code that was already set (for example 1 after an abort) is kept. Stopping Locust with Ctrl-C or SIGTERM drains the live frames first (up to `--reveal-drain-timeout`), so these exit codes hold there too.

## What is recorded

One `perfsage.ingest/0` record per Locust `request` event:

| Field | From Locust |
|---|---|
| `t` | request start, epoch milliseconds (`start_time`; for events without it, the end time minus the response time) |
| `e` | `response_time`, rounded to whole milliseconds |
| `l` | the request `name` (an empty name is written as `(empty label)`) |
| `s` | `true` when the event has no exception |
| `c` | HTTP status code, when there is one |
| `m` | `ExceptionType: message`, for failures |
| `b` | `response_length` |
| `u` | running users of this process (of this worker, in a distributed run) |
| `g` | the worker id, in a distributed run |

Things to know:

- The label is Locust's `name`, the same one in Locust's statistics. A `GET /cart` and a `POST /cart` with the same name end up in one label; give them different names if you want them apart.
- `sb` (bytes sent), `tid`, `lat` (time to first byte) and `con` (connect time) are not written: Locust's request event does not carry them.
- An NDJSON file starts with a header line `{"schema": "perfsage.ingest/0", "run": <Run Context>}`. The live API receives the Run Context when the run is created, and frames contain records only.
- `release.git_sha`, `release.build` and the `ci` block come from the CI variables of the pipeline that runs Locust. When the locustfile lives in another repository than the system under test, that SHA is the test repository's; set `--reveal-release` to name the version under test.
- Run Context `load_profile.declared_model` is `closed`: Locust users wait for each response before sending the next request. `executor` is `locust`, or `locust:LoadTestShape` when a shape class drives the test. `generator.plan_hash` covers the locustfiles Locust loaded, so two runs with the same hash ran the same code. Locust reports the files it loaded from version 2.31; with older versions the hash is left out and the log says so.

## Live frames

When the test starts, the plugin creates the live run (`POST /api/live/runs` with the Run Context). Every second it posts the past second's records as one gzip NDJSON frame (`POST /api/live/runs/{id}/frames?seq=N&producer=P`), up to 5,000 records per frame. When the test stops, it waits up to `--reveal-drain-timeout` for the remaining frames, then finishes the run (`POST /api/live/runs/{id}/finish`) and logs the report id.

Each frame is written to the spool directory (and synced to disk) before it is sent, and deleted once Reveal acknowledges it. Frames keep their sequence number, so a frame that is sent twice is counted once. When Reveal is unreachable or answers 408, 425, 429, 500, 502, 503 or 504, sending pauses with exponential backoff (0.25 s to 30 s; a `Retry-After` header is honoured up to 60 s) and resumes in order. The start of an outage is logged once, with a reminder every minute. Other errors, such as 401 for a wrong token, stop live delivery and are logged at once with the status and Reveal's message. The NDJSON file and the end-of-run table are unaffected.

If Reveal loses the live run (404) before it has acknowledged any frame, the run is created again. After that, the acknowledged frames cannot be resent, so live delivery stops with an error.

If frames are still undelivered when the drain timeout expires, Locust exits with code 2 and logs the spool directory. Send them later with:

```bash
reveal-locust replay                     # every spool under the default directory
reveal-locust replay /path/to/spool --reveal-url http://reveal.internal:8080
```

`replay` uses the URL recorded in the spool unless you pass `--reveal-url` (or set `REVEAL_URL`), and `REVEAL_TOKEN` for the token. It creates the live run if it was never created and sends each producer's frames in order. When the run's owner spool (the local runner's or the master's) is among the replayed spools, it then finishes the run, after every other producer's frames, and deletes the spools. It exits with 1 and keeps what is left if anything fails, and skips spools that a running Locust process is still using (they are locked; Windows has no such lock).

Workers' spools are on the worker hosts. Replaying them alone delivers their frames but leaves the run open. Replay the master's spool afterwards to finish it, or pass `--finish` if the master's spool is gone.

The spool holds at most 1 GiB per process and the in-memory buffer at most 64 MiB. Records beyond that are dropped and counted, and Locust exits with code 2.

### Abort

Reveal can answer a frame with `"abort": true` and a reason (for example, an SLO guard tripped). Locust then stops the test: in headless mode it quits, in the web UI it stops the users. The reason is logged, and the remaining frames and the finish are still sent. `--reveal-ignore-abort` logs the request and keeps going.

## Distributed runs

Run the same locustfile with `import reveal_locust` on the master and every worker. Pass the `--reveal-*` and `--signalpilot-*` options to the master only:

```bash
locust -f locustfile.py --master --headless --expect-workers 4 -u 200 -r 20 -t 15m \
  --reveal-url http://reveal.internal:8080 --reveal-ingest-out results.ndjson.gz
locust -f locustfile.py --worker --master-host 10.0.0.5     # on each worker
```

- The master builds the Run Context when the test starts, creates the live run and finishes it. Workers never create or finish runs.
- The master sends the Run Context and its Reveal settings to each worker over Locust's own master/worker connection, the way Locust distributes its own options. That includes the Reveal token, so protect that connection as you would for Locust itself.
- Each worker posts its own frames as a separate producer (`producer` is the Locust worker id) and writes `g` (worker id) and `u` (that worker's users) in every record. Frames do not go through the master.
- When the test stops, the master asks each worker to deliver its remaining frames and waits for every connected worker to report back (up to the drain timeout plus 15 s). It finishes the run only when every worker delivered everything. Otherwise it keeps its own spool, exits with code 2, and the log says how to finish the run with `reveal-locust replay`. A worker that leaves during the test counts as not delivered. The end-of-run table on the master merges the workers' latency sketches.
- Spool directories and NDJSON files are on the worker hosts. Without `{producer}` in `--reveal-ingest-out`, each worker inserts its id before the suffix: `results.ndjson.gz` becomes `results.<worker id>.ndjson.gz`.
- If Reveal aborts the test on any worker, the master stops the whole test.
- A worker that joins after the test started asks the master for the Run Context and then sends its records.

## SignalPilot

With `--signalpilot-url` and `--signalpilot-namespace`, the plugin calls SignalPilot's load-test mode (`signalpilot ui`) at test start (`POST /api/loadtest/runs` with the Run Context) and at test end (`POST /api/loadtest/runs/{run_id}/end`). SignalPilot then analyses the cluster for that window and logs an analysis id. Only the local runner or the master calls SignalPilot. If a call fails, the test continues, the error is logged and Locust exits with code 2.

## CSV log from the single file

Before this package, `reveal_locust.py` was a single file that wrote a per-request CSV, which Reveal 2.0 reads. The package keeps that API, and the single file still works on its own:

```python
from locust import events
from reveal_locust import install

install(events, "requests.csv")
```

or `REVEAL_LOCUST_LOG=requests.csv locust -f locustfile.py` with `import reveal_locust` in the locustfile.

## End-of-run table

The table uses the same sketch and percentile interpolation as Reveal, so its percentiles are within 0.5 % of the exact values, like Reveal's. Locust's own percentile table rounds to coarser buckets, so expect small differences from Locust's numbers.

## Development

```bash
cd integrations/locust
uv venv && uv pip install -e ".[test,zstd]"
.venv/bin/pytest            # unit tests and end-to-end tests with real headless Locust runs
.venv/bin/mypy              # strict
.venv/bin/ruff check src tests && .venv/bin/ruff format --check src tests
```

`tests/fixtures/spec/` holds copies of the PerfSage spec JSON Schemas; the commit they come from is in its README.

## License

MIT. See [LICENSE](LICENSE).
