#!/bin/sh
# Установщик norka для OpenWrt.
#
# Обновляет Norka по HTTP/8080 (доступ только из Ygg-сети),
# сохраняя медиатеку и настройки. HTTPS-обёртки больше нет.

set -e

PREFIX="${PREFIX:-}"
SBIN="$PREFIX/usr/sbin"
INITD="$PREFIX/etc/init.d"
CFGD="$PREFIX/etc/config"
DATAD="$PREFIX/etc/norka/data"
HERE=$(cd "$(dirname "$0")" && pwd)

say() { printf '%s\n' "$*"; }

case "$(uname -m)" in
	aarch64|arm64) ;;
	*)
		say "ошибка: этот .run собран для OpenWrt ARM64, устройство сообщает $(uname -m)"
		exit 1
		;;
esac
if [ -z "$PREFIX" ] && { [ "$(id -u)" != 0 ] || [ ! -f /etc/rc.common ] || ! command -v uci >/dev/null; }; then
	say 'Запустите установщик от root на OpenWrt.'
	exit 1
fi

BIN="$HERE/norka"

if [ ! -f "$BIN" ]; then
	say "ошибка: в пакете нет бинаря Norka для OpenWrt ARM64"
	exit 1
fi

if [ -z "$PREFIX" ]; then
	command -v ffprobe >/dev/null 2>&1 || say "предупреждение: ffprobe отсутствует — для MKV дорожки разбираются нативно, для MP4 нужен ffprobe"
	command -v ffmpeg >/dev/null 2>&1 || say "предупреждение: ffmpeg отсутствует — MKV-remux пропущен, субтитры и озвучки разбираются нативно"
fi

say "==> установка"
mkdir -p "$SBIN" "$INITD" "$CFGD" "$DATAD"
cp "$BIN" "$SBIN/.norka.new"
chmod 755 "$SBIN/.norka.new"
if [ -z "$PREFIX" ] && [ -x "$INITD/norka" ]; then
	"$INITD/norka" stop
fi
# Оборвавшаяся установка не должна оставлять службу выключенной.
trap 'rc=$?; if [ $rc -ne 0 ] && [ -z "$PREFIX" ] && [ -x "$INITD/norka" ]; then "$INITD/norka" start >/dev/null 2>&1 || true; fi; exit $rc' EXIT
# Бэкап настроек перед заменой: settings.json/titles.json установщик не
# перезаписывает, но копия на случай ручной правки и сбоя диска не лишняя.
if [ -z "$PREFIX" ] && [ -d "$DATAD" ]; then
	mkdir -p "$DATAD/backups"
	stamp="$(date +%Y%m%d%H%M%S 2>/dev/null || echo manual)"
	for f in settings.json titles.json; do
		[ -f "$DATAD/$f" ] && cp "$DATAD/$f" "$DATAD/backups/$f-$stamp.bak" 2>/dev/null || true
	done
	ls -t "$DATAD/backups/"*.bak 2>/dev/null | tail -n +7 | while read -r old; do rm -f "$old"; done
fi
mv -f "$SBIN/.norka.new" "$SBIN/norka"
# HTTPS-обёртка больше не нужна: Norka работает напрямую по HTTP/8080
# (доступ — только из Ygg-сети по firewall-правилу ниже).
rm -f "$SBIN/norka-tlswrap"

cp -f "$HERE/norka.init" "$INITD/norka"
chmod 755 "$INITD/norka"

# Конфиг перезаписываем только если его нет, чтобы сохранить чужие параметры.
if [ ! -f "$CFGD/norka" ]; then
	cp -f "$HERE/norka.config" "$CFGD/norka"
	chmod 600 "$CFGD/norka"
	say "==> конфиг создан: $CFGD/norka"
else
	say "==> конфиг уже есть, оставляю как был"
fi

# Любое USB-хранилище по договорённости живёт в /mnt/flash (монтирует
# usb-flash.sh из build/). Если там уже что-то смонтировано, а корень в UCI
# указывает в другое место, — приводим его к /mnt/flash, иначе после
# перемонтирования флешки Norka смотрела бы в пустоту.
if [ -z "$PREFIX" ] && awk '$2 == "/mnt/flash" { found=1 } END { exit !found }' /proc/mounts 2>/dev/null; then
	cur_root="$(uci -q get norka.main.root || echo '')"
	if [ "$cur_root" != '/mnt/flash' ]; then
		uci set norka.main.root='/mnt/flash'
		uci commit norka
		say "==> корень медиатеки: $cur_root -> /mnt/flash"
	fi
fi

[ -f "$DATAD/settings.json" ] || printf '{}\n' > "$DATAD/settings.json"

if [ -z "$PREFIX" ]; then
	http_port="$(uci -q get norka.main.addr || echo ':8080')"
	http_port="${http_port##*:}"
	case "$http_port" in ''|*[!0-9]*) say 'Некорректный HTTP-порт в UCI Norka.'; exit 1 ;; esac
	# Старое HTTPS-правило и правило открытого 8080 наружу больше не нужны:
	# порт открывается только из firewall-зоны Yggdrasil.
	if uci -q get firewall.norka_ygg_https >/dev/null 2>&1; then
		uci -q delete firewall.norka_ygg_https
	fi
	ygg_zone="$(openwrt_ygg_zone 2>/dev/null || true)"
	# openwrt_ygg_zone лежит в общем хелпере установщиков; если его нет —
	# берём зону с интерфейсом yggdrasil напрямую.
	if [ -z "$ygg_zone" ]; then
		for zone in $(uci show firewall 2>/dev/null | grep -o 'network[0-9]*' | sort -u); do
			dev="$(uci -q get firewall.$zone.network || true)"
			case "$dev" in *ygg*) ygg_zone="$zone" ;; esac
		done
	fi
	if [ -n "$ygg_zone" ]; then
		uci set firewall.norka_ygg_http='rule'
		uci set firewall.norka_ygg_http.name='Allow-Norka-Ygg-HTTP'
		uci set firewall.norka_ygg_http.src="$ygg_zone"
		uci set firewall.norka_ygg_http.proto='tcp'
		uci set firewall.norka_ygg_http.dest_port="$http_port"
		uci set firewall.norka_ygg_http.target='ACCEPT'
		uci commit firewall
		/etc/init.d/firewall reload 2>/dev/null || true
		say "==> разрешён TCP/$http_port из firewall-зоны $ygg_zone"
	else
		say "предупреждение: зона firewall ygg не найдена; откройте TCP/$http_port вручную только для Ygg-сети"
	fi
fi

[ -z "$PREFIX" ] || exit 0

say "==> запуск"
"$INITD/norka" enable
"$INITD/norka" start

say ""
say "готово. откройте http://<адрес-роутера>:$http_port (только из Ygg-сети)"
