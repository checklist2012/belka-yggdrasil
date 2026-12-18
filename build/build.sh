#!/bin/sh
# Сборка установщика Belka для OpenWrt ARM64 из этого репозитория.
#
#   sh build/build.sh [каталог-результат]   # по умолчанию build/dist
#
# Что нужно на машине сборки: sh, curl (для zig, если его нет), Rust (cargo).
# Zig скачивается сам в кэш, кросс-тулчейны генерируются скриптом —
# ничего ставить руками не надо.
#
# APK Android-клиента попадает в каталог данных сервера (`updates/belka.apk`),
# а при наличии подключённой флешки дополнительно копируется в `/mnt/flash`.
# Порядок поиска:
#   $BELKA_APK_FILE, потом build/belka-bin/belka.apk, потом $BELKA_APK_URL.
# Нет APK — .run соберётся без него (установщик подскажет положить вручную).
set -eu

HERE=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
SRC=$(dirname "$HERE")
OUT="${1:-$HERE/dist}"
BIN="$HERE/belka-bin"
TARGET="${RUST_TARGET:-aarch64-unknown-linux-musl}"
CACHE="${BELKA_BUILD_CACHE:-$HOME/.cache/belka-build}"
WRAP="$CACHE/zig-wrappers"

mkdir -p "$BIN" "$OUT" "$WRAP"

# --- Zig: свой, из PATH или скачанный в кэш ---------------------------------
if [ -n "${ZIG_BIN:-}" ] && [ -x "$ZIG_BIN" ]; then
	:
elif command -v zig >/dev/null 2>&1; then
	ZIG_BIN=$(command -v zig)
else
	case "$(uname -m)" in
		x86_64) zig_arch=x86_64 ;;
		aarch64|arm64) zig_arch=aarch64 ;;
		*) echo "Неподдерживаемая архитектура сборки: $(uname -m)" >&2; exit 1 ;;
	esac
	ZIG_DIR="$CACHE/zig-$zig_arch-linux-0.15.2"
	if [ ! -x "$ZIG_DIR/zig" ]; then
		echo "==> скачиваем zig 0.15.2 в $CACHE"
		mkdir -p "$CACHE/dl"
		curl -fsSL "https://ziglang.org/download/0.15.2/zig-$zig_arch-linux-0.15.2.tar.xz" \
			-o "$CACHE/dl/zig.tar.xz"
		tar -xJf "$CACHE/dl/zig.tar.xz" -C "$CACHE"
	fi
	ZIG_BIN="$ZIG_DIR/zig"
fi
export ZIG_BIN
echo "==> zig: $ZIG_BIN ($($ZIG_BIN version))"

# --- Обёртки cc/ld/ar поверх zig ---------------------------------------------
# Обёртки поверх zig (логика проверена локальными сборками):
# cc режет --target=...-unknown-linux-musl (cc-rs), ld фильтрует GCC-аргументы rustc
# и зовёт lld с нужной эмуляцией.
gen_wrappers() {
	for arch in "$@"; do
		case $arch in
			x86_64) emulation=elf_x86_64 ;;
			aarch64) emulation=aarch64elf ;;
		esac
		cat > "$WRAP/$arch-cc" <<EOF2
#!/bin/bash
args=()
skip=0
for a in "\$@"; do
  if [ "\$skip" = 1 ]; then skip=0; continue; fi
  case "\$a" in
    --target=*) ;;
    --target) skip=1 ;;
    *) args+=("\$a") ;;
  esac
done
exec "$ZIG_BIN" cc -target $arch-linux-musl "\${args[@]}"
EOF2
		cat > "$WRAP/$arch-ld" <<EOF2
#!/bin/bash
args=()
for arg in "\$@"; do
  case "\$arg" in
    -Wl,*) IFS=, read -ra forwarded <<< "\${arg#-Wl,}"; args+=("\${forwarded[@]}");;
    -nostartfiles|-nodefaultlibs|-no-pie|-m64|-fuse-ld=*) ;;
    -static-pie) args+=(-static -pie --no-dynamic-linker);;
    *) args+=("\$arg");;
  esac
