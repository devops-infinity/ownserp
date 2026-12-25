# syntax=docker/dockerfile:1

FROM rust:1.100.1-trixie@sha256:d8efef4176c256ac3b3a94cb964ce570e37906df5a818b4e8a0993a886b5932f AS builder
WORKDIR /src
RUN cargo install --locked cargo-auditable --version 0.7.8
COPY .cargo/config.toml ./.cargo/config.toml
COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
COPY crates ./crates
ARG OWNSERP_BUILD_COMMIT
ARG SOURCE_DATE_EPOCH
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/src/target \
    cargo auditable build --profile dist --locked --bin ownserp \
    && cp target/dist/ownserp /tmp/ownserp

FROM debian:trixie-slim@sha256:faa19aad47c2bab02ff384beff2e98af8a452d6a089015a639b502e123d48979
LABEL org.opencontainers.image.title="OwnSERP" \
      org.opencontainers.image.description="OwnSERP, an MCP server and REST API for the Serper.dev search API" \
      org.opencontainers.image.source="https://github.com/devops-infinity/ownserp" \
      org.opencontainers.image.version="10.0.0" \
      org.opencontainers.image.licenses="MIT OR Apache-2.0"
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --system --gid 10001 ownserp \
    && useradd --system --no-log-init --uid 10001 --gid 10001 --create-home ownserp \
    && install -d -o 10001 -g 10001 -m 0700 /var/lib/ownserp
COPY --from=builder /tmp/ownserp /usr/local/bin/ownserp
USER 10001:10001
ENV OWNSERP_BIND=0.0.0.0:8777 \
    OWNSERP_LEDGER_DIR=/var/lib/ownserp/ledger \
    OWNSERP_TOKEN_STORE=/var/lib/ownserp/tokens.json \
    OWNSERP_IN_CONTAINER=1
VOLUME ["/var/lib/ownserp"]
EXPOSE 8777
HEALTHCHECK --interval=30s --timeout=5s --start-period=5s --retries=3 \
    CMD host="${OWNSERP_BIND%:*}"; case "$host" in 0.0.0.0|::) host=127.0.0.1 ;; esac; curl -q -fsS --noproxy '*' "http://$host:${OWNSERP_BIND##*:}/readyz"
ENTRYPOINT ["ownserp"]
CMD ["serve", "--http"]
