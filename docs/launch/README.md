# Reveal 2.0 launch runbook

Copy lives here; the blog post lives in the site repo (`perfsage.github.io/src/content/blog/introducing-perfsage-reveal-2-rust-20gb.md`, currently `draft: true`).

## Not yet verified (do these before announcing)

| Item | Why | How |
|------|-----|-----|
| Docker image builds and runs | No Docker daemon was available while building 2.0 | Tag, let `docker-publish.yml` run, then `docker run -p 8000:8000 -e PERFSAGE_SECRET=... aashu3201/reveal:2.0.0`, upload a sample, open a report |
| Release binaries | `release.yml` has not run | After the tag, download one archive, run `PERFSAGE_SECRET=... ./reveal serve` |
| Docker Hub secrets | See `docs/GITHUB_SECRETS.md` | Confirm `DOCKERHUB_USERNAME` / `DOCKERHUB_TOKEN` exist on the repo |
| PDF export in the image | Needs Chromium in the runtime stage | Click **Export PDF** in the running container |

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
