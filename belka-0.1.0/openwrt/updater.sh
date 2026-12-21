#!/bin/sh
# Автообновление Belka на OpenWrt: раз в сутки проверяет последний релиз
# на GitHub, при новой версии скачивает .run и ставит его (установщик сам
# делает бэкап БД и перезапускает службу). Отключается настройкой
# «Автообновление сервера с GitHub» в админке Belka (файл auto-update
# в каталоге данных = 0) или BELKA_AUTOUPDATE=0.
#
# Репозиторий релизов: UCI belka.main.update_repo (по умолчанию
# checklist2012/belka-yggdrasil). Для приватного репозитория положи
# fine-grained PAT (только этот репозиторий, Contents: Read-only) в
# /etc/belka/github-token (chmod 600). Для публичного репозитория токен
# не нужен; для приватного — обязателен.
set -eu

DATA_DIR="$(uci -q get belka.main.data 2>/dev/null || echo /etc/belka/data)"
REPO="$(uci -q get belka.main.update_repo 2>/dev/null || echo checklist2012/belka-yggdrasil)"
VERSION_FILE=/etc/belka/version
TOKEN_FILE=/etc/belka/github-token
LOG_FILE=/tmp/belka-updater.log
ASSET=belka-0.1.0-openwrt-arm64.run
log() { printf '%s %s\n' "$(date '+%F %T')" "$*" >> "$LOG_FILE" 2>/dev/null || true; }
log "check start (repo=$REPO, data=$DATA_DIR)"

if [ "${BELKA_AUTOUPDATE:-1}" = 0 ]; then log "disabled by env"; exit 0; fi
if [ "$(cat "$DATA_DIR/auto-update" 2>/dev/null || echo 1)" = 0 ]; then log "disabled in admin settings"; exit 0; fi

fetch() {
    if command -v curl >/dev/null 2>&1; then
        if [ -r "$TOKEN_FILE" ]; then
            # Токен через stdin-конфиг curl, чтобы не светить его в ps/cmdline.
            printf 'header = "Authorization: Bearer %s"\n' "$(cat "$TOKEN_FILE" | tr -d '\r\n')" | curl -fsSL -K - "$1"
        else
            curl -fsSL "$1"
        fi
    elif [ -r "$TOKEN_FILE" ]; then
        log "private repo requires curl for token auth"
        return 1
    else
        wget -qO- "$1"
    fi
}

version_gt() {
    awk -v a="$1" -v b="$2" 'BEGIN{n=split(a,x,".");m=split(b,y,".");for(i=1;i<=n||i<=m;i++){xi=(i<=n?x[i]:0)+0;yi=(i<=m?y[i]:0)+0;if(xi>yi)exit 0;if(xi<yi)exit 1}exit 1}'
}
asset_url() {
    grep -o "\"browser_download_url\": \"[^\"]*/$1\"" | head -1 | cut -d'"' -f4
}

API="https://api.github.com/repos/$REPO/releases/latest"
release_json=$(fetch "$API" 2>/dev/null || true)
[ -n "$release_json" ] || { log "no release info (network/token issue)"; exit 0; }
latest=$(printf '%s' "$release_json" | grep -o '"tag_name": "[^"]*"' | head -1 | cut -d'"' -f4 || true)
[ -n "$latest" ] || { log "no release info (network/token issue)"; exit 0; }
log "latest=$latest"
cur=$(cat "$VERSION_FILE" 2>/dev/null || echo none)
[ "$latest" = "$cur" ] && [ "${BELKA_FORCE_UPDATE:-0}" != 1 ] && { log "already on $cur"; exit 0; }
if [ "$cur" != "none" ] && [ "$latest" != "$cur" ]; then
    version_gt "${latest#v}" "${cur#v}" || { log "refusing downgrade $cur -> $latest"; exit 1; }
fi

LOCK_DIR=/tmp/belka-updater.lock
if ! mkdir "$LOCK_DIR" 2>/dev/null; then
    log "already running"
    exit 0
fi
d=$(mktemp -d)
trap 'rm -rf "$d"; rmdir "$LOCK_DIR" 2>/dev/null || true' EXIT
url=$(printf '%s' "$release_json" | asset_url "$ASSET")
manifest_url=$(printf '%s' "$release_json" | asset_url "release-manifest.json")
sig_url=$(printf '%s' "$release_json" | asset_url "release-manifest.sig")
[ -n "$url" ] && [ -n "$manifest_url" ] && [ -n "$sig_url" ] || { log "release has no signed manifest"; exit 1; }
fetch "$manifest_url" > "$d/release-manifest.json"
fetch "$sig_url" > "$d/release-manifest.sig"
if ! /usr/sbin/belka --verify-release "$d/release-manifest.json" "$d/release-manifest.sig"; then
    log "manifest signature verification failed"
    exit 1
fi
m_asset=$(grep -o '"asset":"[^"]*"' "$d/release-manifest.json" | cut -d'"' -f4)
m_ver=$(grep -o '"version":"[^"]*"' "$d/release-manifest.json" | cut -d'"' -f4)
m_sha=$(grep -o '"sha256":"[^"]*"' "$d/release-manifest.json" | cut -d'"' -f4)
m_size=$(grep -o '"size":[0-9]*' "$d/release-manifest.json" | cut -d: -f2)
[ "$m_asset" = "$ASSET" ] && [ "v$m_ver" = "$latest" ] || { log "manifest does not match release/asset"; exit 1; }
log "downloading $url"
case "$m_size" in ''|*[!0-9]*) log "invalid package size"; exit 1 ;; esac
(ulimit -f "$(( (m_size + 511) / 512 ))"; fetch "$url") > "$d/$ASSET"
got_sha=$(sha256sum "$d/$ASSET" | awk '{print $1}')
got_size=$(wc -c < "$d/$ASSET" | tr -d ' ')
[ "$got_sha" = "$m_sha" ] && [ "$got_size" = "$m_size" ] || { log "package hash/size mismatch"; exit 1; }
log "installing $ASSET"
sh "$d/$ASSET" >> "$LOG_FILE" 2>&1 || { log "install failed"; exit 1; }
# После установки актуального пакета чистим старые APK/версии на флешке,
# чтобы уведомление об обновлении не показывало удалённые релизы.
if [ -d /mnt/flash ]; then
	# Чистим только артефакты Belka; чужие .apk/.run/version.txt не трогаем.
	find /mnt/flash -maxdepth 1 -type f \( -name 'belka-*.apk' -o -name 'belka-*.run' -o -name 'belka-*.new' \) -delete 2>/dev/null || true
	rm -rf /mnt/flash/belka-update* /mnt/flash/belka-version.txt 2>/dev/null || true
fi
printf '%s' "$latest" > "$VERSION_FILE.tmp"
mv -f "$VERSION_FILE.tmp" "$VERSION_FILE"
log "updated to $latest"
logger -t belka-updater "updated to $latest" 2>/dev/null || true
