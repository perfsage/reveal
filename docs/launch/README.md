# Reveal 2.0 launch runbook

Copy lives here; the blog post lives in the site repo (`perfsage.github.io/src/content/blog/introducing-perfsage-reveal-2-rust-20gb.md`, currently `draft: true`).

## Status (2026-12-20)

| Item | State |
|------|-------|
| PR #1 merged, `v2.0.0` tagged, release and Docker workflows green | Done |
| Release binary on a clean macOS machine | Verified (first attempt linked OpenSSL; fixed in PR #2 and the tag was re-cut, `scripts/check-binary.sh` now guards it) |
| Docker image `aashu3201/reveal:2.0.0` / `latest` (amd64, arm64) | Published; **not run** (no Docker daemon on the dev machine). Run it once and click **Export PDF** |
| GitHub description, topics, release notes | Done |
| Site: blog post, `/reveal/` page, archive, `llms.txt` | Live (perfsage.github.io PR #20) |
| LinkedIn posts | Not posted; copy in [linkedin.md](linkedin.md) |

## Order of operations

1. Open a PR `reveal-2-rust` → `main` and let `rust.yml` pass. Merge.
2. `git tag v2.0.0 && git push origin v2.0.0` (triggers `release.yml` and `docker-publish.yml`).
3. Verify the table above against the published artifacts.
4. `gh release edit v2.0.0 --notes-file docs/launch/release-notes-2.0.0.md`
5. GitHub repo settings: set the description to *"Load-test analysis for JMeter, k6, Locust and Gatling. 20 GB files, 29 charts, SLO verdicts, CI gate. Rust."* and topics (`jmeter`, `k6`, `locust`, `gatling`, `load-testing`, `performance`, `slo`, `rust`).
6. Docker Hub: paste `docs/DOCKERHUB.md` as the overview.
7. Site repo: set `draft: false` on the blog post (check `pubDate`), update `/reveal/` and `/tools/` copy (see below), build, deploy, run `npm run seo:bootstrap`.
8. Post LinkedIn (company, then personal an hour later) from [linkedin.md](linkedin.md). Link in the first comment.

## Site copy that is now stale (`perfsage.github.io`)

- `src/pages/reveal.astro`: says "Upload JMeter JTL files" and "Standard JMeter JTL/CSV result files". Add k6, Locust and Gatling, and the 20 GB / CI-gate claims.
- `src/pages/tools.astro` and the FAQ JSON-LD in `reveal.astro`: same wording.
