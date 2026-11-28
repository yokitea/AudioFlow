#!/usr/bin/env bash
# Run the deck against the real engine, from source.
#
# Build artifacts go on the internal disk by default: /Volumes/krupuk is ExFAT and mounted
# noowners, which makes hardlinks, sparse files and the incremental cache behave badly. Override
# with CARGO_TARGET_DIR if the project lives somewhere normal.
set -euo pipefail
cd "$(dirname "$0")/.."

if [ -z "${CARGO_TARGET_DIR:-}" ]; then
  case "$(pwd -P)" in
    /Volumes/*) export CARGO_TARGET_DIR="${HOME}/.cache/audioflow-target" ;;
  esac
fi
mkdir -p "${CARGO_TARGET_DIR:-target}"

# The engine's DSP tests are the fast gate; run them before spending time on the shell.
cargo test -p audioflow-engine --lib

AUDIOFLOW_LIBRARY="${AUDIOFLOW_LIBRARY:-}" exec cargo run -p audioflow-app
