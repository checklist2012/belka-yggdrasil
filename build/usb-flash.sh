#!/bin/sh
# usb-flash.sh — любое USB-хранилище роутера автоматически живёт в /mnt/flash.
#
# Зачем: Belka держит APK в data/updates, а на флешке — необязательную копию
# (/mnt/flash/belka.apk),
# а SMB-шара раздаёт те же файлы по сети. Всё живёт по одному пути — /mnt/flash:
# что воткнули в USB (флешку, 2,5" HDD, M.2 SSD в корпусе), то и смонтировалось
# туда же, без ручных правок конфигов.
#
# Установка на OpenWrt (один раз):
#   cp usb-flash.sh /usr/libexec/usb-flash.sh && chmod +x /usr/libexec/usb-flash.sh
#   printf '#!/bin/sh\nexec /usr/libexec/usb-flash.sh hotplug\n' > /etc/hotplug.d/block/10-flash
#   chmod +x /etc/hotplug.d/block/10-flash
#   echo '/usr/libexec/usb-flash.sh mount' >> /etc/rc.local
#   /usr/libexec/usb-flash.sh mount        # сразу, без перезагрузки
#
# Ручные команды:  mount | unmount | status | hotplug (из hotplug.d)
# Переменные окружения: FLASH_MNT (точка монтирования, по умолчанию /mnt/flash),
# DRY_RUN=1 — только печатать, ничего не трогать.
#
# Что делает при подключении диска:
#   1. Выключает USB autosuspend у настоящих устройств (иначе носитель
#      засыпает на паузе и отваливается вместе со смонтированной ФС).
#   2. Монтирует первый подходящий раздел (exfat/vfat/ntfs/ext4/btrfs/xfs)
#      в /mnt/flash с noatime.
#   3. Проверяет запись пробным файлом (Belka должна писать в /mnt/flash).
#   4. Приводит SMB-шару к /mnt/flash (старую шару на другом пути правит,
#      если нет никакой — создаёт 'flash'), перезапускает samba при изменениях.
# При отключении диска: sync, аккуратно отмонтирует.

set -u

MNT="${FLASH_MNT:-/mnt/flash}"
DRY="${DRY_RUN:-0}"
LOCKDIR="/tmp/usb-flash.lock"

say() {
	printf '%s\n' "$*"
	command -v logger >/dev/null 2>&1 && logger -t usb-flash "$*" 2>/dev/null
	return 0
}

run() {
	if [ "$DRY" = 1 ]; then
		say "DRY: $*"
	else
		"$@"
	fi
}

# --- lock: hotplug прилетает пачкой событий, параллельные mount'ы не нужны ---
acquire_lock() {
	[ "$DRY" = 1 ] && return 0
	tries=0
	while ! mkdir "$LOCKDIR" 2>/dev/null; do
		tries=$((tries + 1))
		[ "$tries" -gt 20 ] && { say "usb-flash: снять чужой лок $LOCKDIR вручную"; return 0; }
		sleep 1
	done
	trap 'rmdir "$LOCKDIR" 2>/dev/null' EXIT INT TERM
}

mounted_dev() {
	awk -v m="$MNT" '$2 == m { print $1; exit }' /proc/mounts
}

is_mounted() {
	[ -n "$(mounted_dev)" ]
}

mount_opts_line() {
	awk -v m="$MNT" '$2 == m { print $4; exit }' /proc/mounts
}

# --- autosuspend: только устройства с idVendor (у хабов auto — норма) ---
autosuspend_off() {
	for d in /sys/bus/usb/devices/*/power/control; do
		[ -f "$d" ] || continue
		[ -f "$(dirname "$d")/idVendor" ] || continue
		if [ "$DRY" = 1 ]; then
			say "DRY: echo on > $d"
		else
			echo on >"$d" 2>/dev/null || true
		fi
	done
}

fstype_of() {
	dev="$1"
	t="$(blkid -p -o value -s TYPE "$dev" 2>/dev/null | head -1)"
	[ -n "$t" ] || t="$(block info "$dev" 2>/dev/null | sed -n 's/.*TYPE="\([^"]*\)".*/\1/p' | head -1)"
	printf '%s' "$t"
}

