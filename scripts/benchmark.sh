#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

echo "==> [1/5] Building Release workspace & fyre_starter with 0 warnings (-D warnings)..."
RUSTFLAGS="-D warnings" cargo build --release --workspace --lib --bins --examples

SHOWCASE_BIN="$ROOT_DIR/target/release/fyre-gtk-showcase"
STARTER_BIN="$ROOT_DIR/target/release/examples/fyre_starter"

for bin in "$SHOWCASE_BIN" "$STARTER_BIN"; do
  if [[ ! -x "$bin" ]]; then
    echo "ERROR: Missing Release binary at $bin" >&2
    exit 1
  fi
done

SIZE_BYTES=$(wc -c < "$SHOWCASE_BIN" | tr -d ' ')
SIZE_KB=$((SIZE_BYTES / 1024))
echo "==> Release showcase binary: $SHOWCASE_BIN (${SIZE_KB} KiB / ${SIZE_BYTES} bytes)"

echo "==> [2/5] Running Release performance benchmark suite..."
"$SHOWCASE_BIN" --bench

echo "==> [3/5] Running Release 16-route zero-diagnostic headless check..."
"$SHOWCASE_BIN" --check

echo "==> [4/5] Running Privacy Isolation Audit (cargo tree + dynamic linker check)..."
for pkg in fyre-gtk fyre-showcase-kit fyre-showcase-app; do
  if cargo tree -p "$pkg" | grep -E 'fyre-location|fyre-motion|fyre-notifications' >/dev/null; then
    echo "ERROR: Privacy Isolation violation — $pkg depends on a Layer-3 privacy crate!" >&2
    exit 1
  fi
done
echo "  [PASS] cargo tree confirms fyre-gtk, fyre-showcase-kit, and fyre-showcase-app have ZERO Layer-3 privacy deps."

if command -v otool >/dev/null 2>&1; then
  for bin in "$SHOWCASE_BIN" "$STARTER_BIN"; do
    if otool -L "$bin" | grep -iE 'CoreLocation|CoreMotion|UserNotifications|AVFoundation|Contacts|Photos|geoclue|libnotify' >/dev/null; then
      echo "ERROR: Privacy Isolation violation in otool -L for $bin!" >&2
      exit 1
    fi
  done
  echo "  [PASS] otool -L confirms ZERO privacy framework linkage in showcase & fyre_starter Release binaries."
elif command -v ldd >/dev/null 2>&1; then
  for bin in "$SHOWCASE_BIN" "$STARTER_BIN"; do
    if ldd "$bin" | grep -iE 'geoclue|libnotify|Qt6Positioning|Qt6Sensors' >/dev/null; then
      echo "ERROR: Privacy Isolation violation in ldd for $bin!" >&2
      exit 1
    fi
  done
  echo "  [PASS] ldd confirms ZERO privacy library linkage in showcase & fyre_starter Release binaries."
fi

echo "==> [5/5] Running Release Debug-Overlay / DevTools Symbol Strip Audit (nm)..."
for bin in "$SHOWCASE_BIN" "$STARTER_BIN"; do
  if nm "$bin" 2>/dev/null | grep -E 'FyreDevToolsServer|FyreDiagnosticsOverlay|FyreNodeHighlightOverlay|DevToolsSecurityGuard|devtools_guard' >/dev/null; then
    echo "ERROR: Debug-only DevTools/Overlay symbols leaked into Release binary $bin!" >&2
    exit 1
  fi
done
echo "  [PASS] nm confirms ZERO FyreDevToolsServer / FyreDiagnosticsOverlay / FyreNodeHighlightOverlay / DevToolsSecurityGuard symbols in Release binaries."

echo "==> ALL Release build, performance, 16-route, privacy, and symbol-strip gates PASSED!"
