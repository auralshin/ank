#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT="$ROOT/bindings/sdk/src/types"

rm -rf "$OUT"
mkdir -p "$OUT"
export TS_RS_EXPORT_DIR="$OUT"

# Use PACKAGE NAMES exactly as in each crate's [package].name (hyphenated)
CRATES=(
  ank-common
  ank-accounting
  ank-protocol
  ank-exec
  ank-oracle
  ank-risk
  ank-replay
  ank-engine
  ank-protocol-aave-v3
  ank-protocol-uniswap-v3
  ank-protocol-pendle
  ank-protocol-lido
  ank-protocol-hyperliquid
)

for PKG in "${CRATES[@]}"; do
  echo "→ Generating TS for $PKG"
  cargo check \
    --manifest-path "$ROOT/Cargo.toml" \
    -p "$PKG" \
    -F ts-bindings >/dev/null
done

echo "✅ TS types generated → $OUT"
