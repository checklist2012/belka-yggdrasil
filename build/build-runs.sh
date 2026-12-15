#!/bin/sh
# Собирает два самодостаточных установщика: belka.run и norka.run.
# Каждый — обычный sh-скрипт с приклеенным tar.gz.
#
#   BIN=/путь/к/бинарникам SRC=/путь/к/исходникам sh build-runs.sh dist
#
# В BIN нужны три файла для aarch64: belka, norka, tlswrap.
# Belka поднимает HTTPS своим tlswrap; Norka работает по HTTP/8080 напрямую.
# и не читают настройки друг друга.
set -eu

HERE=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
SRC="${SRC:-$(dirname "$HERE")}"
BIN="${BIN:-$HERE/bin}"
OUT="${1:-$HERE/dist}"

BELKA="$SRC/belka-0.1.0"
NORKA=$(ls -d "$SRC"/norka-9.* 2>/dev/null | sort -V | tail -1)
[ -n "$NORKA" ] || { echo "не найден каталог norka-9.* в $SRC" >&2; exit 1; }
NORKA_VERSION=$(cat "$NORKA/VERSION" 2>/dev/null || basename "$NORKA" | sed 's/^norka-//')

for bin in belka norka tlswrap; do
	[ -f "$BIN/$bin" ] || { echo "нет бинарника $BIN/$bin для aarch64" >&2; exit 1; }
done

STAGE=$(mktemp -d)
trap 'rm -rf "$STAGE"' EXIT INT TERM
mkdir -p "$OUT" "$STAGE/belka" "$STAGE/norka"

# ── Belka ──
cp "$BIN/belka" "$BIN/tlswrap" "$STAGE/belka/"
# APK Android-клиента для самообновления (необязательно): сервер роутера
# отдаёт его из /mnt/flash/belka.apk, установщик кладёт туда же при установке.
[ -f "$BIN/belka.apk" ] && cp "$BIN/belka.apk" "$STAGE/belka/"
[ -f "$BIN/android-latest.json" ] && cp "$BIN/android-latest.json" "$STAGE/belka/"
cp "$BELKA/openwrt/install-belka.sh" "$STAGE/belka/install.sh"
cp "$HERE/openwrt-tls.sh" "$STAGE/belka/"
cp "$BELKA/openwrt/belka.init" "$BELKA/openwrt/belka.config" "$STAGE/belka/"
chmod 755 "$STAGE/belka/belka" "$STAGE/belka/tlswrap"

# ── Norka ──
cp "$BIN/norka" "$STAGE/norka/"
cp "$NORKA/install.sh" "$NORKA/norka.init" "$NORKA/norka.config" "$STAGE/norka/"
chmod 755 "$STAGE/norka/norka"

pack() {
	dir=$1
	name=$2
	tar --owner=0 --group=0 -czf "$STAGE/payload.tar.gz" -C "$STAGE/$dir" .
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
pack norka "norka-$NORKA_VERSION-openwrt-arm64.run"

echo "собрано в $OUT:"
ls -l "$OUT"/*.run | awk '{print "  " $5 " байт  " $9}'
