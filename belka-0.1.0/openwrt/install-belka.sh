#!/bin/sh
set -eu

case "$(uname -m)" in
	aarch64|arm64) ;;
	*) echo "This Belka package is for OpenWrt ARM64." >&2; exit 1 ;;
esac

PREFIX="${PREFIX:-}"
if [ -z "$PREFIX" ] && { [ "$(id -u)" != 0 ] || [ ! -f /etc/rc.common ] || ! command -v uci >/dev/null; }; then
	echo "Run this installer as root on OpenWrt." >&2
	exit 1
fi

HERE="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
SBIN="$PREFIX/usr/sbin"
INIT="$PREFIX/etc/init.d/belka"
CONFIG="$PREFIX/etc/config/belka"
CLEAN="${1:-}"
. "$HERE/openwrt-tls.sh"
# Трап ставим до stage_tls: иначе ошибка выпуска сертификата оставляет
# временный каталог .tls.XXXXXX.
trap 'if [ -n "${TLS_STAGE:-}" ]; then discard_tls_stage || true; fi' EXIT

umask 077
mkdir -p "$SBIN" "$PREFIX/etc/init.d" "$PREFIX/etc/config"

stage_tls belka

cp "$HERE/belka" "$SBIN/.belka.new"
cp "$HERE/tlswrap" "$SBIN/.belka-tlswrap.new"
chmod 755 "$SBIN/.belka.new" "$SBIN/.belka-tlswrap.new"
if [ -z "$PREFIX" ] && [ -x "$INIT" ]; then "$INIT" stop; fi
# Если установка оборвётся после stop, служба не должна остаться выключенной.
trap 'rc=$?; if [ -n "${TLS_STAGE:-}" ]; then discard_tls_stage || true; fi; if [ $rc -ne 0 ] && [ -z "$PREFIX" ] && [ -x "$INIT" ]; then "$INIT" start >/dev/null 2>&1 || true; fi; exit $rc' EXIT
# Бэкап базы перед заменой бинарника: миграции на старте меняют схему,
# и при неудаче нужен откат. Храним три последние копии.
if [ -z "$PREFIX" ]; then
	data_dir="$(uci -q get belka.main.data 2>/dev/null || echo /etc/belka/data)"
	if [ -f "$data_dir/belka.db" ]; then
		mkdir -p "$data_dir/backups"
		stamp="$(date +%Y%m%d%H%M%S 2>/dev/null || echo manual)"
		cp "$data_dir/belka.db" "$data_dir/backups/belka-$stamp.db" 2>/dev/null || true
		ls -t "$data_dir/backups/belka-"*.db 2>/dev/null | tail -n +4 | while read -r old; do rm -f "$old"; done
	fi
fi
install_tls
mv -f "$SBIN/.belka.new" "$SBIN/belka"
mv -f "$SBIN/.belka-tlswrap.new" "$SBIN/belka-tlswrap"
if [ -f "$HERE/updater.sh" ]; then
	mkdir -p "$PREFIX/usr/libexec"
	cp "$HERE/updater.sh" "$PREFIX/usr/libexec/belka-updater.sh"
	chmod 755 "$PREFIX/usr/libexec/belka-updater.sh"
	if [ -z "$PREFIX" ] && command -v crond >/dev/null 2>&1; then
		touch /etc/crontabs/root
		grep -q 'belka-updater' /etc/crontabs/root || echo '17 4 * * * /usr/libexec/belka-updater.sh >/dev/null 2>&1' >> /etc/crontabs/root
	fi
fi
if [ -f "$HERE/version.txt" ]; then
	ver=$(cat "$HERE/version.txt")
	ver=${ver#v}
else
	ver=$(grep -o '"versionName"[[:space:]]*:[[:space:]]*"[^"]*"' "$HERE/android-latest.json" 2>/dev/null | head -1 | cut -d'"' -f4 || true)
fi
if [ -n "$ver" ]; then
	mkdir -p "$(dirname "$PREFIX/etc/belka/version")"
	printf 'v%s' "$ver" > "$PREFIX/etc/belka/version"
fi
cp "$HERE/belka.init" "$INIT"
chmod 755 "$INIT"
if [ ! -f "$CONFIG" ]; then cp "$HERE/belka.config" "$CONFIG"; fi
if [ "$CLEAN" = '--clean' ]; then
	rm -f "$SBIN/belka-tls"
	assets="$PREFIX/usr/share/belka/static"
	if [ -d "$assets" ] && [ ! -L "$assets" ] && [ ! -L "$PREFIX/usr/share/belka" ]; then
		for name in index.html style.css app.js console.js crypto.js ui.js; do
			rm -f "$assets/$name"
		done
		rmdir "$assets" "$PREFIX/usr/share/belka" 2>/dev/null || true
	fi
fi

if [ -n "$PREFIX" ]; then exit 0; fi

https_addr="$(uci -q get belka.main.https_addr || echo ':8443')"
https_port="${https_addr##*:}"
http_port="$(uci -q get belka.main.http_port || echo '8081')"
case "$https_port:$http_port" in
	:*|*:|*[!0-9:]*) echo 'Belka: invalid HTTPS or HTTP port in UCI.' >&2; exit 1 ;;
