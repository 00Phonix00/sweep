# syntax=docker/dockerfile:1

FROM rust:1-bookworm AS builder

ARG TARGETARCH

WORKDIR /build

RUN apt-get update \
    && apt-get install -y --no-install-recommends cmake \
    && rm -rf /var/lib/apt/lists/*

COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY benches ./benches

RUN --mount=type=cache,id=cargo-registry-${TARGETARCH},target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=cargo-git-${TARGETARCH},target=/usr/local/cargo/git,sharing=locked \
    --mount=type=cache,id=sweep-target-${TARGETARCH},target=/build/target,sharing=locked \
    cargo build --release --locked \
    && cp /build/target/release/sweep /usr/local/bin/sweep \
    && strip /usr/local/bin/sweep

FROM debian:bookworm-slim AS runtime

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 10001 --system sweep \
    && useradd --uid 10001 --gid sweep --system --home-dir /data --shell /usr/sbin/nologin sweep \
    && mkdir -p /data/plugins \
    && chown -R sweep:sweep /data

COPY --from=builder /usr/local/bin/sweep /usr/local/bin/sweep

USER sweep
WORKDIR /data
VOLUME ["/data"]

# 25565: Minecraft proxy, 9225: optional Prometheus metrics
EXPOSE 25565/tcp 9225/tcp

ENTRYPOINT ["/usr/local/bin/sweep"]
