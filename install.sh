#!/bin/sh
# Belka на голый OpenWrt-роутер одной командой (стиль Zapret-Manager):
#
#   curl -fsSL https://raw.githubusercontent.com/<checklist2012>/belka-yggdrasil/main/install.sh | sh
#
# Пакеты ставит сам (curl/ca-certificates, если есть apk/opkg), бинари
# статические (musl) — больше от роутера ничего не нужно.
#
# Настройка без правок файла: BELKA_REPO=owner/belka-yggdrasil,
# BELKA_RELEASE=v1.2.3 (по умолчанию latest).
set -eu

# Владелец репозитория: замени checklist2012 на свой GitHub-аккаунт при первом запуске.
BELKA_REPO="${BELKA_REPO:-checklist2012/belka-yggdrasil}"
BELKA_RELEASE="${BELKA_RELEASE:-latest}"
BELKA_RUN=belka-0.1.0-openwrt-arm64.run

fail() { echo "Ошибка: $*" >&2; exit 1; }
have() { command -v "$1" >/dev/null 2>&1; }

[ "$(id -u)" = 0 ] || fail "Запусти от root."
[ -f /etc/openwrt_release ] || fail "Это не OpenWrt: /etc/openwrt_release не найден."
case "$(uname -m)" in
	aarch64|arm64) ;;
	*) fail "Нужен ARM64-роутер, у тебя: $(uname -m)" ;;
esac

# --- Пакеты: только то, без чего не скачать релиз ----------------------------
install_pkgs() {
	if have apk; then apk add --no-cache "$@"
	elif have opkg; then opkg update && opkg install "$@"; fi
}
if ! have curl && ! have wget; then
	install_pkgs curl ca-certificates || true
fi
have curl || have wget || fail "Нет ни curl, ни wget. Поставь: apk add curl ca-certificates"
if ! have openssl; then install_pkgs openssl-util || true; fi
have openssl || fail "Для проверки пакета требуется openssl-util."
if have apk; then apk list --installed 2>/dev/null | grep -q ca-certificates || install_pkgs ca-certificates || true
elif have opkg; then opkg list-installed 2>/dev/null | grep -q ca-certificates || install_pkgs ca-certificates || true; fi

fetch() { # fetch URL DEST
	if have curl; then curl -fsSL "$1" -o "$2"; else wget -O "$2" "$1"; fi
}

here=$(CDPATH= cd -- "$(dirname -- "$0")" 2>/dev/null && pwd || echo .)
work_parent="${BELKA_DIR:-/tmp}"
mkdir -p "$work_parent"
WORK=$(mktemp -d "$work_parent/belka-install.XXXXXX")
trap 'rm -rf "$WORK"' EXIT


