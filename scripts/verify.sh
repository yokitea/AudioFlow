#!/usr/bin/env bash
# The claims this project makes, checked in one command.
#
#   1. the true-peak guard never lets a sample past the ceiling          (engine unit tests)
#   2. a transparent path is bit-identical to the decode                 (integration tests)
#   3. an album joins without losing or adding a frame                   (integration tests)
#   4. on real FLAC files, decoded audio matches the container's own MD5 (needs AUDIOFLOW_TEST_DIR)
set -euo pipefail
cd "$(dirname "$0")/.."
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-${HOME}/.cache/audioflow-target}"

echo "== unit + integration =="
cargo test -p audioflow-engine --release

echo
echo "== device plan on this machine =="
cargo run -q -p audioflow-engine --release --example devices

if [ -n "${AUDIOFLOW_TEST_DIR:-}" ]; then
  echo
  echo "== real library (${AUDIOFLOW_TEST_DIR}) =="
  cargo test -p audioflow-engine --test flac_library --release -- --ignored --nocapture --test-threads=1
else
  echo
  echo "set AUDIOFLOW_TEST_DIR to a folder of FLAC files to also run the real-library checks:"
  echo "  AUDIOFLOW_TEST_DIR=\"/path/to/album\" ./scripts/verify.sh"
fi