esac
ygg_zone="$(openwrt_ygg_zone)"
if [ -n "$ygg_zone" ]; then
	uci set firewall.belka_ygg_https='rule'
	uci set firewall.belka_ygg_https.name='Allow-Belka-Ygg-HTTPS'
	uci set firewall.belka_ygg_https.src="$ygg_zone"
	uci set firewall.belka_ygg_https.proto='tcp'
	uci set firewall.belka_ygg_https.dest_port="$https_port $http_port"
	uci set firewall.belka_ygg_https.target='ACCEPT'
	uci set firewall.belka_ygg_turn='rule'
	uci set firewall.belka_ygg_turn.name='Allow-Belka-Ygg-TURN'
	uci set firewall.belka_ygg_turn.src="$ygg_zone"
	uci set firewall.belka_ygg_turn.proto='udp'
	uci set firewall.belka_ygg_turn.dest_port='3478'
	uci set firewall.belka_ygg_turn.target='ACCEPT'
	uci commit firewall
	/etc/init.d/firewall reload
else
	echo 'Ygg firewall zone not found; firewall settings unchanged.'
fi

"$INIT" enable
# Убираем stale-APK, даже если в .run его нет: иначе сервер продолжает
# отдавать старую версию и спамит «новая версия доступна».
data_dir="$(uci -q get belka.main.data 2>/dev/null || echo /etc/belka/data)"
update_dir="$data_dir/updates"
rm -f "$update_dir/belka.apk" "$update_dir/android-latest.json" 2>/dev/null || true
if [ -f "$HERE/belka.apk" ]; then
	data_dir="$(uci -q get belka.main.data 2>/dev/null || echo /etc/belka/data)"
	update_dir="$data_dir/updates"
	mkdir -p "$update_dir"
	cp "$HERE/belka.apk" "$update_dir/.belka.apk.new"
	mv -f "$update_dir/.belka.apk.new" "$update_dir/belka.apk"
	if [ -f "$HERE/android-latest.json" ]; then
		cp "$HERE/android-latest.json" "$update_dir/.android-latest.json.new"
		mv -f "$update_dir/.android-latest.json.new" "$update_dir/android-latest.json"
	else
		rm -f "$update_dir/android-latest.json"
	fi
	echo "Android APK for updates installed: $update_dir/belka.apk"

	# Дополнительная копия на USB-флешку — только если она действительно
	# смонтирована; не оставляем apk в корневом overlay под пустой mountpoint.
	flash_device="$(awk '$2 == "/mnt/flash" { print $1; exit }' /proc/mounts)"
	if [ -n "$flash_device" ]; then
		if cp "$HERE/belka.apk" /mnt/flash/.belka.apk.new \
			&& mv -f /mnt/flash/.belka.apk.new /mnt/flash/belka.apk; then
			if [ -f "$HERE/android-latest.json" ]; then
				cp "$HERE/android-latest.json" /mnt/flash/.android-latest.json.new \
					&& mv -f /mnt/flash/.android-latest.json.new /mnt/flash/android-latest.json
			else
				rm -f /mnt/flash/android-latest.json
			fi
			echo "Android APK copied to USB flash: /mnt/flash/belka.apk"
		else
			rm -f /mnt/flash/.belka.apk.new
			echo "WARNING: USB flash is not writable; APK remains in $update_dir." >&2
		fi
	else
		echo "USB flash is not mounted; APK remains in $update_dir and is available for updates."
	fi
fi
"$INIT" start
echo "Belka: HTTPS TCP/$https_port; HTTP TCP/$http_port redirects to HTTPS."
echo 'Copy /etc/belka/tls/ca.crt from the router and trust it on your devices: then the browser padlock turns green instead of the red shield. This is optional — Belka works without it too.'
