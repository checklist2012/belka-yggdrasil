#!/bin/sh
# check-router.sh — проверка OpenWrt-роутера с Yggdrasil + Belka + Norka.
# Только читает состояние и печатает PASS/WARN/FAIL с подсказками.
# Ничего не меняет. Запуск:  sh check-router.sh
#
# Что проверяем:
#  1. Система и флешка (куда пишется кэш remux/субтитров).
#  2. Yggdrasil: пиры, конфиг, безопасность admin-сокета.
#  3. Firewall: зоны и правила для Ygg-сети (Belka 8443+8081+TURN, Norka 8080).
#  4. Службы Belka и Norka: активность, порты, права на ключи, локальные ответы.

PASS=0; WARN=0; FAIL=0
ok()   { PASS=$((PASS+1)); printf 'PASS  %s\n' "$*"; }
warn() { WARN=$((WARN+1)); printf 'WARN  %s\n' "$*"; }
bad()  { FAIL=$((FAIL+1)); printf 'FAIL  %s\n' "$*"; }
hint() { printf '      → %s\n' "$*"; }
have() { command -v "$1" >/dev/null 2>&1; }

echo "=== Система ==="
uptime 2>/dev/null | sed 's/^/  /'
free -m 2>/dev/null | head -2 | sed 's/^/  /'
ROOT_FLASH="$(uci -q get norka.main.root 2>/dev/null || echo /mnt/flash)"
if [ "$ROOT_FLASH" != '/mnt/flash' ]; then
    warn "norka.main.root='$ROOT_FLASH', а не /mnt/flash — usb-flash.sh держит любое USB-хранилище именно там; приведи корень к /mnt/flash (uci set norka.main.root='/mnt/flash'; uci commit norka)"
fi
MOUNT_LINE="$(mount 2>/dev/null | grep " $ROOT_FLASH " | head -1)"
if [ -n "$MOUNT_LINE" ]; then
    case "$MOUNT_LINE" in
        *" ro,"*|*" ro "*) bad "Флешка $ROOT_FLASH смонтирована READ-ONLY — кэш remux/субтитров писаться не сможет, перемотка MP4 часто мертва"; hint "Попробуй: mount -o remount,rw $ROOT_FLASH  (и проверь саму флешку на ошибки: fsck)" ;;
        *) ok "Флешка $ROOT_FLASH смонтирована на запись" ;;
    esac
    case "$MOUNT_LINE" in
        *errors=remount-ro*) warn "Флешка с errors=remount-ro: при ошибке ФС смонтируется в read-only и кэш Norka умрёт молча" ;;
    esac
    case "$MOUNT_LINE" in
        *noatime*) ok "noatime включён (меньше лишних записей на флешку)" ;;
        *) warn "mount без noatime — каждое чтение файла будет обновлять atime и изнашивать флешку"; hint "В /etc/config/fstab у раздела: option options 'noatime' и перемонтировать" ;;
    esac
else
    warn "Не нашёл mount для $ROOT_FLASH (может, другой путь в uci norka.main.root)"
fi
# USB autosuspend: главная причина «зависло после долгой паузы».
# autosuspend важен только для настоящих устройств (с idVendor): у хабов
# значение auto — норма и флешку не усыпляет.
SUSP_BAD=""
SUSP_OK=""
for d in /sys/bus/usb/devices/*/power/control; do
    devdir="$(dirname "$d")"
    [ -f "$devdir/idVendor" ] || continue
    case "$(cat "$d" 2>/dev/null)" in
        auto) SUSP_BAD="$SUSP_BAD $devdir" ;;
        on)   SUSP_OK="$SUSP_OK $devdir" ;;
    esac
done
if [ -n "$SUSP_BAD" ]; then
    bad "USB autosuspend включён на устройствах:$SUSP_BAD — флешка засыпает на паузе, плеер встаёт намертво"
    hint "Выключить до перезагрузки: for d in /sys/bus/usb/devices/*/power/control; do echo on > \$d; done"
    hint "В /etc/rc.local добавить ту же строку — переживёт перезагрузку"
elif [ -n "$SUSP_OK" ]; then
    ok "USB autosuspend у устройств выключен"
else
    warn "USB-устройств с idVendor не нашёл — проверь вручную: cat /sys/bus/usb/devices/*/power/control"
fi

OOM_HITS="$(logread 2>/dev/null | grep -ci 'oom-killer\|Out of memory' || true)"
if [ "${OOM_HITS:-0}" -gt 0 ] 2>/dev/null; then
    bad "В журнале есть срабатывания OOM-killer ($OOM_HITS) — ядро уже убивало процессы за память"
    logread 2>/dev/null | grep -iE 'oom-killer|Out of memory|Killed process' | tail -3 | sed 's/^/  /'
    hint "Частый виновник на слабом роутере — параллельный ffmpeg-remux в Norka и сам yggdrasil. Лечится перезапуском службы-жертвы и разовой нагрузкой, но корень — мало RAM"