# Кандидаты: сначала разделы, потом диск целиком (M.2 без таблицы разделов).
candidates() {
	if [ -n "${DEV_OVERRIDE:-}" ]; then
		printf '%s\n' "$DEV_OVERRIDE"
		return
	fi
	if [ -n "${DEVPATH:-}" ]; then
		name="$(basename "$DEVPATH")"
		case "$name" in
		sd* | nvme* | mmcblk*)
			printf '/dev/%s\n' "$name"
			return
			;;
		esac
	fi
	for d in /dev/sd[a-z][0-9]* /dev/nvme[0-9]*n[0-9]*p[0-9]* /dev/sd[a-z] /dev/nvme[0-9]*n[0-9]*; do
		[ -b "$d" ] || continue
		# Уже смонтировано куда-то ещё — не трогаем.
		awk -v dev="$d" '$1 == dev { f=1 } END { exit !f }' /proc/mounts && continue
		printf '%s\n' "$d"
	done
}

mount_one() {
	dev="$1"
	fst="$(fstype_of "$dev")"
	case "$fst" in
	exfat | vfat | fat)
		opts="noatime,uid=0,gid=0,dmask=0000,fmask=0000"
		;;
	ntfs)
		opts="noatime"
		;;
	ext[234] | btrfs | xfs | f2fs)
		opts="noatime"
		;;
	*)
		return 1
		;;
	esac
	say "usb-flash: монтирую $dev ($fst) в $MNT"
	if [ "$fst" = ntfs ] && ! mount -t ntfs3 -o "$opts" "$dev" "$MNT" 2>/dev/null; then
		# Ядро без ntfs3: пробуем FUSE-вариант, если есть.
		command -v mount.ntfs-3g >/dev/null 2>&1 || return 1
		run mount.ntfs-3g -o "$opts" "$dev" "$MNT"
		return $?
	fi
	if [ "$DRY" = 1 ]; then
		say "DRY: mount -t $fst -o $opts $dev $MNT"
		return 0
	fi
	mount -t "$fst" -o "$opts" "$dev" "$MNT"
}

write_test() {
	f="$MNT/.usb-flash-write-test"
	if touch "$f" 2>/dev/null; then
		rm -f "$f"
		return 0
	fi
	return 1
}

sync_belka_apk() {
	data_dir="$(uci -q get belka.main.data 2>/dev/null || echo /etc/belka/data)"
	src="$data_dir/updates/belka.apk"
	[ -s "$src" ] || return 0
	[ "$DRY" = 1 ] && { say "DRY: sync Belka APK from $src to $MNT"; return 0; }
	if cp "$src" "$MNT/.belka.apk.new" && mv -f "$MNT/.belka.apk.new" "$MNT/belka.apk"; then
		sidecar="$data_dir/updates/android-latest.json"
		if [ -f "$sidecar" ]; then
			cp "$sidecar" "$MNT/.android-latest.json.new" \
				&& mv -f "$MNT/.android-latest.json.new" "$MNT/android-latest.json" \
				|| { rm -f "$MNT/android-latest.json" "$MNT/.android-latest.json.new"; }
		else
			rm -f "$MNT/android-latest.json"
		fi
		say "usb-flash: синхронизирован Belka APK из каталога обновлений"
	else
		rm -f "$MNT/.belka.apk.new"
		say "ВНИМАНИЕ: не удалось скопировать APK Belka на флешку"
	fi
}

