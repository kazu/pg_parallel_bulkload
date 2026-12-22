# syntax=docker/dockerfile:1@sha256:4edf897a3ffa55b89f906fc8cc78afdb3f1834cc9c7083565e611a8a7d5fe99e
# Keep the PG18 Rust/pg_bulkload image; replace only the timed legacy setup.
ARG NU_RUNTIME_IMAGE=ppbl-bench-nu-runtime:0.118.0
ARG BASE_IMAGE=ppbl-source-required:missing
FROM ${NU_RUNTIME_IMAGE} AS nushell
FROM ${BASE_IMAGE}
COPY --from=nushell /out/nu /usr/local/bin/nu
COPY bench/*.nu /bench/
COPY bench/prepare.sh /bench/prepare.sh
COPY parity/*.nu /parity/
COPY parallel/*.nu /parallel/
