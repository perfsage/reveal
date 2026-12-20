# Supported inputs

Reveal detects the format from the first 64 KiB. Upload `.gz` or `.zst` files as they are; they are decoded while streaming. If detection fails, choose the format in the upload form, or map the columns of any CSV.

| Source | File | Notes |
| --- | --- | --- |
| JMeter | CSV JTL (2.x to 5.6, any column order, `,` `;` or tab, with or without header), XML JTL | Full detail: every chart is available when the columns exist. |
| k6 | `--out json=run.json`, `--out csv=run.csv` | `http_req_duration` points are joined to `http_reqs` by timestamp and tags; `http_req_failed` or `expected_response=false` marks a failure. |
| Locust | Per-request log written by [`integrations/locust/reveal_locust.py`](../integrations/locust/reveal_locust.py) | Full detail, including scatter and outlier charts. |
| Locust | `--csv=prefix` → `prefix_stats_history.csv` | Pre-aggregated. Each interval row is expanded into weighted samples, so percentiles and throughput are available, but charts that need individual requests are listed as unavailable. |
| Gatling | `simulation.log` (3.x record layouts) | `OK` and `KO` map to success and failure. |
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
