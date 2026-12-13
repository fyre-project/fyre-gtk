#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SRC_DIST="${1:-${ROOT_DIR}/../crane-mock/dist}"
VENDOR_DIR="${ROOT_DIR}/third_party/crane-mock"

if [[ ! -f "${SRC_DIST}/include/crane_mock.h" ]]; then
  echo "error: crane_mock.h not found at ${SRC_DIST}/include/crane_mock.h" >&2
  echo "usage: $0 [path/to/crane-mock/dist]" >&2
  exit 1
fi

mkdir -p "${VENDOR_DIR}/include"
cp "${SRC_DIST}/include/crane_mock.h" "${VENDOR_DIR}/include/crane_mock.h"

PLATFORMS=(
  macos-arm64
  macos-x86_64
  linux-x86_64
  linux-aarch64
)

for platform in "${PLATFORMS[@]}"; do
  src_lib="${SRC_DIST}/native/${platform}/libcrane_mock.a"
  if [[ ! -f "${src_lib}" ]]; then
    echo "error: missing static library ${src_lib}" >&2
    exit 1
  fi
  mkdir -p "${VENDOR_DIR}/native/${platform}"
  cp "${src_lib}" "${VENDOR_DIR}/native/${platform}/libcrane_mock.a"
done

echo "Synced crane-mock v0.2.0 header and ${#PLATFORMS[@]} static libraries into ${VENDOR_DIR}"
