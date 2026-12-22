# Supported inputs

Reveal detects the format from the first 64 KiB. Upload `.gz` or `.zst` files as they are; they are decoded while streaming. If detection fails, choose the format in the upload form, or map the columns of any CSV.

| Source | File | Notes |
| --- | --- | --- |
| JMeter | CSV JTL (2.x to 5.6, any column order, `,` `;` or tab, with or without header), XML JTL | Full detail: every chart is available when the columns exist. |
| k6 | `--out json=run.json`, `--out csv=run.csv` | `http_req_duration` points are joined to `http_reqs` by timestamp and tags; `http_req_failed` or `expected_response=false` marks a failure. |
| Locust | Per-request log written by [`integrations/locust/reveal_locust.py`](../integrations/locust/reveal_locust.py) | Full detail, including scatter and outlier charts. |
| Locust | `--csv=prefix` → `prefix_stats_history.csv` | Pre-aggregated. Each interval row is expanded into weighted samples, so percentiles and throughput are available, but charts that need individual requests are listed as unavailable. |
| Gatling | `simulation.log` (3.x record layouts) | `OK` and `KO` map to success and failure. |
| PerfSage ingest | `perfsage.ingest/0` NDJSON: `.ndjson`, `.ndjson.gz`, `.ndjson.zst` | One request per line (`t` start in epoch ms, `e` elapsed ms, `l` label, `s` success; optional `c`, `b`, `sb`, `u`, `lat`, `con`). Lines with a `schema` key are headers. `reveal analyze` applies the Run Context of a header's `run` object. Written by the Reveal Listener for JMeter, `reveal-locust` and custom exporters. |
| Any CSV | Column mapping in the upload form | Only timestamp, elapsed and label are required. With no success column, a numeric HTTP status below 400 counts as success. |

## Locust per-request log

```python
# locustfile.py
from locust import events
from reveal_locust import install

install(events, "requests.csv")
```

Or run `REVEAL_LOCUST_LOG=requests.csv locust -f locustfile.py,reveal_locust.py` to leave the locustfile untouched.

## Charts and missing data

Each chart declares what it needs from the source. When the data is missing, the report page lists the chart under "Not available for this source" with the reason, rather than drawing an empty plot:

| Needs | Charts | Missing when |
| --- | --- | --- |
| Individual requests | RT scatter, outlier scatter, RT by status | The source is pre-aggregated (Locust stats history). |
| Byte counts | Bytes over time | No bytes or sent-bytes column. |
| Thread / user counts | Threads, RT vs concurrency, threads-error heatmap | No thread or user count column. |
| Timing breakdown | Connect breakdown, latency components | No connect, latency or idle columns. |

## PerfSage ingest records

The contract is section 1 of the [PerfSage wire protocols](https://github.com/perfsage/spec/blob/main/docs/protocols.md) in [perfsage/spec](https://github.com/perfsage/spec), which also holds the JSON Schema, fixtures and a conformance checker. A minimal file:

```json
{"schema": "perfsage.ingest/0", "run": {"schema": "perfsage.run-context/1.0", "run_id": "01JH…", "project": "checkout"}}
{"t": 1772359200100, "e": 120, "l": "GET /products", "s": true, "c": "200", "b": 5120, "u": 50}
{"t": 1772359200500, "e": 843, "l": "POST /cart", "s": false, "c": "500", "m": "Internal Server Error"}
```

`u` (active users on that generator) feeds the concurrency charts, `lat` and `con` the timing breakdown. `m`, `tid` and `g` are accepted and not yet used. Unknown fields are ignored. A line with a `schema` key is a header, whatever its value. A header naming another version (`perfsage.ingest/1`) is refused. `reveal gen --format perfsage-ingest` writes a sample.

Reveal reads a little more than a strict validator accepts: integers may be written as integral floats (`120.0`), and a UTF-8 byte-order mark is skipped. Rejected and listed with the reason: a record missing `t`, `e`, `l` or `s`; a negative or fractional `t` or `e`; a `t` before 2000-01-01 or more than a year ahead of the clock; a `t + e` that overflows. A negative `b`, `sb`, `u`, `lat` or `con` is dropped from its record (counted and reported with an example) and the record kept. The same start-time range applies to every format.
