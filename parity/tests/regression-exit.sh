#!/usr/bin/env bash
set -euo pipefail
ulimit -v 4194304
destination=/parity-data/selftest-regression
mkdir -p "$destination/bin"
cp /parity/tests/make "$destination/bin/make"
chmod +x "$destination/bin/make"
set +e
PATH="$destination/bin:$PATH" PARITY_REGRESSION_RESULTS="$destination" bash /parity/regression.sh
status=$?
set -e
[[ $(cat "$destination/exit") == 99 && $status != 0 ]]
cp "$destination/exit" "$destination/injected-failure.exit"
PATH="$destination/bin:$PATH" PARITY_TEST_MAKE_EXIT=0 PARITY_REGRESSION_RESULTS="$destination" bash /parity/regression.sh
[[ $(cat "$destination/exit") == 0 ]]
