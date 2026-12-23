FROM postgres:19.0-bookworm AS build
RUN apt-get update && apt-get install -y --no-install-recommends \
    build-essential debhelper clang libclang-dev postgresql-server-dev-19 curl ca-certificates \
    && rm -rf /var/lib/apt/lists/*
ENV RUSTUP_HOME=/usr/local/rustup CARGO_HOME=/usr/local/cargo PATH=/usr/local/cargo/bin:$PATH
ENV CARGO_BUILD_JOBS=1
COPY rust-toolchain.toml docker/rustup.sh /
RUN sh -e /rustup.sh
WORKDIR /build/src
COPY Makefile Cargo.toml Cargo.lock rust-toolchain.toml ./
COPY loader ./loader
COPY ring ./ring
COPY LICENSE ./LICENSE
COPY debian ./debian
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/build/target \
    set -eu; \
    ulimit -v 4194304; \
    version="$(dpkg-parsechangelog -S Version)"; \
    upstream_version="${version%-*}"; \
    timestamp="$(dpkg-parsechangelog -S Timestamp)"; \
    tar -C /build --sort=name --mtime="@$timestamp" --owner=0 --group=0 --numeric-owner \
        --exclude=src/debian --exclude=src/target \
        --transform="s,^src,ppbl-$upstream_version," \
        -cJf "/build/ppbl_${upstream_version}.orig.tar.xz" src; \
    TARGET_DIR=/build/target dpkg-buildpackage -F -us -uc

FROM build AS smoke-input
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    cargo install seekzstdsep --version 0.9.0 --locked --root /test \
    && printf '1,alpha\n2,beta\n' > /test/rows.csv \
    && /test/bin/seekzstdsep convert -c 100000 -k /test/rows.csv /test/rows.csv.seek.zst

FROM postgres:19.0-bookworm AS smoke
COPY --from=build /build/postgresql-19-ppbl_*.deb /tmp/
RUN ulimit -v 4194304; apt-get install -y --no-install-recommends /tmp/postgresql-19-ppbl_*.deb \
    && test -x /usr/lib/postgresql/19/bin/ppbl
COPY --from=smoke-input /test/rows.csv.seek.zst /tmp/ppbl-package-smoke.csv.seek.zst
COPY docker/package/smoke.sql /docker-entrypoint-initdb.d/

FROM debian:bookworm-slim AS package
COPY --from=build /build/postgresql-19-ppbl_*.deb /build/ppbl_*.dsc \
    /build/ppbl_*.orig.tar.xz /build/ppbl_*.debian.tar.xz /packages/
ENTRYPOINT ["tar", "-C", "/packages", "-cf", "-", "."]
