# syntax=docker/dockerfile:1
#
# zincos — multi-stage image.
#
#   docker build -t zincos:1.7.0 .
#   docker run --rm -v "$PWD":/work zincos:1.7.0 --help
#
# Builder pins the declared MSRV (Cargo.toml: rust-version = "1.88"). The
# project has zero external crates, so `--locked` is trivially satisfied and
# the build needs no network beyond the base image itself.
#
# Runtime contract: no root, no network, no shell tooling. Only the static-ish
# release binary is copied in; the index lives in the only writable dir, /idx.

# --------------------------------------------------------------------- build
FROM rust:1.88-slim AS builder

WORKDIR /build

# Only what the build needs. Deliberately NOT rust-toolchain.toml: the image
# already pins 1.88, and honouring that file would make rustup download a
# second toolchain at build time.
COPY Cargo.toml Cargo.lock ./
COPY src ./src

RUN cargo build --release --locked --bin zincos

# ------------------------------------------------------------------- runtime
FROM debian:bookworm-slim AS runtime

LABEL org.opencontainers.image.title="zincos" \
      org.opencontainers.image.description="Deterministic, zero-LLM codebase graph indexer and hybrid localization engine" \
      org.opencontainers.image.version="1.7.0" \
      org.opencontainers.image.licenses="MIT" \
      org.opencontainers.image.source="https://github.com/Rodriguesmath/zincos"

# Non-root from the very first instruction: uid/gid 10001, no login shell, no
# home directory writes needed outside /work.
RUN groupadd --gid 10001 zincos \
    && useradd --uid 10001 --gid 10001 --no-create-home --home-dir /work \
        --shell /usr/sbin/nologin zincos \
    && mkdir -p /idx /work \
    && chown 10001:10001 /idx /work

COPY --from=builder --chown=10001:10001 /build/target/release/zincos /usr/local/bin/zincos

RUN chmod 755 /usr/local/bin/zincos

# Index state goes to /idx; the repo is bind-mounted at /work.
ENV ZINCOS_INDEX_DIR=/idx \
    HOME=/work

WORKDIR /work

USER 10001:10001

ENTRYPOINT ["zincos"]
