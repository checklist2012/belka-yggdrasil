#!/bin/sh
# Сборка статического бинаря norka для OpenWrt ARM64 (musl).
# tlswrap больше не собирается здесь: он живёт отдельным Rust-крейтом в ../tlswrap
# и его кладёт в dist либо build/build.sh, либо переменная TLSWRAP_BIN.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
TARGET="${RUST_TARGET:-aarch64-unknown-linux-musl}"

cd "$ROOT"
if [ "$TARGET" = "aarch64-unknown-linux-musl" ]; then
	CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER="$ROOT/scripts/aarch64-linker.sh" \
		cargo build --release --target "$TARGET"
else
	cargo build --release --target "$TARGET"
fi
BIN="$ROOT/target/$TARGET/release/norka"
if [ ! -f "$BIN" ]; then
	echo "Не найден бинарь сборки: $BIN" >&2
	exit 1
fi

mkdir -p "$ROOT/dist"
cp "$BIN" "$ROOT/dist/norka"
chmod 755 "$ROOT/dist/norka"

# Готовый tlswrap: сначала переменная, потом общий крейт рядом с проектами.
if [ -n "${TLSWRAP_BIN:-}" ] && [ -f "$TLSWRAP_BIN" ]; then
	cp "$TLSWRAP_BIN" "$ROOT/dist/tlswrap"
	chmod 755 "$ROOT/dist/tlswrap"
elif [ -f "$ROOT/../tlswrap/target/$TARGET/release/tlswrap" ]; then
	cp "$ROOT/../tlswrap/target/$TARGET/release/tlswrap" "$ROOT/dist/tlswrap"
	chmod 755 "$ROOT/dist/tlswrap"
else
	echo "tlswrap не найден: соберите ../tlswrap или задайте TLSWRAP_BIN" >&2
fi

echo "Готово: $ROOT/dist/norka ${TLSWRAP_BIN:-$ROOT/dist/tlswrap}"
