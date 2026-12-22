#!/usr/bin/env bash
set -euo pipefail
ulimit -v 4194304
destination=${PARITY_REGRESSION_RESULTS:-/parity-data/regression}
mkdir -p "$destination/bin"
rm -rf "$destination/source"
cp -a /opt/pg_bulkload/bin "$destination/source"
ln -sf /usr/lib/postgresql/18/bin/psql "$destination/bin/psql"
cp /parity/loader.sh "$destination/bin/pg_bulkload"
chmod +x "$destination/bin/pg_bulkload"
