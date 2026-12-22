#!/usr/bin/env bash
# Exercise ppbl's COPY-in protocol through WRITER=BINARY, then compare bytes
# with the same CSV read from a server-side file. Pass psql connection args.
set -euo pipefail

case_dir=$(mktemp -d /tmp/ppbl-stdin-copyin.XXXXXX)
trap 'rm -rf -- "$case_dir"' EXIT
chmod 0777 "$case_dir"
printf '1,alpha\n2,beta\n' > "$case_dir/input.csv"
chmod 0644 "$case_dir/input.csv"

psql_args=("$@")
query() {
    timeout 20s psql -X -v ON_ERROR_STOP=1 -Atq "${psql_args[@]}" -c "$1"
}

file_count=$(query "SELECT count FROM ppbl.load(ARRAY[
    'INPUT=$case_dir/input.csv', 'OUTPUT=$case_dir/file.bin',
    'TYPE=CSV', 'WRITER=BINARY', 'OUT_COL=INTEGER', 'OUT_COL=CHAR(16)']);")
test "$file_count" = 2

# This SELECT must produce CopyInResponse. The client sends the CSV bytes via
# libpq; a regular SQL COPY would not enter bl::source::Source::create("stdin").
stdin_count=$(timeout 20s psql -X -v ON_ERROR_STOP=1 -Atq "${psql_args[@]}" -c \
    "SELECT count FROM ppbl.load(ARRAY[
        'INPUT=stdin', 'OUTPUT=$case_dir/stdin.bin',
        'TYPE=CSV', 'WRITER=BINARY', 'OUT_COL=INTEGER', 'OUT_COL=CHAR(16)']);" \
    < "$case_dir/input.csv")
test "$stdin_count" = 2

same_bytes=$(query "SELECT pg_read_binary_file('$case_dir/stdin.bin') =
    pg_read_binary_file('$case_dir/file.bin') AND
    octet_length(pg_read_binary_file('$case_dir/stdin.bin')) > 0;")
test "$same_bytes" = t
printf 'ppbl INPUT=stdin COPY-in: 2 rows, binary output matches file input\n'
