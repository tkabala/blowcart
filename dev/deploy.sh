#!/usr/bin/env bash
# Build a release binary and copy it into ~/.local/bin (by rename) on a device over SSH.
#   DEPLOY_HOST=deck@<device-ip> dev/deploy.sh
# DEPLOY_PORT defaults to 22.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
HOST="${DEPLOY_HOST:?set DEPLOY_HOST, e.g. deck@<device-ip>}"
PORT="${DEPLOY_PORT:-22}"
BIN="$(sed -n 's/^name = "\(.*\)"/\1/p' "$ROOT/Cargo.toml" | head -1)"

cargo build --release --manifest-path "$ROOT/Cargo.toml"
ssh -p "$PORT" -o StrictHostKeyChecking=accept-new "$HOST" 'mkdir -p ~/.local/bin'
scp -P "$PORT" "$ROOT/target/release/$BIN" "$HOST:.local/bin/$BIN.new"
# Rename over the old binary: a running launch holds it ("text file busy").
ssh -p "$PORT" "$HOST" "mv ~/.local/bin/$BIN.new ~/.local/bin/$BIN"
ssh -p "$PORT" "$HOST" "~/.local/bin/$BIN --version"
