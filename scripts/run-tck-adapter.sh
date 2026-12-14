#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export FYRE_TCK_DIR="${FYRE_TCK_DIR:-${ROOT_DIR}/../fyre-tck}"

if [[ ! -d "${FYRE_TCK_DIR}/fixtures" ]]; then
  echo "ERROR: FYRE_TCK_DIR fixtures not found at ${FYRE_TCK_DIR}/fixtures" >&2
  exit 1
fi

echo "==> Running fyre-gtk TCK conformance adapter (FYRE_TCK_DIR=${FYRE_TCK_DIR})"
cd "${ROOT_DIR}"

cargo test -p fyre-gtk --test tck_conformance -- --nocapture
cargo test -p fyre-location -p fyre-motion -p fyre-notifications -- --nocapture

echo "==> fyre-gtk TCK adapter PASSED!"
