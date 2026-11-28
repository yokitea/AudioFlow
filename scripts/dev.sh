#!/usr/bin/env bash
# Run the deck against the real engine, from source.
#
# When the project sits on an ExFAT/NTFS volume, build artifacts go to the internal disk
# instead: those filesystems have no ownership and mishandle hardlinks and the incremental
# cache. Override with CARGO_TARGET_DIR if you want them somewhere else.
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