else
    ok "OOM-killer в журнале не срабатывал"
fi

echo
echo "=== Yggdrasil ==="
YGGCONF=""
for cand in /etc/yggdrasil/ygg.conf /etc/yggdrasil.conf /var/etc/yggdrasil.conf /var/etc/yggdrasil/ygg.conf /tmp/yggdrasil/ygg0.conf; do
    [ -f "$cand" ] && YGGCONF="$cand" && break
done
[ -n "$YGGCONF" ] && printf '  конфиг: %s\n' "$YGGCONF" || warn "Конфиг yggdrasil не найден ни по одному пути (посмотри команду процесса: ps w | grep yggdrasil)" 
if have yggdrasilctl; then
    # Admin-эндпоинт может жить не по умолчанию: пробуем известные сокеты и tcp/9001.
    EP=""
    # Сначала — что написано в самом конфиге запущенного процесса.
    for cand in $(grep -o 'AdminListen[^,}]*' "$YGGCONF" 2>/dev/null | head -1 | tr -d '\\' | grep -oE '(unix://|tcp://)[^" ]+' || true); do
        if yggdrasilctl -endpoint="$cand" getSelf >/dev/null 2>&1; then EP="$cand"; break; fi
    done
    if [ -z "$EP" ]; then
        for cand in unix:///tmp/yggdrasil/ygg0.sock unix:///var/run/yggdrasil.sock unix:///run/yggdrasil.sock tcp://127.0.0.1:9001; do
            if yggdrasilctl -endpoint="$cand" getSelf >/dev/null 2>&1; then EP="$cand"; break; fi
        done
    fi
    if [ -n "$EP" ]; then
        ok "Admin-эндпоинт yggdrasil доступен: $EP"
        PEERS="$(yggdrasilctl -endpoint="$EP" getPeers 2>/dev/null | grep -c 'URI:' || true)"
        if [ "${PEERS:-0}" -gt 0 ] 2>/dev/null; then ok "Пиров Yggdrasil: $PEERS"; else bad "Пиров Yggdrasil не видно — маршрутов нет"; hint "Проверь Peers в конфиге и доступность DNS/пиров"; fi
        yggdrasilctl -endpoint="$EP" getSelf 2>/dev/null | head -3 | sed 's/^/  self: /'
    else
        bad "Admin-эндпоинт yggdrasil не отвечает ни на одном известном сокете — нода запущена без админки или не запущена"
        hint "Глянь: ls /var/run/*ygg* /run/*ygg* 2>/dev/null; ss -ltnp 2>/dev/null | grep 9001; grep -i adminlisten <конфиг>; ps w | grep -i ygg"
    fi
else
    warn "yggdrasilctl не найден — проверяю только конфиг"
fi
if [ -f "$YGGCONF" ]; then
    grep -q 'MulticastInterfaces: \[\]' "$YGGCONF" || grep -q '"MulticastInterfaces": \[\]\|MulticastInterfaces: \[\s*\]' "$YGGCONF" 2>/dev/null \
        && ok "Multicast отключён" || warn "MulticastInterfaces не пуст или не найден — соседи по локалке будут автонаходиться; для приватной сети лучше []"
    if grep -q 'AdminListen:.*\(0\.0\.0\.0\|\[::\]\)' "$YGGCONF"; then
        bad "AdminListen слушает все интерфейсы — admin-сокет yggdrasil должен быть только 127.0.0.1 или unix"
    else
        ok "AdminListen не торчит наружу"
    fi
    grep -q 'NodeInfoPrivacy: true' "$YGGCONF" && ok "NodeInfoPrivacy включён" || warn "NodeInfoPrivacy не true — нода отдаёт версию/платформу всем"
    PEERS_IN_CONF="$(grep -c 'tcp://\|tls://' "$YGGCONF" 2>/dev/null || echo 0)"
    [ "${PEERS_IN_CONF:-0}" -gt 0 ] && ok "В конфиге есть пиры ($PEERS_IN_CONF)" || warn "В конфиге Yggdrasil нет ни одного пира — нода глухая"
else
    warn "Конфиг yggdrasil не найден по стандартным путям"
fi

