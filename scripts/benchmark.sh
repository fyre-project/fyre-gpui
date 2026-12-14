#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

echo "==> 1. Building Release workspace & examples with zero warnings (RUSTFLAGS=\"-D warnings\")..."
RUSTFLAGS="-D warnings" cargo build --release --workspace --bins --examples

SHOWCASE_BIN="$ROOT_DIR/target/release/fyre-gpui"
STARTER_BIN="$ROOT_DIR/target/release/examples/fyre_starter"

for bin in "$SHOWCASE_BIN" "$STARTER_BIN"; do
  if [[ ! -x "$bin" ]]; then
    echo "ERROR: Expected Release binary not found at $bin" >&2
    exit 1
  fi
  SIZE_BYTES=$(wc -c < "$bin" | tr -d ' ')
  SIZE_MIB=$(awk "BEGIN { printf \"%.2f\", $SIZE_BYTES / (1024 * 1024) }")
  echo "    Built $bin (${SIZE_MIB} MiB / ${SIZE_BYTES} bytes)"
done

echo "==> 2. Running Release performance benchmarks (fyre-gpui --bench)..."
"$SHOWCASE_BIN" --bench

echo "==> 3. Running Release 16-route & starter headless verification..."
"$SHOWCASE_BIN" --check
"$STARTER_BIN" --check

echo "==> 4. Privacy Isolation Audit (cargo tree + dynamic library check)..."
for pkg in fyre-gpui fyre-showcase-kit fyre-showcase-app; do
  TREE="$(cargo tree -p "$pkg")"
  for opt_in in fyre-location fyre-motion fyre-notifications; do
    if grep -q "$opt_in" <<< "$TREE"; then
      echo "ERROR: Privacy violation — $pkg depends on opt-in Layer-3 crate $opt_in!" >&2
      exit 1
    fi
  done
  echo "    [PASS] cargo tree -p $pkg: 0 opt-in Layer-3 privacy crates"
done

if command -v otool >/dev/null 2>&1; then
  for bin in "$SHOWCASE_BIN" "$STARTER_BIN"; do
    LIBS="$(otool -L "$bin")"
    for forbidden in CoreLocation CoreMotion UserNotifications AVFoundation Contacts Photos; do
      if grep -q "$forbidden" <<< "$LIBS"; then
        echo "ERROR: Privacy violation — $bin links forbidden OS framework $forbidden!" >&2
        exit 1
      fi
    done
    echo "    [PASS] otool -L $(basename "$bin"): 0 forbidden OS privacy frameworks"
  done
fi

echo "==> 5. Release DEBUG / DevTools Symbol Strip Audit (nm)..."
if command -v nm >/dev/null 2>&1; then
  for bin in "$SHOWCASE_BIN" "$STARTER_BIN"; do
    SYMS="$(nm -gU "$bin" 2>/dev/null || nm "$bin" 2>/dev/null || true)"
    for dbg_sym in FyreDiagnosticsOverlay FyreNodeHighlightOverlay DevToolsServer devtools_guard; do
      if grep -q "$dbg_sym" <<< "$SYMS"; then
        echo "ERROR: Debug-only symbol '$dbg_sym' leaked into Release binary $bin!" >&2
        exit 1
      fi
    done
    echo "    [PASS] nm $(basename "$bin"): 0 debug-only DevTools / overlay symbols"
  done
fi

echo "==> ALL RELEASE BENCHMARK, PRIVACY, AND DEBUG-SYMBOL AUDITS PASSED!"
