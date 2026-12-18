FROM postgres:18.6-bookworm@sha256:afc7e2d441324c0388fa80c3d24f733b4194a4eb7f47dd8ee2b08eb1a24a647c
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
    && apt-get update && apt-get install -y --no-install-recommends ca-certificates \
    && echo 'deb [ signed-by=/usr/local/share/keyrings/postgres.gpg.asc ] https://apt-archive.postgresql.org/pub/repos/apt bookworm-pgdg-archive main' \
       > /etc/apt/sources.list.d/pgdg-archive.list \
    && rm -rf /var/lib/apt/lists/*
RUN ulimit -v 4194304; apt-get update && apt-get install -y --no-install-recommends \
    build-essential postgresql-server-dev-18="$PG_VERSION" postgresql-18-dbgsym="$PG_VERSION" \
    libpq-dev="$PG_VERSION" libpq5="$PG_VERSION" \
    linux-perf strace time procps \
    libselinux1-dev libzstd-dev liblz4-dev libpam0g-dev libkrb5-dev zlib1g-dev libreadline-dev libnuma-dev \
    && rm -rf /var/lib/apt/lists/*
COPY vendor/pg_bulkload /opt/pg_bulkload
WORKDIR /opt/pg_bulkload
RUN ulimit -v 4194304; make -j2 USE_PGXS=1 PG_CONFIG=/usr/lib/postgresql/18/bin/pg_config \
    $(test "$BUILD_PROFILE" = 0 || echo USE_PROFILE=1) && make USE_PGXS=1 install \
    && chown -R postgres:postgres /opt/pg_bulkload
WORKDIR /bench
