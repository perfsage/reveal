# syntax=docker/dockerfile:1

# ─── build from source ────────────────────────────────────────────────────────
FROM rust:1-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock rustfmt.toml ./
COPY crates crates
RUN cargo build --release --locked -p reveal-cli && strip target/release/reveal

# ─── runtime base: Chromium is only used for PDF export ───────────────────────
FROM debian:bookworm-slim AS runtime-base
RUN apt-get update && apt-get install -y --no-install-recommends \
        chromium fonts-liberation ca-certificates tini \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --uid 1000 --create-home reveal \
    && mkdir -p /app/data && chown -R reveal:reveal /app
WORKDIR /app
# The container listens on all interfaces, so `serve` needs authentication: pass
# PERFSAGE_ADMIN_PASSWORD (recommended) or, to run open, REVEAL_INSECURE_NO_AUTH=true.
ENV CHROME_BIN=/usr/bin/chromium \
    DATA_DIR=/app/data \
    DATABASE_URL=/app/data/perfsage.db \
    HOST=0.0.0.0 \
    PORT=8000
ARG PERFSAGE_VERSION=2.1.0
LABEL org.opencontainers.image.title="PerfSage Reveal" \
      org.opencontainers.image.description="Load-test analysis for JMeter, k6, Locust and Gatling results, streamed from files of 20 GB and more" \
      org.opencontainers.image.source="https://github.com/perfsage/reveal" \
      org.opencontainers.image.version="${PERFSAGE_VERSION}" \
      org.opencontainers.image.vendor="PerfSage"
EXPOSE 8000
VOLUME ["/app/data"]
USER reveal
ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/reveal"]
CMD ["serve"]

# ─── default image: binary built above ────────────────────────────────────────
FROM runtime-base AS runtime
COPY --from=build /src/target/release/reveal /usr/local/bin/reveal

# ─── CI image: binary prebuilt per architecture (dist/<amd64|arm64>/reveal) ───
FROM runtime-base AS runtime-prebuilt
ARG TARGETARCH
COPY dist/${TARGETARCH}/reveal /usr/local/bin/reveal
