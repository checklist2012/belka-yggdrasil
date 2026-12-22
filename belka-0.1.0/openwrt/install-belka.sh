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

umask 077
mkdir -p "$SBIN" "$PREFIX/etc/init.d" "$PREFIX/etc/config"

# Одноразовый код первого администратора: без него пустая база не отдаст
# админку случайному первому зарегистрировавшемуся.
if [ -z "$PREFIX" ] && [ ! -r /etc/belka/bootstrap-code ]; then
	mkdir -p /etc/belka
	if command -v openssl >/dev/null 2>&1; then
		bootstrap_code="$(openssl rand -hex 24)"
	else
		bootstrap_code="$(head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n')"
	fi
	printf '%s' "$bootstrap_code" > /etc/belka/bootstrap-code
	chmod 600 /etc/belka/bootstrap-code
	echo "==> first-administrator code: /etc/belka/bootstrap-code"
fi

stage_tls belka

cp "$HERE/belka" "$SBIN/.belka.new"
cp "$HERE/tlswrap" "$SBIN/.belka-tlswrap.new"
chmod 755 "$SBIN/.belka.new" "$SBIN/.belka-tlswrap.new"
prev_bin="$SBIN/.belka.prev"
prev_tls="$SBIN/.belka-tlswrap.prev"
db_backup=""
db_snapshot=""
data_dir=""
replacing=0
restart_previous=0
rollback_dir=""

rollback() {
	rc=$?
	trap - EXIT INT TERM
	if [ "$rc" -ne 0 ] && [ -n "$rollback_dir" ]; then
		set +e
		if [ "$replacing" = 1 ]; then
			[ ! -x "$INIT" ] || "$INIT" stop >/dev/null 2>&1
			if [ -f "$prev_bin" ]; then mv -f "$prev_bin" "$SBIN/belka"; else rm -f "$SBIN/belka"; fi
			if [ -f "$prev_tls" ]; then mv -f "$prev_tls" "$SBIN/belka-tlswrap"; else rm -f "$SBIN/belka-tlswrap"; fi
			for path in /etc/init.d/belka /etc/config/belka /etc/belka/version \
				/etc/belka/tls/ca.crt /etc/belka/tls/ca.der /etc/belka/tls/ca.mobileconfig \
				/etc/belka/tls/server.crt /etc/belka/tls/server.key /usr/libexec/belka-updater.sh; do
				if [ -f "$rollback_dir$path" ]; then
					cp -p "$rollback_dir$path" "$path"
				else
					rm -f "$path"
				fi
			done
			if [ -n "$db_backup" ]; then
				if cp -p "$db_backup" "$data_dir/belka.db.restore" &&
					rm -f "$data_dir/belka.db-wal" "$data_dir/belka.db-shm" &&
					mv -f "$data_dir/belka.db.restore" "$data_dir/belka.db"; then
					echo "Belka: предыдущая база восстановлена" >&2
				else
					echo "Belka: не удалось восстановить БД; сохранена копия $db_backup" >&2
					restart_previous=0
				fi
			fi
		fi
		if [ "$restart_previous" = 1 ]; then "$INIT" start >/dev/null 2>&1; fi
	fi
	[ -z "$TLS_STAGE" ] || discard_tls_stage || true
	[ -z "$db_snapshot" ] || rm -f "$db_snapshot"
	[ -z "$rollback_dir" ] || rm -rf "$rollback_dir"
	rm -f "$prev_bin" "$prev_tls" "$SBIN/.belka.new" "$SBIN/.belka-tlswrap.new" 2>/dev/null || true
	exit "$rc"
}
trap rollback EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

