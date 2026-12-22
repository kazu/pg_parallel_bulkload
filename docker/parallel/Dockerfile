# syntax=docker/dockerfile:1@sha256:4edf897a3ffa55b89f906fc8cc78afdb3f1834cc9c7083565e611a8a7d5fe99e
# Build the Rust loader for PostgreSQL 19.
ARG PPBL_BASE_IMAGE=postgres:19.0-bookworm
FROM ${PPBL_BASE_IMAGE} AS builder_system
RUN apt-get update && apt-get install -y --no-install-recommends \
    curl ca-certificates clang libclang-dev postgresql-server-dev-19 \
    && rm -rf /var/lib/apt/lists/*
FROM builder_system AS builder_toolchain
ENV RUSTUP_HOME=/usr/local/rustup CARGO_HOME=/usr/local/cargo PATH=/usr/local/cargo/bin:$PATH
# rust-toolchain.toml at / names the toolchain of every cargo below
COPY rust-toolchain.toml docker/rustup.sh /
RUN sh -e /rustup.sh
# pgrx generates PostgreSQL bindings from this server's headers.
ENV PGRX_PG_CONFIG_PATH=/usr/lib/postgresql/19/bin/pg_config
ENV CARGO_BUILD_JOBS=1
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY ring ./ring
COPY loader ./loader
COPY parity ./parity
COPY parallel/integrity.sh ./parallel/integrity.sh
FROM builder_toolchain AS builder_deps
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    cargo fetch --locked
FROM builder_deps AS builder_lint
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,id=ppbl-050-pg19-target,target=/build/target \
    rustc -V && cargo -V && \
    cargo fmt -p ppbl-ring -p ppbl --check && \
    cargo clippy --release --locked -p ppbl-ring -p ppbl --all-targets --no-default-features --features ppbl/pg19,ppbl/probe -- -D warnings
FROM builder_lint AS builder_build
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,id=ppbl-050-pg19-target,target=/build/target \
    cargo build --release --locked -p ppbl -p ppbl-ring --no-default-features --features ppbl/pg19,ppbl/probe && \
    mkdir -p /out && cp target/release/libppbl.so /out/ppbl.so && cp target/release/ppbl /out/ppbl
FROM builder_build AS builder_test
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,id=ppbl-050-pg19-target,target=/build/target \
    cargo test --release --locked -p ppbl-ring -p ppbl --no-default-features --features ppbl/pg19,ppbl/probe
# the seek.zst inputs are made in the container (bench/prepare.sh, loader/tests/*.sql)
FROM builder_test AS builder_seek
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,id=ppbl-050-seek-target,target=/build/seek-target \
    CARGO_TARGET_DIR=/build/seek-target cargo install seekzstdsep --version 0.9.0 --locked --root /out/seekzstdsep

FROM builder_seek AS builder

FROM ${PPBL_BASE_IMAGE} AS final
# gdb stops the loader at a chosen point for the crash matrix (parallel/crash.sh)
RUN apt-get update && apt-get install -y --no-install-recommends gdb zstd \
    && rm -rf /var/lib/apt/lists/*
COPY --from=builder /out/ppbl.so /usr/lib/postgresql/19/lib/ppbl.so
COPY loader/ppbl.control loader/ppbl--0.11.0.sql /usr/share/postgresql/19/extension/
# the recovery before a crashed cluster starts: ppbl -r (ring/src/recovery.rs)
COPY --from=builder /out/ppbl /usr/local/bin/ppbl
COPY --from=builder /out/seekzstdsep/bin/seekzstdsep /usr/local/bin/seekzstdsep
COPY loader/tests/*.sql /opt/ppbl/loader/tests/
COPY loader/tests/stdin_copyin.sh /opt/ppbl/loader/tests/
COPY loader/bench/*.sql /opt/ppbl/loader/bench/
# the bench, gate and parity scripts, so no host directory is bind-mounted
# and the compose files run against a remote docker context as they are
COPY bench /bench
COPY parallel /parallel
COPY parity /parity
