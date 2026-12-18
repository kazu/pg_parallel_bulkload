#!/usr/bin/env bash
set -euo pipefail
ulimit -v 4194304
psql=(psql -X -v ON_ERROR_STOP=1 -d postgres)
destination=/parity-data/selftest
mkdir -p "$destination"
rm -f /parity-data/input.csv
"${psql[@]}" -v kind=ordinary -f /parity/fixtures.sql > "$destination/setup.log" 2>&1
"${psql[@]}" -c "INSERT INTO parity.reference VALUES (1, 'test', 1); INSERT INTO parity.actual VALUES (1, 'test', 1)" > "$destination/seed.log" 2>&1
"${psql[@]}" -v target=parity.actual -v reference=parity.reference -f /parity/check.sql > "$destination/positive.log" 2>&1
"${psql[@]}" -v target=parity.actual -f /parity/physical.sql > "$destination/positive-physical.log" 2>&1
"${psql[@]}" -c 'DELETE FROM parity.actual WHERE id=1' > "$destination/delete.log" 2>&1
if "${psql[@]}" -v target=parity.actual -v reference=parity.reference -f /parity/check.sql > "$destination/negative-content.log" 2>&1; then
    exit 1
fi
constraint=$("${psql[@]}" -Atc "SELECT conname FROM pg_constraint WHERE conrelid='parity.actual'::regclass AND contype='c'")
"${psql[@]}" -c "ALTER TABLE parity.actual DROP CONSTRAINT \"$constraint\"; INSERT INTO parity.actual VALUES (1, 'test', -1)" > "$destination/invalid.log" 2>&1
"${psql[@]}" -c 'ALTER TABLE parity.reference DROP CONSTRAINT reference_bucket_check; UPDATE parity.reference SET bucket=-1 WHERE id=1' >> "$destination/invalid.log" 2>&1
if "${psql[@]}" -v target=parity.actual -v reference=parity.reference -f /parity/check.sql > "$destination/negative-constraint.log" 2>&1; then
    exit 1
fi
printf 'selftest=PASS\n' > "$destination/result"
