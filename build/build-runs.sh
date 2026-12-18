#!/bin/sh
# Собирает самодостаточный установщик Belka: belka.run — обычный sh-скрипт
# с приклеенным tar.gz.
#
#   BIN=/путь/к/бинарникам SRC=/путь/к/исходникам sh build-runs.sh dist
#
# В BIN нужны два файла для aarch64: belka и tlswrap.
# Belka поднимает HTTPS своим tlswrap на 8443.
set -eu

HERE=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
SRC="${SRC:-$(dirname "$HERE")}"
BIN="${BIN:-$HERE/bin}"
OUT="${1:-$HERE/dist}"

BELKA="$SRC/belka-0.1.0"

for bin in belka tlswrap; do
	[ -f "$BIN/$bin" ] || { echo "нет бинарника $BIN/$bin для aarch64" >&2; exit 1; }
done

STAGE=$(mktemp -d)
trap 'rm -rf "$STAGE"' EXIT INT TERM
mkdir -p "$OUT" "$STAGE/belka"

# ── Belka ──
cp "$BIN/belka" "$BIN/tlswrap" "$STAGE/belka/"
# APK Android-клиента обязателен для .run: без него самообновление не работает.
if [ ! -s "$BIN/belka.apk" ] && [ "${ALLOW_NO_APK:-0}" != 1 ]; then
    echo "Нет $BIN/belka.apk — .run без него не собирается (ALLOW_NO_APK=1 чтобы разрешить)" >&2
    exit 1
fi
[ -f "$BIN/belka.apk" ] && cp "$BIN/belka.apk" "$STAGE/belka/"
[ -f "$BIN/android-latest.json" ] && cp "$BIN/android-latest.json" "$STAGE/belka/"
cp "$BELKA/openwrt/install-belka.sh" "$STAGE/belka/install.sh"
VER=$(sed -n 's/^const SERVER_VERSION: &str = "\([^"]*\)";/\1/p' "$BELKA/src/main.rs" | head -1)
[ -n "$VER" ] && printf '%s' "$VER" > "$STAGE/belka/version.txt"
cp "$BELKA/openwrt/updater.sh" "$STAGE/belka/"
cp "$HERE/openwrt-tls.sh" "$STAGE/belka/"
cp "$BELKA/openwrt/belka.init" "$BELKA/openwrt/belka.config" "$STAGE/belka/"
chmod 755 "$STAGE/belka/belka" "$STAGE/belka/tlswrap"

pack() {
	dir=$1
	name=$2
	tar --owner=0 --group=0 -cf - -C "$STAGE/$dir" . | gzip -9 -n > "$STAGE/payload.tar.gz"
	cat > "$OUT/$name" <<'STUB'
#!/bin/sh
# Самораспаковывающийся установщик для OpenWrt ARM64.
# Проверка без установки: sh ЭТОТ_ФАЙЛ --check
set -eu
case "${1:-}" in ''|--check|--clean) ;; *) echo "Usage: sh $0 [--check|--clean]" >&2; exit 2 ;; esac
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT INT TERM
line=$(awk '/^__PAYLOAD__$/{print NR + 1; exit}' "$0")
[ -n "$line" ] || { echo "архив .run не найден" >&2; exit 1; }
tail -n "+$line" "$0" > "$tmp/payload.tar.gz"
tar -xzf "$tmp/payload.tar.gz" -C "$tmp"
if [ "${1:-}" = --check ]; then
	find "$tmp" -type f ! -name payload.tar.gz | sed "s,^$tmp/,," | sort
	exit 0
fi
sh "$tmp/install.sh" "$@"
exit 0
__PAYLOAD__
STUB
	cat "$STAGE/payload.tar.gz" >> "$OUT/$name"
	chmod 755 "$OUT/$name"
}

pack belka "belka-0.1.0-openwrt-arm64.run"

echo "собрано в $OUT:"
ls -l "$OUT"/*.run | awk '{print "  " $5 " байт  " $9}'