# --- Yggdrasil: если не настроен, ставим сами (пакет + интерфейс + пиры) -----
ensure_ygg() {
	if uci -q get network.ygg0.proto 2>/dev/null | grep -q yggdrasil; then
		echo "==> Yggdrasil уже настроен (интерфейс ygg0) — не трогаю."
		if ip link show ygg0 >/dev/null 2>&1; then return 0; fi
		ifup ygg0 2>/dev/null || true
		return 0
	fi
	echo "==> Yggdrasil не настроен — ставлю с нуля"
	if ! have timeout; then install_pkgs coreutils-timeout; fi
	if ! have jsonfilter; then install_pkgs jsonfilter; fi
	have timeout && have jsonfilter || fail "Missing peer supervisor dependencies."
	install_pkgs yggdrasil || true
	have yggdrasil || fail "Пакет yggdrasil не поставился (apk/opkg add yggdrasil). Поставь руками и запусти скрипт снова."
	priv=""
	if have openssl; then priv=$(openssl rand -hex 32); fi
	[ -n "$priv" ] || priv=$(head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \n')
	[ -n "$priv" ] || fail "Не удалось сгенерировать ключ ноды."
	uci set network.ygg0='interface'
	uci set network.ygg0.proto='yggdrasil'
	uci set network.ygg0.private_key="$priv"
	uci set network.ygg0.mtu='65535'
	uci set network.ygg0.node_info_privacy='1'
	uci set network.ygg0.auto='1'
	uci commit network
	# Same seven-peer pool as Belka clients. Only two registered at boot.
	peer_list='tls://kursk.cleverfox.org:15015?sni=vk.ru tls://box.paulll.cc:13338?sni=vk.ru'
	i=1
	for peer in $peer_list; do
		name=$(printf 'yggpeer%02d' "$i")
		uci set "network.$name"='yggdrasil_ygg0_peer'
		uci set "network.$name.address=$peer"
		i=$((i + 1))
	done
	cat > /etc/ygg-russia.peers <<'BELKA_PEERS'
tls://kursk.cleverfox.org:15015?sni=vk.ru
tls://box.paulll.cc:13338?sni=vk.ru
tls://yg-ovb.magicum.net:32333?sni=vk.ru
tls://ke46138.ddns.net:12345?sni=vk.ru
tls://wwire.su:2231?sni=vk.ru
tls://ygg.med-dev-systems.ru:6221?sni=vk.ru
tls://ygg-ru.lskd.pw:30042?sni=vk.ru
BELKA_PEERS
	cat > /usr/bin/ygg-russia <<'BELKA_WORKER'
#!/bin/sh
set -u
SOCK=/tmp/yggdrasil/ygg0.sock
PEERS=/etc/ygg-russia.peers
STATE=/tmp/ygg-russia
mkdir -p "$STATE"
mkdir "$STATE/lock" 2>/dev/null || exit 1
trap 'rmdir "$STATE/lock" 2>/dev/null || true' EXIT
trap 'exit 0' INT TERM
ctl() { timeout 4 yggdrasilctl -endpoint="unix://$SOCK" -json "$@" 2>/dev/null; }
monotonic() { awk '{print int($1)}' /proc/uptime; }
# The next available candidate after the last choice, no automatic failback.
cursor=1
socket_failures=0
while :; do
    sleep 3
    json=$(ctl getPeers) || {
        socket_failures=$((socket_failures+1))
        if [ "$socket_failures" -eq 1 ]; then logger -t ygg-russia "Admin unavailable; no peers changed"; fi
        continue
    }
    socket_failures=0
    jsonfilter -s "$json" -e '@.peers' >/dev/null 2>&1 || continue
    now=$(monotonic)
    count=0
    i=0
    : > "$STATE/present"
    while remote=$(jsonfilter -s "$json" -e "@.peers[$i].remote" 2>/dev/null) && [ -n "$remote" ]; do
        up=$(jsonfilter -s "$json" -e "@.peers[$i].up" 2>/dev/null)
        count=$((count+1))
        i=$((i+1))
        remote=${remote%%\?*}
        printf '%s\n' "$remote" >> "$STATE/present"
        pos=$(awk -v key="$remote" '{ peer=$0; sub(/\?.*/,"",peer); if(peer==key){print NR;exit} }' "$PEERS")
        [ -n "$pos" ] || continue
        if [ "$up" = true ] || [ "$up" = 1 ]; then
            rm -f "$STATE/down-$pos"
            continue
        fi
        if [ ! -f "$STATE/down-$pos" ]; then
            printf '%s\n' "$now" > "$STATE/down-$pos"
            continue
        fi
        since=$(cat "$STATE/down-$pos")
        [ "$((now-since))" -ge 12 ] || continue
        # The core removes asynchronously. Do not decrement count here.
        uri=$(sed -n "${pos}p" "$PEERS")
        if ctl removePeer "uri=$uri" >/dev/null; then
           printf '%s\n' "$((now+30))" > "$STATE/retry-$pos"
           rm -f "$STATE/down-$pos"
        fi
    done
    # Unexpected incoming or foreign peers occupy a slot as well.
    [ "$count" -lt 2 ] || continue
    checked=0
    while [ "$count" -lt 2 ] && [ "$checked" -lt 7 ]; do
        pos=$cursor
        cursor=$((cursor%7+1))
        checked=$((checked+1))
        uri=$(sed -n "${pos}p" "$PEERS")
        key=${uri%%\?*}
        grep -Fxq "$key" "$STATE/present" && continue
        retry=$(cat "$STATE/retry-$pos" 2>/dev/null || echo 0)
        [ "$now" -ge "$retry" ] || continue
        if ctl addPeer "uri=$uri" >/dev/null; then
            count=$((count+1))
            printf '%s\n' "$key" >> "$STATE/present"
            printf '%s\n' "$now" > "$STATE/down-$pos"
        else
            printf '%s\n' "$((now+30))" > "$STATE/retry-$pos"
            # Re-read core status before making another change.
            break
        fi
    done
done
BELKA_WORKER
	cat > /etc/init.d/ygg-russia <<'BELKA_SERVICE'
#!/bin/sh /etc/rc.common
START=95
STOP=10
USE_PROCD=1
start_service() {
    procd_open_instance
    procd_set_param command /usr/bin/ygg-russia
    procd_set_param respawn 3600 5 0
    procd_set_param term_timeout 10
    procd_close_instance
}
BELKA_SERVICE
	chmod 600 /etc/ygg-russia.peers
	chmod 700 /usr/bin/ygg-russia /etc/init.d/ygg-russia
	uci commit network
	ifup ygg0 2>/dev/null || /etc/init.d/yggdrasil start 2>/dev/null || true
	/etc/init.d/ygg-russia enable
	/etc/init.d/ygg-russia start
	sleep 3
	echo "Yggdrasil поднят: $(ip -6 addr show ygg0 2>/dev/null | grep inet6 | awk '{print $2}' | head -1)"
}

# --- Прямые ссылки на ассеты релиза (GitHub API; фолбэк — latest/download) ----
if [ "$BELKA_RELEASE" = latest ]; then
	API="https://api.github.com/repos/$BELKA_REPO/releases/latest"
else
	API="https://api.github.com/repos/$BELKA_REPO/releases/tags/$BELKA_RELEASE"
fi
assets=""
if have curl; then
	assets=$(curl -fsSL -H "User-Agent: belka-install" "$API" 2>/dev/null || true)
fi
asset_url() { # asset_url <имя-подстрока> -> url или пусто
	printf '%s' "$assets" | grep -o "\"browser_download_url\": \"[^\"]*$1\"" | head -1 | cut -d'"' -f4
}
BELKA_URL=$(asset_url "$BELKA_RUN")
if [ -z "$BELKA_URL" ]; then
	# Имена ассетов стабильны — прямой latest/download работает без API.
	if [ "$BELKA_RELEASE" = latest ]; then
		BELKA_URL="https://github.com/$BELKA_REPO/releases/latest/download/$BELKA_RUN"
	else
		BELKA_URL="https://github.com/$BELKA_REPO/releases/download/$BELKA_RELEASE/$BELKA_RUN"
	fi
fi

get_run() { # get_run <имя-ассета> <url> -> путь или пусто
	local_name=$1 url=$2
	if [ -f "$here/$local_name" ]; then
		echo "$here/$local_name"
	elif [ -n "$url" ]; then
		echo "==> качаю $local_name" >&2
		fetch "$url" "$WORK/$local_name" && echo "$WORK/$local_name"
	fi
}

BELKA_SRC=$(get_run "$BELKA_RUN" "$BELKA_URL") || BELKA_SRC=""
[ -n "$BELKA_SRC" ] || fail "Не удалось получить $BELKA_RUN (релиз $BELKA_REPO $BELKA_RELEASE). Проверь BELKA_REPO и что релиз опубликован."
manifest_dir=$(dirname -- "$BELKA_SRC")
if [ "$BELKA_SRC" = "$WORK/$BELKA_RUN" ]; then
	release_path="download/$BELKA_RELEASE"
	[ "$BELKA_RELEASE" != latest ] || release_path=latest/download
	for asset in release-manifest.json release-manifest.sig; do
		fetch "https://github.com/$BELKA_REPO/releases/$release_path/$asset" "$WORK/$asset" ||
			fail "Не удалось скачать $asset."
	done
fi
manifest="$manifest_dir/release-manifest.json"
signature="$manifest_dir/release-manifest.sig"
[ -s "$manifest" ] && [ -s "$signature" ] || fail "Для пакета нужен подписанный манифест."
cat > "$WORK/release-key.pem" <<'PEM'
-----BEGIN PUBLIC KEY-----
MCowBQYDK2VwAyEA6x3kxfUrAtzmonKopYRN/deTxeOfrz8jPjrNalVo5Wk=
-----END PUBLIC KEY-----
PEM
openssl base64 -d -A -in "$signature" -out "$WORK/signature.bin"
openssl pkeyutl -verify -pubin -inkey "$WORK/release-key.pem" -rawin \
	-in "$manifest" -sigfile "$WORK/signature.bin" >/dev/null || fail "Неверная подпись релиза."
m_asset=$(sed -n 's/.*"asset":"\([^"]*\)".*/\1/p' "$manifest")
m_sha=$(sed -n 's/.*"sha256":"\([0-9a-f]*\)".*/\1/p' "$manifest")
m_size=$(sed -n 's/.*"size":\([0-9]*\).*/\1/p' "$manifest")
m_ver=$(sed -n 's/.*"version":"\([^"]*\)".*/\1/p' "$manifest")
[ "$m_asset" = "$BELKA_RUN" ] && [ -n "$m_ver" ] &&
	{ [ "$BELKA_RELEASE" = latest ] || [ "$BELKA_RELEASE" = "v$m_ver" ]; } &&
	[ "$(sha256sum "$BELKA_SRC" | awk '{print $1}')" = "$m_sha" ] &&
	[ "$(wc -c < "$BELKA_SRC" | tr -d ' ')" = "$m_size" ] || fail "Пакет не соответствует подписанному манифесту."
ensure_ygg
sh "$BELKA_SRC"


# --- Проверка и итоги ----------------------------------------------------------
echo
echo "==> проверка"
if [ -x /etc/init.d/belka ]; then /etc/init.d/belka status || true; fi
https_addr=$(uci -q get belka.main.https_addr 2>/dev/null || echo ':8443')
echo "Belka HTTPS: порт ${https_addr##*:} (адрес сервера — Ygg-адрес роутера, интерфейс ygg0)"
if ip addr show ygg0 >/dev/null 2>&1; then
	ip -6 addr show ygg0 | grep 'inet6' | awk '{print "Ygg-адрес роутера: " $2}' | head -1
fi
echo "CA-сертификат для браузера/клиентов: /etc/belka/tls/ca.crt"
echo "Android APK для самообновления: /mnt/flash/belka.apk (обновляется установщиком, если флешка вставлена)."
echo "Готово. Следующее обновление — та же команда."