echo
echo "=== Firewall ==="
FW="$(uci show firewall 2>/dev/null)"
printf '%s\n' "$FW" | grep -q "network='ygg'" && ok "Зона ygg есть" || bad "Firewall-зоны ygg нет — правила для Belka/Norka некуда вешать"; hint "Создаётся при установке yggdrasil-пакета; правила ниже добавляют установщики belka.run/norka.run"
for port in 8443 8081 8080; do
    if printf '%s\n' "$FW" | grep -q "dest_port='[^']*$port"; then
        # Правило есть; опасно, только если src — wan
        if printf '%s\n' "$FW" | grep -B5 "dest_port='[^']*$port" | grep -q "src='wan'"; then
            bad "Порт $port открыт из WAN — должен быть только из Ygg-зоны!"
        else
            ok "Порт $port открыт правилом (не из WAN)"
        fi
    else
        warn "Нет firewall-правила на порт $port"
    fi
done
printf '%s\n' "$FW" | grep -q "dest_port='3478'" && ok "TURN UDP/3478 открыт (звонки)" || warn "Нет правила UDP/3478 — TURN для звонков может не работать"
RULES_8080="$(printf '%s\n' "$FW" | grep -c "dest_port='[^']*8080" || true)"
if [ "${RULES_8080:-0}" -gt 1 ] 2>/dev/null; then
    warn "Порт 8080 открывают $RULES_8080 правил — дубли не ломают ничего, но проверь, что все они из зоны ygg/lan, а не wan:  uci show firewall | grep -B4 dest_port | grep -A4 8080"
fi
if printf '%s\n' "$FW" | grep -q "dest_port='8444'"; then
    warn "Осталось правило на 8444 (старый HTTPS Norka) — больше не нужно, удали: uci delete firewall.norka_ygg_https; uci commit firewall; /etc/init.d/firewall reload"
fi
WAN_IN="$(uci -q get firewall.@zone[1].input 2>/dev/null)"
case "$WAN_IN" in
    DROP|REJECT) ok "WAN input policy: $WAN_IN" ;;
    *) warn "Проверь input policy WAN-зоны (сейчас: '${WAN_IN:-не найдена}') — должен быть DROP/REJECT" ;;
esac
if printf '%s\n' "$FW" | grep -q '=redirect'; then
    if printf '%s\n' "$FW" | grep -A3 '=redirect' | grep -qE "dest_port='(8443|8080|8081)'"; then
        warn "Есть port-forward на 8443/8080/8081 — убедись, что это не проброс из WAN в LAN"
    fi
fi

echo
echo "=== Belka ==="
/etc/init.d/belka status >/dev/null 2>&1 && ok "belka служба активна" || warn "belka служба не отвечает (или не установлена)"
if [ -f /etc/belka/tls/server.key ]; then
    PERM="$(stat -c %a /etc/belka/tls/server.key 2>/dev/null)"
    [ "$PERM" = "600" ] && ok "Ключ TLS belka: права 600" || warn "Права server.key = $PERM (надо 600): chmod 600 /etc/belka/tls/server.key"
else
    warn "TLS-ключ belka не найден — HTTPS работать не будет; переустанови belka.run"
fi
ST="$(curl -s -m 3 http://127.0.0.1:18081/stats 2>/dev/null || true)"
case "$ST" in *users*) ok "Локальный API belka отвечает: $ST" ;; *) warn "Локальный /stats молчит ($ST) — служба может лежать" ;; esac

echo
echo "=== Norka ==="
/etc/init.d/norka status >/dev/null 2>&1 && ok "norka служба активна" || warn "norka служба не отвечает (или не установлена)"
NB="$(curl -s -m 3 'http://127.0.0.1:8080/api/browse?path=' 2>/dev/null | head -c 120 || true)"
case "$NB" in *items*) ok "Norka на 127.0.0.1:8080 отвечает" ;; *) warn "Norka локально молчит ($NB)" ;; esac
CACHE_DIR="$ROOT_FLASH/.norka-cache"
if [ -d "$ROOT_FLASH" ]; then
    mkdir -p "$CACHE_DIR" 2>/dev/null
    if [ -w "$CACHE_DIR" ]; then ok "Кэш Norka ($CACHE_DIR) доступен на запись"; else bad "Кэш Norka не пишется ($CACHE_DIR) — remux MP4 и кэш субтитров мертвы, перемотка будет ломаться"; hint "mount -o remount,rw $ROOT_FLASH или починить/заменить флешку" ; fi
else
    bad "Корень медиатеки $ROOT_FLASH не существует!"
fi
have ffmpeg  && ok "ffmpeg есть (remux MP4 работает)"            || warn "ffmpeg нет — MKV отдаётся как есть: в части браузеров перемотка мертва"
have ffprobe && ok "ffprobe есть"                               || warn "ffprobe нет — для MKV дорожки берутся нативным разбором"

echo
echo "=== Итог: PASS=$PASS WARN=$WARN FAIL=$FAIL ==="
[ "$FAIL" -eq 0 ] || echo "Есть FAIL — смотри подсказки → выше."
