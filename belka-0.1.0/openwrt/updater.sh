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

API="https://api.github.com/repos/$REPO/releases/latest"
latest=$(fetch "$API" 2>/dev/null | grep -o '"tag_name": "[^"]*"' | head -1 | cut -d'"' -f4 || true)
[ -n "$latest" ] || { log "no release info (network/token issue)"; exit 0; }
log "latest=$latest"
cur=$(cat "$VERSION_FILE" 2>/dev/null || echo none)
[ "$latest" = "$cur" ] && [ "${BELKA_FORCE_UPDATE:-0}" != 1 ] && { log "already on $cur"; exit 0; }

LOCK_DIR=/tmp/belka-updater.lock
if ! mkdir "$LOCK_DIR" 2>/dev/null; then
    log "already running"
    exit 0
fi
d=$(mktemp -d)
trap 'rm -rf "$d"; rmdir "$LOCK_DIR" 2>/dev/null || true' EXIT
url=$(fetch "$API" 2>/dev/null | grep -o "\"browser_download_url\": \"[^\"]*$ASSET\"" | head -1 | cut -d'"' -f4 || true)
[ -n "$url" ] || { log "no .run asset in release"; exit 0; }
log "downloading $url"
fetch "$url" > "$d/$ASSET"
log "installing $ASSET"
sh "$d/$ASSET" >> "$LOG_FILE" 2>&1 || { log "install failed"; exit 1; }
# После установки актуального пакета чистим старые APK/версии на флешке,
# чтобы уведомление об обновлении не показывало удалённые релизы.
if [ -d /mnt/flash ]; then
	# Чистим только артефакты Belka; чужие .apk/.run/version.txt не трогаем.
	find /mnt/flash -maxdepth 1 -type f \( -name 'belka-*.apk' -o -name 'belka-*.run' -o -name 'belka-*.new' \) -delete 2>/dev/null || true
	find /mnt/flash -maxdepth 1 -type f -name 'android-latest.json' -delete 2>/dev/null || true
	rm -rf /mnt/flash/belka-update* /mnt/flash/belka-version.txt 2>/dev/null || true
fi
printf '%s' "$latest" > "$VERSION_FILE"
log "updated to $latest"
logger -t belka-updater "updated to $latest" 2>/dev/null || true
