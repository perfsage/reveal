# One-time setup for CI/CD

## GitHub repository secrets

Add these under **Settings → Secrets and variables → Actions** in [perfsage/reveal](https://github.com/perfsage/reveal):

| Secret | Description |
|--------|-------------|
| `DOCKERHUB_USERNAME` | Docker Hub username (e.g. `perfsage`) |
| `DOCKERHUB_TOKEN` | Docker Hub access token ([create here](https://hub.docker.com/settings/security)) |

## What happens on push

| Event | CI | Docker Publish |
|-------|-----|----------------|
| Push to `main` | fmt, clippy, tests, smoke | Builds multi-arch image → `aashu3201/reveal:latest`, `:2.0.0`, `:sha-…` |
| Tag `v*` | Same, plus **Release** (binaries on the GitHub release) | Also pushes the semver tag (e.g. `:2.0.0`) |
| Pull request | CI only | — |

Docker Hub README is synced from [`docs/DOCKERHUB.md`](DOCKERHUB.md) on every publish.

## Release checklist

1. Update [`VERSION`](../VERSION) and [`CHANGELOG.md`](../CHANGELOG.md)
2. Keep `version` in the workspace `Cargo.toml` equal to `VERSION`
3. Commit: `git commit -m "release: v2.0.0"`
4. Tag: `git tag v2.0.0 && git push origin main --tags`