done
exec "$ZIG_BIN" ld.lld -m $emulation "\${args[@]}"
EOF2
		chmod +x "$WRAP/$arch-cc" "$WRAP/$arch-ld"
	done
}
gen_wrappers aarch64 x86_64
printf '#!/bin/sh\nexec "%s" ar "$@"\n' "$ZIG_BIN" > "$WRAP/zig-ar"
chmod +x "$WRAP/zig-ar"
# Обёртка ld.lld поверх `zig ld.lld` (сам zig под именем ld.lld в 0.15.2
# не работает — только как подкоманда).
printf '#!/bin/sh\nexec "%s" ld.lld "$@"\n' "$ZIG_BIN" > "$WRAP/ld.lld"
chmod +x "$WRAP/ld.lld"
export PATH="$WRAP:$PATH"
export LLD="$WRAP/ld.lld"

export RUST_TARGET="$TARGET"
export CC_aarch64_unknown_linux_musl="${CC_aarch64_unknown_linux_musl:-$WRAP/aarch64-cc}"
export AR_aarch64_unknown_linux_musl="${AR_aarch64_unknown_linux_musl:-$WRAP/zig-ar}"
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER="${CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER:-$WRAP/aarch64-ld}"
# Явный RUSTC из rustup в кэше поддерживаем, если cargo в PATH не нашёлся.
if ! command -v cargo >/dev/null 2>&1 && [ -n "${RUSTC:-}" ] && [ -x "$RUSTC" ]; then
	export PATH="$(dirname "$RUSTC"):$PATH"
fi
command -v cargo >/dev/null 2>&1 || { echo "Нужен cargo (Rust). Поставь: https://rustup.rs" >&2; exit 1; }

echo "==> tlswrap"
(
	cd "$SRC/tlswrap"
	cargo build --release --target "$TARGET"
)
cp "$SRC/tlswrap/target/$TARGET/release/tlswrap" "$BIN/tlswrap"

echo "==> belka (Ygg-сборка: без совместного просмотра)"
# --no-default-features отключает фичу watch: на Ygg его нет ни в сервере,
# ни в веб-коде (см. README, раздел «Чем Ygg-сборка отличается»).
(
	cd "$SRC/belka-0.1.0"
	cargo build --release --target "$TARGET" --no-default-features
)
cp "$SRC/belka-0.1.0/target/$TARGET/release/belka" "$BIN/belka"

echo "==> Android APK для самообновления"
if [ -n "${BELKA_APK_FILE:-}" ] && [ -f "$BELKA_APK_FILE" ]; then
	cp "$BELKA_APK_FILE" "$BIN/belka.apk"
	if [ -f "$(dirname "$BELKA_APK_FILE")/android-latest.json" ]; then
		cp "$(dirname "$BELKA_APK_FILE")/android-latest.json" "$BIN/android-latest.json"
	fi
elif [ -f "$BIN/belka.apk" ]; then
	echo "    беру готовый $BIN/belka.apk"
elif [ -n "${BELKA_APK_URL:-}" ]; then
	# Рядом с APK ожидается android-latest.json с версией и sha256.
	curl -fsSL "$BELKA_APK_URL" -o "$BIN/belka.apk"
	curl -fsSL "$(dirname "$BELKA_APK_URL")/android-latest.json" -o "$BIN/android-latest.json" || true
else
	echo "    APK не найден (BELKA_APK_FILE / BELKA_APK_URL не заданы) — .run без него." >&2
fi
if [ -f "$BIN/belka.apk" ] && [ ! -f "$BIN/android-latest.json" ]; then
	# Сайдкар необязателен: сервер сам читает версию из манифеста APK.
	echo "    android-latest.json рядом нет — сервер определит версию из APK сам."
fi

chmod 755 "$BIN/belka" "$BIN/tlswrap"
BIN="$BIN" SRC="$SRC" sh "$HERE/build-runs.sh" "$OUT"