ensure_samba() {
	[ -f /etc/config/samba4 ] || return 0
	command -v uci >/dev/null 2>&1 || return 0
	changed=0
	target=""
	old=""
	names="$(uci show samba4 2>/dev/null | awk -F'[.=]' '$3 == "sambashare" { print $2 }')"
	for n in $names; do
		p="$(uci -q get "samba4.$n.path" 2>/dev/null)"
		[ "$p" = "$MNT" ] && target="$n"
		case "$p" in
		/mnt/*) [ -z "$target" ] && old="$n" ;;
		esac
	done
	if [ -n "$target" ]; then
		: # уже есть шара на /mnt/flash
	elif [ -n "$old" ]; then
		say "usb-flash: SMB-шара $old -> $MNT"
		run uci set "samba4.$old.path=$MNT"
		run uci set "samba4.$old.guest_ok=1"
		changed=1
	else
		say "usb-flash: создаю SMB-шару flash -> $MNT"
		if [ "$DRY" = 1 ]; then
			say "DRY: uci add samba4 sambashare; uci set ...name=flash path=$MNT"
			return 0
		fi
		sec="$(uci add samba4 sambashare)"
		uci set "samba4.$sec.name=flash"
		uci set "samba4.$sec.path=$MNT"
		uci set "samba4.$sec.read_only=no"
		uci set "samba4.$sec.guest_ok=1"
		uci set "samba4.$sec.create_mask=0777"
		uci set "samba4.$sec.dos_filemode=1"
		changed=1
	fi
	if [ "$changed" = 1 ]; then
		run uci commit samba4
		[ "$DRY" = 0 ] && /etc/init.d/samba4 restart >/dev/null 2>&1
		[ "$DRY" = 0 ] && /etc/init.d/samba restart >/dev/null 2>&1
	fi
	return 0
}

do_mount() {
	acquire_lock
	autosuspend_off
	if is_mounted; then
		say "usb-flash: уже смонтировано: $(mounted_dev) -> $MNT"
		write_test && sync_belka_apk
		ensure_samba
		return 0
	fi
	run mkdir -p "$MNT"
	attempt=0
	# Hotplug может выстрелить раньше, чем ядро покажет ФС: повторяем несколько раз.
	while [ "$attempt" -lt 5 ]; do
		attempt=$((attempt + 1))
		for dev in $(candidates); do
			if mount_one "$dev"; then
				if is_mounted || [ "$DRY" = 1 ]; then
					case "$(mount_opts_line)" in
					*,ro,* | ro,*)
						say "ВНИМАНИЕ: $MNT смонтирован READ-ONLY — Belka не сможет писать на флешку (APK обновлений), проверь флешку/диск (fsck)"
						;;
					esac
					write_test || say "ВНИМАНИЕ: в $MNT нельзя писать — Belka не сможет обновлять APK для клиентов"
					write_test && sync_belka_apk
					ensure_samba
					return 0
				fi
			fi
		done
		[ "$DRY" = 1 ] && break
		sleep 1
	done
	say "usb-flash: подходящего USB-хранилища не нашёл (доступны: $(candidates | tr '\n' ' '))"
	return 1
}

do_unmount() {
	acquire_lock
	sync 2>/dev/null || true
	if is_mounted; then
		say "usb-flash: отмонтирую $(mounted_dev) с $MNT"
		if [ "$DRY" = 1 ]; then
			say "DRY: umount $MNT"
		else
			umount "$MNT" 2>/dev/null || umount -l "$MNT" 2>/dev/null || true
		fi
	else
		say "usb-flash: $MNT не смонтирован"
	fi
	return 0
}

do_status() {
	if is_mounted; then
		echo "смонтировано: $(mounted_dev) -> $MNT ($(fstype_of "$(mounted_dev)"))"
		echo "опции: $(mount_opts_line)"
	else
		echo "не смонтировано"
	fi
	if write_test; then echo "запись: OK"; else echo "запись: НЕДОСТУПНА"; fi
	if command -v uci >/dev/null 2>&1; then
		echo "SMB шары на $MNT: $(uci show samba4 2>/dev/null | grep -c "path='$MNT'" || true)"
	fi
	for d in /sys/bus/usb/devices/*/power/control; do
		[ -f "$(dirname "$d")/idVendor" ] && echo "autosuspend $(dirname "$d" | xargs basename): $(cat "$d" 2>/dev/null)"
	done
	return 0
}

case "${1:-mount}" in
mount) do_mount ;;
unmount | remove) do_unmount ;;
status) do_status ;;
hotplug)
	if [ "${ACTION:-add}" = remove ]; then
		do_unmount
	else
		do_mount
	fi
	;;
*)
	echo "usage: $0 mount|unmount|status|hotplug" >&2
	exit 2
	;;
esac
