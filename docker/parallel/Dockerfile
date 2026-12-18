# syntax=docker/dockerfile:1@sha256:4edf897a3ffa55b89f906fc8cc78afdb3f1834cc9c7083565e611a8a7d5fe99e
# The loader module $libdir/ppbl, built from the Rust workspace (loader/ on
# ring/) against the PostgreSQL 18 and libpgbulkload of the T1 image, then
# installed into a copy of that image for parallel/run.sh and the parity runs.
FROM ppbl-t1:0 AS builder
RUN ulimit -v 4194304; apt-get update && apt-get install -y --no-install-recommends \
    curl ca-certificates clang libclang-dev \
    && rm -rf /var/lib/apt/lists/*
ENV RUSTUP_HOME=/usr/local/rustup CARGO_HOME=/usr/local/cargo PATH=/usr/local/cargo/bin:$PATH
# rust-toolchain.toml at / names the toolchain of every cargo below
COPY rust-toolchain.toml docker/rustup.sh /
RUN ulimit -v 4194304; sh -e /rustup.sh
# pgrx's pg_sys bindings and our libpgbulkload bindings come from this server's headers
ENV PGRX_PG_CONFIG_PATH=/usr/lib/postgresql/18/bin/pg_config
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY ring ./ring
COPY loader ./loader
COPY parity ./parity
COPY parallel/integrity.sh ./parallel/integrity.sh
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/build/target \
    ulimit -v 4194304; rustc -V && cargo -V && \
    cargo fmt -p ppbl-ring -p ppbl --check && \
    cargo clippy --release --locked -p ppbl-ring -p ppbl --all-targets --features probe -- -D warnings && \
    cargo build --release --locked -p ppbl -p ppbl-ring --features ppbl/probe && \
    cargo test --release --locked -p ppbl-ring -p ppbl --features ppbl/probe && \
    mkdir -p /out && cp target/release/libppbl.so /out/ppbl.so && cp target/release/ppbl /out/ppbl
# the seek.zst inputs are made in the container (bench/prepare.sh, loader/tests/*.sql)
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    ulimit -v 4194304; cargo install seekzstdsep --version 0.9.0 --locked --root /out/seekzstdsep

FROM ppbl-t1:0
# gdb stops the loader at a chosen point for the crash matrix (parallel/crash.sh)
RUN ulimit -v 4194304; apt-get update && apt-get install -y --no-install-recommends gdb zstd \
    && rm -rf /var/lib/apt/lists/*
COPY --from=builder /out/ppbl.so /usr/lib/postgresql/18/lib/ppbl.so
COPY loader/ppbl.control loader/ppbl--0.8.0.sql /usr/share/postgresql/18/extension/
# the recovery before a crashed cluster starts: ppbl -r (ring/src/recovery.rs)
COPY --from=builder /out/ppbl /usr/local/bin/ppbl
COPY --from=builder /out/seekzstdsep/bin/seekzstdsep /usr/local/bin/seekzstdsep
COPY loader/tests/*.sql /opt/ppbl/loader/tests/
COPY loader/bench/*.sql /opt/ppbl/loader/bench/
# the bench, gate and parity scripts, so no host directory is bind-mounted
# and the compose files run against a remote docker context as they are
COPY bench /bench
COPY parallel /parallel
COPY parity /parity
