# syntax=docker/dockerfile:1
#
# AI Day Trader (adt) container image. See deploy/README.md for running it.
#
#   docker build -t adt:local .
#
# Two stages: the Rust toolchain builds a release binary with BuildKit cache mounts for
# the cargo registry and target/, then a slim Debian runtime holds only the binary, the
# static web files and ca-certificates. reqwest uses rustls and rusqlite is bundled, so
# the runtime needs no OpenSSL and no libsqlite. No secrets, .env or data/ ever enter the
# build context (.dockerignore); secrets arrive at run time as Docker secrets (*_FILE).

# Pinned to the toolchain the project is built and tested with (rustc --version).
ARG RUST_VERSION=1.100.1
ARG DEBIAN_RELEASE=bookworm

FROM rust:${RUST_VERSION}-${DEBIAN_RELEASE} AS build
WORKDIR /src

COPY Cargo.toml Cargo.lock ./
COPY migrations ./migrations
COPY src ./src

# The binary is copied out of the cached target/ inside the same RUN, because a cache
# mount is not part of the image layer.
RUN --mount=type=cache,id=adt-cargo-registry,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=adt-cargo-git,target=/usr/local/cargo/git,sharing=locked \
    --mount=type=cache,id=adt-target,target=/src/target,sharing=locked \
    cargo build --release --locked --bin adt \
 && install -D -m 0755 target/release/adt /out/adt

FROM debian:${DEBIAN_RELEASE}-slim AS runtime

RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates \
 && rm -rf /var/lib/apt/lists/* \
 && groupadd --gid 10001 adt \
 && useradd --uid 10001 --gid 10001 --home-dir /app --no-create-home --shell /usr/sbin/nologin adt \
 && install -d -o 10001 -g 10001 -m 0700 /data /backups

COPY --from=build /out/adt /usr/local/bin/adt
COPY --chmod=0755 deploy/backup-loop.sh /usr/local/bin/backup-loop.sh
COPY static /app/static

# ADT_ENV_FILE=/dev/null: the container never reads a .env; settings come from the
# environment and secrets from /run/secrets via NAME_FILE.
ENV ADT_PROJECT_ROOT=/app \
    ADT_ENV_FILE=/dev/null \
    TRADER_JOURNAL_PATH=/data/journal.db \
    DESK_HOST=0.0.0.0 \
    DESK_PORT=8000 \
    DESK_START_NEWSBOT=false \
    RUST_LOG=info

USER 10001:10001
WORKDIR /app
EXPOSE 8000
VOLUME ["/data"]

# `adt health` GETs http://127.0.0.1:$DESK_PORT/healthz (there is no curl in the image).
HEALTHCHECK --interval=30s --timeout=6s --start-period=30s --retries=3 CMD ["adt", "health"]
STOPSIGNAL SIGTERM

ENTRYPOINT []
CMD ["adt", "desk"]

LABEL org.opencontainers.image.title="adt" \
      org.opencontainers.image.description="AI Day Trader desk (multi-user)" \
      org.opencontainers.image.licenses="MIT"
