## PerfSage Reveal 2.0: a Rust rewrite for big files and every load tool

Your load tool reports data. Reveal explains what to do next, now for files of 20 GB and more, and for JMeter, k6, Locust and Gatling.

### Highlights

- **20 GB and beyond.** Files are streamed once, in parallel. A synthetic 20 GB JMeter file with 153,204,109 samples takes 22.5 s at 867 MB peak memory (Apple M1, 8 cores). Reproduce with `scripts/bench.sh 20GB`.
- **Charts in milliseconds.** All 29 charts are built from the in-memory summary in 94.5 ms for that same file, each under 400 KB in the browser.
- **JMeter, k6, Locust, Gatling** and any CSV (column mapping in the upload form). `.gz` and `.zst` are decoded while streaming.
- **CI gate.** `reveal analyze results.jtl --p99-ms 2500 --error-rate-pct 1 --fail-on-breach --junit slo.xml` exits 2 on a breach and writes one JUnit case per label.
- **Compare runs**, a **global time brush and label filter** synced to the URL, light and dark themes, resumable chunked uploads, self-contained HTML and PDF export.
- **One process.** A single binary (Linux and macOS, x86_64 and arm64) or one multi-arch Docker image. No Redis, no worker.

### Upgrading from 1.x

```bash
reveal migrate --data-dir ./data
```

Three numbers are computed differently on purpose:

| Number | 1.x | 2.0 |
|--------|-----|-----|
| Apdex | fixed T = 0.5 s | the configured T |
| Headline error rate | mean of per-label rates | true overall rate (the old figure is `error_rate_label_mean_pct` in the JSON) |
| Bytes chart | bytes | bytes per second |

Docker: `REDIS_URL`, `BROWSER_PATH` and `CHROME_PATH` are gone; PDF export uses `CHROME_BIN`.

Full details in the [CHANGELOG](https://github.com/perfsage/reveal/blob/main/CHANGELOG.md). Blog: [Reveal 2.0 on perfsage.com](https://perfsage.com/blog/introducing-perfsage-reveal-2-rust-20gb/).

*Apache JMeter is a trademark of the Apache Software Foundation.*
