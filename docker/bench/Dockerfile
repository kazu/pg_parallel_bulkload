ARG BENCH_BASE_IMAGE=postgres:18.6-bookworm@sha256:afc7e2d441324c0388fa80c3d24f733b4194a4eb7f47dd8ee2b08eb1a24a647c
FROM ${BENCH_BASE_IMAGE} AS bench_base
ARG BUILD_PROFILE=0
# apt: Debian as its snapshots stood at 2026-11-07 07:17Z, pgdg's superseded
# versions over https, and a failed fetch failing the update; the images built
# FROM ppbl-t1:0 inherit all three
RUN ulimit -v 4194304; printf 'Acquire::Check-Valid-Until "false";\nAPT::Update::Error-Mode "any";\n' \
       > /etc/apt/apt.conf.d/99ppbl-apt \
    && sed -i \
       -e 's|^URIs: http://deb.debian.org/debian$|URIs: http://snapshot.debian.org/archive/debian/20261107T024144Z|' \
       -e 's|^URIs: http://deb.debian.org/debian-security$|URIs: http://snapshot.debian.org/archive/debian-security/20261106T203307Z|' \
       /etc/apt/sources.list.d/debian.sources \
    && apt-get update && apt-get install -y --no-install-recommends ca-certificates curl \
    && echo 'deb [ signed-by=/usr/local/share/keyrings/postgres.gpg.asc ] https://apt-archive.postgresql.org/pub/repos/apt bookworm-pgdg-archive main' \
       > /etc/apt/sources.list.d/pgdg-archive.list \
    && rm -rf /var/lib/apt/lists/*
RUN ulimit -v 4194304; apt-get update && apt-get install -y --no-install-recommends \
    build-essential postgresql-server-dev-18="$PG_VERSION" postgresql-18-dbgsym="$PG_VERSION" \
    libpq-dev="$PG_VERSION" libpq5="$PG_VERSION" \
    linux-perf strace time procps \
    libselinux1-dev libzstd-dev liblz4-dev libpam0g-dev libkrb5-dev zlib1g-dev libreadline-dev libnuma-dev \
    && rm -rf /var/lib/apt/lists/*
FROM bench_base AS seek_builder
ENV RUSTUP_HOME=/usr/local/rustup CARGO_HOME=/usr/local/cargo PATH=/usr/local/cargo/bin:$PATH
COPY rust-toolchain.toml docker/rustup.sh /
RUN ulimit -v 4194304; sh -e /rustup.sh
RUN ulimit -v 4194304; CARGO_BUILD_JOBS=1 cargo install seekzstdsep --version 0.9.0 --locked --root /out/seekzstdsep
FROM bench_base
ARG TARGETARCH
RUN ulimit -v 4194304; set -eu; \
    case "$TARGETARCH" in \
      amd64) archive_arch=x86_64; archive_sha=914a5c3ba77a5c9395400247fd132de523b94026c16ff26921434a7ecd67c010 ;; \
      arm64) archive_arch=aarch64; archive_sha=0e79af5dd5d67b76015e6f28e87d2e7ae214ecfe084fdae77cf63352945d4956 ;; \
      *) echo "Unsupported Nushell architecture: $TARGETARCH" >&2; exit 1 ;; \
    esac; \
    archive="nu-0.118.0-${archive_arch}-unknown-linux-gnu"; \
    curl -fL --retry 2 "https://github.com/nushell/nushell/releases/download/0.118.0/${archive}.tar.gz" -o /tmp/nu.tar.gz; \
    echo "${archive_sha}  /tmp/nu.tar.gz" | sha256sum -c -; \
    tar -xzf /tmp/nu.tar.gz -C /usr/local/bin --strip-components=1 "${archive}/nu"; \
    rm /tmp/nu.tar.gz; \
    nu --version
COPY --from=seek_builder /out/seekzstdsep/bin/seekzstdsep /usr/local/bin/seekzstdsep
COPY vendor/pg_bulkload /opt/pg_bulkload
WORKDIR /opt/pg_bulkload
RUN ulimit -v 4194304; make -j2 USE_PGXS=1 PG_CONFIG=/usr/lib/postgresql/18/bin/pg_config \
    $(test "$BUILD_PROFILE" = 0 || echo USE_PROFILE=1) && make USE_PGXS=1 install \
    && chown -R postgres:postgres /opt/pg_bulkload
WORKDIR /bench
