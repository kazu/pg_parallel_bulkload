# syntax=docker/dockerfile:1@sha256:4edf897a3ffa55b89f906fc8cc78afdb3f1834cc9c7083565e611a8a7d5fe99e
FROM ppbl-t1:0 AS builder
RUN ulimit -v 4194304; apt-get update && apt-get install -y --no-install-recommends \
    curl ca-certificates clang libclang-dev \
    && rm -rf /var/lib/apt/lists/*
ENV RUSTUP_HOME=/usr/local/rustup CARGO_HOME=/usr/local/cargo PATH=/usr/local/cargo/bin:$PATH
# rust-toolchain.toml at / names the toolchain of every cargo below
COPY rust-toolchain.toml docker/rustup.sh /
RUN ulimit -v 4194304; sh -e /rustup.sh
ENV PGRX_PG_CONFIG_PATH=/usr/lib/postgresql/18/bin/pg_config
ENV CARGO_TARGET_DIR=/build/target-sort-compare
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY ring ./ring
COPY loader ./loader
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/build/target-sort-compare \
    ulimit -v 4194304; rustc -V && cargo -V && \
    cargo fmt -p ppbl --check && \
    cargo clippy --release --locked -p ppbl --all-targets --features probe -- -D warnings -A clippy::field_reassign_with_default && \
    cargo test --release --locked -p ppbl-ring --test memkey && \
    cargo build --release --locked -p ppbl --features probe && \
    mkdir -p /out && cp target-sort-compare/release/libppbl.so /out/ppbl_sort_compare.so
FROM ppbl-t1:0
COPY --from=builder /out/ppbl_sort_compare.so /usr/lib/postgresql/18/lib/ppbl_sort_compare.so
