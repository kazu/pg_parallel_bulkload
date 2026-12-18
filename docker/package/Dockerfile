FROM ppbl-t1:0 AS build
RUN ulimit -v 4194304; apt-get update && apt-get install -y --no-install-recommends \
    debhelper clang libclang-dev curl ca-certificates && rm -rf /var/lib/apt/lists/*
ENV RUSTUP_HOME=/usr/local/rustup CARGO_HOME=/usr/local/cargo PATH=/usr/local/cargo/bin:$PATH
COPY rust-toolchain.toml docker/rustup.sh /
RUN ulimit -v 4194304; sh -e /rustup.sh
WORKDIR /build/src
COPY LICENSE Makefile Cargo.toml Cargo.lock rust-toolchain.toml ./
COPY loader ./loader
COPY ring ./ring
COPY vendor/pg_bulkload ./vendor/pg_bulkload
COPY debian ./debian
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/build/src/target \
    ulimit -v 4194304; dpkg-buildpackage -b -us -uc

FROM build AS smoke-input
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    ulimit -v 4194304; cargo install seekzstdsep --version 0.9.0 --locked --root /test \
    && printf '1,alpha\n2,beta\n' > /test/rows.csv \
    && /test/bin/seekzstdsep convert -c 100000 -k /test/rows.csv /test/rows.csv.seek.zst

FROM postgres:18.6-bookworm@sha256:afc7e2d441324c0388fa80c3d24f733b4194a4eb7f47dd8ee2b08eb1a24a647c AS smoke
COPY --from=build /build/postgresql-18-pg-parallel-bulkload_*.deb /tmp/
RUN ulimit -v 4194304; apt-get install -y --no-install-recommends /tmp/postgresql-18-pg-parallel-bulkload_*.deb \
    && test -x /usr/lib/postgresql/18/bin/ppbl && pg_bulkload --version
COPY --from=smoke-input /test/rows.csv.seek.zst /tmp/ppbl-package-smoke.csv.seek.zst
COPY docker/package/smoke.sql /docker-entrypoint-initdb.d/

FROM debian:bookworm-slim AS package
COPY --from=build /build/postgresql-18-pg-parallel-bulkload_*.deb /packages/
ENTRYPOINT ["tar", "-C", "/packages", "-cf", "-", "."]
