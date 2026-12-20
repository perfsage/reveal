# PerfSage Reveal

**Turn raw load-test results into actionable performance intelligence, from files of 20 GB and more, in one container.**

[![GitHub](https://img.shields.io/badge/GitHub-perfsage%2Freveal-0B1F3A?style=flat&logo=github)](https://github.com/perfsage/reveal)

---

## 🎯 What it does

**PerfSage Reveal** ingests JMeter, k6, Locust and Gatling output (or any CSV) and delivers:

- **29 interactive charts** — latency scatter, percentile bands, throughput, heatmaps, CDF, APDEX, SLO gauges
- **Expert recommendations** — tail-latency ratio, saturation knee, error spikes, SLO violations
- **AI narrative** — optional GPT / Claude / Gemini insights on any report
- **Export** — self-contained HTML or print-quality PDF with vector charts
- **Compare** two runs and gate CI with `reveal analyze --fail-on-breach --junit`

> **Mission:** Generate real value in performance analysis — faster triage, clearer stories, shareable reports.

---

## ⚡ Quick start

```bash
docker run -d \
  --name perfsage-reveal \
  -p 8000:8000 \
  -v perfsage-reveal-data:/app/data \
  -e PERFSAGE_SECRET="your-32-char-random-secret-here" \
  aashu3201/reveal:latest
```

Open **http://localhost:8000** → upload a results file → explore charts → export HTML or PDF.

---

## 🐳 Tags

| Tag | Description |
|-----|-------------|
| `latest` | Latest build from `main` |
| `2.0.0` | Semver release (see [CHANGELOG](https://github.com/perfsage/reveal/blob/main/CHANGELOG.md)) |
| `sha-<commit>` | Immutable build for a specific commit |

---

## 🔧 Configuration

| Variable | Default | Required |
|----------|---------|----------|
| `PERFSAGE_SECRET` | — | **Yes** — encrypts AI API keys (32+ chars) |
| `DATABASE_URL` | `sqlite:///./data/perfsage.db` | No |
| `DATA_DIR` | `data` | No — mount a volume here |
| `MAX_UPLOAD_BYTES` | `68719476736` (64 GiB) | No |
| `CHROME_BIN` | `/usr/bin/chromium` | No: used for PDF export |
| `DEBUG` | `false` | No |

---

## 📦 What's inside

One process (`reveal serve`) in a slim Debian image with Chromium for PDF export:

```
Browser (HTMX + ECharts)
    ↔ axum server
    → streaming ingest (all cores) → report.rvl bundle
    → SQLite (report list, jobs, settings)
    → LLM providers (optional AI insights)
```

**Supported inputs:** JMeter (CSV and XML, 2.x to 5.6), k6 (JSON and CSV), Locust (per-request log and stats history), Gatling `simulation.log`, and any CSV via column mapping. `.gz` and `.zst` are fine.

**Upgrading from 1.x:** `docker run --rm -v perfsage-reveal-data:/app/data aashu3201/reveal:2.0.0 migrate --data-dir /app/data`

---

## 📚 Documentation

- **Full README:** [github.com/perfsage/reveal](https://github.com/perfsage/reveal)
- **Issues & releases:** [GitHub Releases](https://github.com/perfsage/reveal/releases)
- **License:** MIT

---

## 🛠 Docker Compose (recommended)

```bash
git clone https://github.com/perfsage/reveal.git
cd reveal
cp .env.example .env   # set PERFSAGE_SECRET
docker compose up -d
```

---

Built with ❤️ by [PerfSage](https://github.com/perfsage) — *generating value in performance analysis.*
