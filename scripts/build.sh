#!/usr/bin/env bash
# Release build + bundle for the host platform.
#
# `tauri build` is used when the CLI is present (it produces .app/.dmg, .msi, .deb/.AppImage);
# without it this falls back to a plain cargo release build, which is enough to ship the engine
# and to run the deck from a terminal.
set -euo pipefail
cd "$(dirname "$0")/.."

if [ -z "${CARGO_TARGET_DIR:-}" ]; then
  case "$(pwd -P)" in
    /Volumes/*) export CARGO_TARGET_DIR="${HOME}/.cache/audioflow-target" ;;
  esac
fi

echo "== tests (engine, release) =="
cargo test -p audioflow-engine --release

echo "== clippy =="
cargo clippy -p audioflow-engine -p audioflow-app --all-targets --release -- -D warnings || {
  echo "clippy reported issues (not fatal for this build)" >&2
}

echo "== release build =="
cargo build --release -p audioflow-app

if command -v cargo-tauri >/dev/null 2>&1 || cargo tauri --version >/dev/null 2>&1; then
  echo "== bundling with tauri-cli =="
  cargo tauri build
else
  echo
  echo "tauri-cli not installed: bundle step skipped."
  echo "  cargo install tauri-cli --locked   # then: cargo tauri build"
  echo "  binary: ${CARGO_TARGET_DIR:-target}/release/audioflow-app"
fi
