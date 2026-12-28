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
		ifup ygg0 2>/dev/null || true
		return 0
	fi
	echo "==> Yggdrasil не настроен — ставлю с нуля"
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
	# Пиры: TLS с камуфляжем sni=vk.ru. Файл репозитория приоритетнее встроенного списка.
	peer_list=""
	for cand in "$(dirname -- "$0")/build/ygg-peers.txt" "./build/ygg-peers.txt"; do
		[ -f "$cand" ] && peer_list=$(tr '\n' ' ' < "$cand") && break
	done
	[ -n "$peer_list" ] || peer_list='tls://128.0.25.252:7743?sni=vk.ru tls://37.192.232.33:442?sni=vk.ru tls://box.paulll.cc:13338?sni=vk.ru tls://cm1.wwire.su:2231?sni=vk.ru tls://ke46138.ddns.net:12345?sni=vk.ru tls://kem.txlyre.website:14437?sni=vk.ru tls://kursk.cleverfox.org:15015?sni=vk.ru tls://vix.duckdns.org:36014?sni=vk.ru tls://wwire.su:2231?sni=vk.ru tls://yg-ovb.magicum.net:32333?sni=vk.ru tls://yg-vvo.magicum.net:29331?sni=vk.ru tls://ygg.med-dev-systems.ru:6221?sni=vk.ru tls://yggno.de:18227?sni=vk.ru tls://yggdrasil.sunsung.fun:4443?sni=vk.ru tls://37.186.113.100:1515?sni=vk.ru tls://109.176.250.101:65534?sni=vk.ru tls://134.255.210.36:443?key=84a4e510bd5528d25cf17ac44d47168c4600110f32e8e8ca10d3c103f4e73aa4&sni=vk.ru tls://37.205.14.171:993?key=0009e16b9e3afe7b13c3612560410434d3dfc70c8a8a0a63e51e0470cb8124f6&sni=vk.ru tls://46.105.80.168:56603?sni=vk.ru tls://5.252.118.13:443?sni=vk.ru tls://51.15.204.214:54321?sni=vk.ru tls://62.210.85.80:39575?sni=vk.ru tls://91.98.161.68:9001?key=0e638944bfd6b277fa5e0dddbeb4444778eea8bece63a9862c661797022a8f05&sni=vk.ru tls://bode.theender.net:42169?key=f91b909f43829f8b20732b3bcf80cbc4bb078dd47b41638379a078e35984c9a4&sni=vk.ru tls://daiyousei.nadeko.net:44442?sni=vk.ru tls://dc.txlyre.website:1337?sni=vk.ru tls://des.8px.sk:4321?sni=vk.ru tls://dmwp.suckmost.org:8647?sni=vk.ru tls://reticulum.me:12393?key=a3d411280dfc350a4484aa3da5feb0407518c5820cbb011d5620347769b26665&sni=vk.ru tls://sb.eldritcht.fun:47736?sni=vk.ru tls://se.laerad.top:54001?key=29512833cbca43f1f0bb1833d0edcb45791e66f7955c577b57fd0fc78892e2f8&sni=vk.ru tls://sto01.yggdrasil.hosted-by.skhron.eu:8884?key=ce8cfa43b8c9e71c1fe31832b39403f23166f2bac12d52c755d9ac68f55da81c&sni=vk.ru tls://uk-lon1.ygg-public-peers.h.wer.ee:17161?sni=vk.ru tls://vpn.itrus.su:7992?sni=vk.ru tls://waw01.yggdrasil.hosted-by.skhron.eu:8884?key=030602cee88a761c68f5f14e1dad430f25238a703b69dc382321a38f833035b0&sni=vk.ru tls://ygg-ke.8px.sk:4321?sni=vk.ru tls://ygg.ace.ctrl-c.liu.se:9999?key=5636b3af4738c3998284c4805d91209cab38921159c66a6f359f3f692af1c908&sni=vk.ru tls://ygg.jholden.org:1555?sni=vk.ru tls://ygg.mkg20001.io:443?sni=vk.ru tls://ygg1.grin.hu:42444?sni=vk.ru tls://ygg2.mk16.de:1338?key=000000d80a2d7b3126ea65c8c08fc751088c491a5cdd47eff11c86fa1e4644ae&sni=vk.ru tls://yggdrasil.neilalexander.dev:64648?key=ecbbcb3298e7d3b4196103333c3e839cfe47a6ca47602b94a6d596683f6bb358&sni=vk.ru tls://yggdrasil.su:62586?sni=vk.ru tls://yggpeer.tilde.green:59454?sni=vk.ru tls://133.18.201.69:54232?sni=vk.ru tls://153.120.42.137:54232?sni=vk.ru tls://192.3.13.16:8118?sni=vk.ru tls://23.184.48.86:1443?sni=vk.ru tls://asia.deinfra.org:15015?sni=vk.ru tls://ca.us.ygg.informatics.coop:443?key=0000000023fc6ffb62afb79448aefb0943df2e4472cf08bd489f5407378300a2&sni=vk.ru tls://cowgl.tech:1337?sni=vk.ru tls://koishi.nadeko.net:44442?sni=vk.ru tls://leo.node.3dt.net:9003?sni=vk.ru tls://longseason.1200bps.xyz:13122?sni=vk.ru tls://marisa.nadeko.net:44442?sni=vk.ru tls://mn.us.ygg.triplebit.org:993?sni=vk.ru tls://mo.us.ygg.triplebit.org:993?sni=vk.ru tls://mskaeza.i113d.ru:12632?sni=vk.ru tls://satori.nadeko.net:44442?sni=vk.ru tls://scandic.us:2012?sni=vk.ru tls://sirsegv.moe:7676?sni=vk.ru tls://supanadit.com:15021?sni=vk.ru tls://syd.joel.net.au:8443?sni=vk.ru tls://us.laerad.top:54001?key=c81bc11f522837d2def65768a2593e30cdfa65de856fa129f1aa18e55ba3a484&sni=vk.ru tls://yg-mel.magicum.net:23800?sni=vk.ru tls://yg-syd.magicum.net:23700?sni=vk.ru tls://yg-tyo.magicum.net:32333?sni=vk.ru tls://ygg-kcmo.incognet.io:8884?sni=vk.ru tls://ygg-msk-1.averyan.ru:8362?sni=vk.ru tls://ygg-pa.incognet.io:8884?sni=vk.ru tls://ygg-wa.incognet.io:8884?sni=vk.ru tls://ygg4.mk16.de:1338?key=000000573433e11f23768b078bcdc10b42712a7b131d6d04b82042ffc0c97df0&sni=vk.ru tls://ygg8.mk16.de:1338?key=0000000b0683e38d8cb3085cfbf217edf0f0b2de76bb5ac7f02a94cd42a3fed9&sni=vk.ru'
	i=1
	max_peers="${BELKA_YGG_MAX_PEERS:-8}"
	case "$max_peers" in ""|*[!0-9]*) max_peers=8;; esac
	[ "$max_peers" -gt 0 ] || max_peers=8
	for peer in $peer_list; do
		[ "$i" -le "$max_peers" ] || break
		name=$(printf 'yggpeer%02d' "$i")
		uci set "network.$name"='yggdrasil_ygg0_peer'
		uci set "network.$name.address=$peer"
		i=$((i + 1))
	done
	uci commit network
	ifup ygg0 2>/dev/null || /etc/init.d/yggdrasil start 2>/dev/null || true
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