if [ -z "$PREFIX" ]; then
	rollback_dir=$(mktemp -d)
	if [ -x "$SBIN/belka" ]; then cp -p "$SBIN/belka" "$prev_bin"; fi
	if [ -x "$SBIN/belka-tlswrap" ]; then cp -p "$SBIN/belka-tlswrap" "$prev_tls"; fi
	for path in /etc/init.d/belka /etc/config/belka /etc/belka/version \
		/etc/belka/tls/ca.crt /etc/belka/tls/ca.der /etc/belka/tls/ca.mobileconfig \
		/etc/belka/tls/server.crt /etc/belka/tls/server.key /usr/libexec/belka-updater.sh; do
		[ -f "$path" ] || continue
		mkdir -p "$rollback_dir$(dirname "$path")"
		cp -p "$path" "$rollback_dir$path"
	done
	if [ -x "$INIT" ]; then
		if "$INIT" running >/dev/null 2>&1; then restart_previous=1; fi
		"$INIT" stop
	fi
	data_dir="$(uci -q get belka.main.data 2>/dev/null || echo /etc/belka/data)"
	if [ -f "$data_dir/belka.db" ]; then
		mkdir -p "$data_dir/backups"
		stamp="$(date +%Y%m%d%H%M%S)-$$"
		db_backup="$data_dir/backups/belka-$stamp.db"
		db_snapshot="$db_backup.tmp"
		"$SBIN/.belka.new" --backup-db "$data_dir/belka.db" "$db_snapshot"
		mv -f "$db_snapshot" "$db_backup"
	fi
fi
replacing=1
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
else
	ver=$(grep -o '"versionName"[[:space:]]*:[[:space:]]*"[^"]*"' "$HERE/android-latest.json" 2>/dev/null | head -1 | cut -d'"' -f4 || true)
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

if [ -n "$PREFIX" ]; then
	if [ -n "$ver" ]; then
		mkdir -p "$PREFIX/etc/belka"
		printf 'v%s' "$ver" > "$PREFIX/etc/belka/version"
	fi
	exit 0
fi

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
"$INIT" start
backend_port="$(uci -q get belka.main.backend_port || echo '18081')"
backend_ready() {
	url="http://127.0.0.1:$backend_port/stats"
	if command -v curl >/dev/null 2>&1; then
		curl -fsS --max-time 2 "$url" >/dev/null 2>&1
	else
		wget -q -T 2 -O /dev/null "$url"
	fi
}
ready=0
for attempt in 1 2 3 4 5 6 7 8 9 10; do
	if "$INIT" running >/dev/null 2>&1 && backend_ready; then
		ready=1
		break
	fi
	sleep 1
done
if [ "$ready" != 1 ]; then
	echo "Belka: служба не запустилась после установки" >&2
	exit 1
fi
# Android APK для самообновления: сервер отдаёт его из /mnt/flash/belka.apk.
if [ -f "$HERE/belka.apk" ]; then
	if [ -d /mnt/flash ] && [ -w /mnt/flash ]; then
		# Убираем только следы Belka, не трогая чужие .apk/.run/version.txt на флешке.
		rm -f /mnt/flash/belka.apk /mnt/flash/android-latest.json /mnt/flash/belka-version.txt
		rm -f /mnt/flash/belka-*.apk /mnt/flash/belka-*.run /mnt/flash/belka-*.new 2>/dev/null || true
		rm -rf /mnt/flash/belka-update* 2>/dev/null || true
		cp "$HERE/belka.apk" /mnt/flash/belka.apk
		[ -f "$HERE/android-latest.json" ] && cp "$HERE/android-latest.json" /mnt/flash/android-latest.json
		echo "Android APK for updates: /mnt/flash/belka.apk"
	else
		echo "Android APK from the package: put belka.apk manually into /mnt/flash/ — the server will hand it to clients for updates."
	fi
fi
if [ -n "$ver" ]; then
	printf 'v%s' "$ver" > /etc/belka/version.tmp
	mv -f /etc/belka/version.tmp /etc/belka/version
fi
if [ -n "$db_backup" ]; then
	ls -t "$data_dir/backups/belka-"*.db | tail -n +4 | while read -r old; do rm -f "$old" || true; done
fi
echo "Belka: HTTPS TCP/$https_port; HTTP TCP/$http_port redirects to HTTPS."
echo 'Copy /etc/belka/tls/ca.crt from the router and trust it on your devices: then the browser padlock turns green instead of the red shield. This is optional — Belka works without it too.'
