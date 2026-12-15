#!/usr/bin/env bash
# Адаптер GCC-стиля аргументов rustc к lld без установки AArch64 GCC.
set -euo pipefail

args=()
for arg in "$@"; do
	case "$arg" in
		-Wl,*)
			IFS=, read -r -a forwarded <<< "${arg#-Wl,}"
			args+=("${forwarded[@]}")
			;;
		-nostartfiles|-nodefaultlibs|-no-pie)
			# rustc добавляет эти флаги gcc-драйверу; lld получает crt и
			# параметры линковки напрямую, поэтому они здесь не нужны.
			;;
		*)
			args+=("$arg")
			;;
	esac
done

exec "${LLD:-ld.lld}" -m aarch64elf "${args[@]}"
