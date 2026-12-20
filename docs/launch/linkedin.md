# Reveal 2.0 — LinkedIn copy

Publish **after** the `v2.0.0` tag, the Docker image and the blog post are live (see [README.md](README.md)).
Every number below is measured and reproducible with `scripts/bench.sh 20GB`; the benchmark file is synthetic (`reveal gen`) on an Apple M1. Keep that caveat in the post.

Attach: `docs/assets/readme/p99-zoom.png` (or `verdict.png`) as a single image. Put links in the **first comment**, not the body.

---

## Company page — recommended

```
A 20 GB load-test file. 153 million samples. 22 seconds to a verdict.

PerfSage Reveal 2.0 is out: a ground-up Rust rewrite of our open-source load-test analyser.

What changed
→ 20 GB+ files are streamed, never loaded into memory (867 MB peak in our benchmark)
→ All 29 charts build in under 100 ms
→ JMeter, k6, Locust and Gatling in one report
→ --fail-on-breach gates CI on p99 and error rate, not averages
→ Compare two runs, and zoom to the bad minute with a time brush

Same promise as 1.x: your load tool reports data, Reveal explains what to do next.

In the screenshot the median is 200 ms and p99 is 3.8 s, a 19x tail. An average-only gate ships that release.

The benchmark file is synthetic and the numbers are from an M1 laptop, so the repo includes the script to run it on your own hardware.

One Docker command, MIT licensed. Links in the first comment.

Field Notes #10 on perfsage.com/blog

#PerformanceEngineering #LoadTesting #JMeter #k6 #SRE #DevOps #OpenSource #PerfSage

Apache JMeter is a trademark of the Apache Software Foundation.
```

**First comment**

```
Blog (what changed, how it's fast, upgrade notes): https://perfsage.com/blog/introducing-perfsage-reveal-2-rust-20gb/
Repo: https://github.com/perfsage/reveal
Run it: docker run -d -p 8000:8000 -e PERFSAGE_SECRET="$(openssl rand -hex 24)" aashu3201/reveal:latest
```

## Company page — A/B variant (shorter, bolder)

```
Your load test passed. p99 was 19x the median.

Averages hide the users who had the worst minute of their week.

Reveal 2.0 leads with the tail: verdict first, p99 and error rate gated in CI, 29 charts, and now JMeter, k6, Locust and Gatling in one report.

It also streams 20 GB files. 153M samples in 22 s on a laptop.

Open source. Link in the comments.

#PerformanceEngineering #SRE #LoadTesting #PerfSage
```

---

## Personal (Aashish) — recommended

```
I rewrote Reveal in Rust.

Reveal 1.x choked on anything bigger than ~2 GB. Real soak tests don't care about that limit, and half the teams I talk to run JMeter and k6 and Locust side by side.

So 2.0 does two things:
1. No size ceiling. A synthetic 20 GB JMeter file (153M samples) is analysed in 22 s at 867 MB peak memory on my M1. Charts then build in under 100 ms, because they come from a summary, not the raw rows.
2. No tool ceiling. JMeter, k6, Locust and Gatling go through the same code, the same percentiles and the same SLO verdict.

The part I care about most is still the boring one: the report leads with p99 and error rate, and `--fail-on-breach` makes your pipeline do the same.

Honest caveats: the benchmark file is synthetic, so run scripts/bench.sh on your hardware before you believe me. And three numbers are computed differently from 1.x (Apdex uses your T, the headline error rate is the true overall rate, the bytes chart is per second). The changelog explains each.

What format should I support next?

Links in the first comment.

#PerformanceEngineering #LoadTesting #JMeter #SRE #OpenSource
```

## Personal — A/B variant

```
Hot take: if your load-test gate only checks average latency, it is a vibe check.

Reveal 2.0 shipped today. It leads with p99, fails CI on it (--fail-on-breach), and reads JMeter, k6, Locust and Gatling results.

Oh, and it eats 20 GB files in 22 seconds. Rust.

What's the worst "the average looked fine" incident you've had?
```

---

## Week-1 follow-ups

| Day | Post | Hook |
|-----|------|------|
| D+2 | Single screenshot, `p99-zoom.png` | "This is what 19x looks like." Walk through symptom → chart → KPI. |
| D+4 | Poll | "Which tool's results do you analyse most?" JMeter / k6 / Locust / Gatling. Feeds the next format priority. |
| D+7 | Short how-to | `reveal analyze ... --fail-on-breach --junit slo.xml` in a GitHub Actions step. Save-worthy. |
