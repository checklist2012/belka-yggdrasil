# Загружается установщиком одной службы. Рабочие ключи лежат в её каталоге,
# чтобы --clean Belka не менял сертификат работающей Norka, и наоборот.
stage_tls() {
	service=$1
	other=$2
	TLS_DIR="$PREFIX/etc/$service/tls"
	TLS_STAGE=
	[ -z "$PREFIX" ] || return 0
	if [ -L "$TLS_DIR" ] || [ -L "$PREFIX/etc/$service" ]; then
		echo "Каталог сертификатов $TLS_DIR является символьной ссылкой" >&2
		return 1
	fi
	if [ "${CLEAN:-}" != '--clean' ] &&
		[ -s "$TLS_DIR/server.crt" ] && [ -s "$TLS_DIR/server.key" ]; then
		return 0
	fi

	umask 077
	mkdir -p "$PREFIX/etc/$service"
	TLS_STAGE=$(mktemp -d "$PREFIX/etc/$service/.tls.XXXXXX")
	trap 'if [ -n "${TLS_STAGE:-}" ]; then discard_tls_stage; fi' EXIT
	if [ "${CLEAN:-}" != '--clean' ]; then
		for previous in "$PREFIX/etc/tlswrap" "$PREFIX/etc/$other/tls"; do
			if [ -s "$previous/server.crt" ] && [ -s "$previous/server.key" ]; then
				for name in ca.crt ca.der ca.mobileconfig server.crt server.key; do
					[ ! -f "$previous/$name" ] || cp "$previous/$name" "$TLS_STAGE/$name"
				done
				return 0
			fi
		done
	fi

	hosts='localhost,127.0.0.1,::1'
	for address in $(uci -q get network.lan.ipaddr || true); do
		hosts="$hosts,${address%%/*}"
	done
	for address in $(ip -6 addr show scope global 2>/dev/null |
		awk '$1 == "inet6" && $2 ~ /^[23][[:xdigit:]][[:xdigit:]]:/ {sub(/\/.*/, "", $2); print $2}'); do
		hosts="$hosts,$address"
	done
	[ -z "${TLS_HOSTS:-}" ] || hosts="$hosts,$TLS_HOSTS"
	"$HERE/tlswrap" -dir "$TLS_STAGE" -init-hosts "$hosts"
	echo "Сертификат HTTPS выпущен для: $hosts"
}

install_tls() {
	[ -n "$TLS_STAGE" ] || return 0
	mkdir -p "$TLS_DIR"
	for name in server.key server.crt ca.crt ca.der ca.mobileconfig; do
		if [ -f "$TLS_STAGE/$name" ]; then
			mv -f "$TLS_STAGE/$name" "$TLS_DIR/$name"
		fi
	done
	chmod 600 "$TLS_DIR/server.key"
}

discard_tls_stage() {
	# Только файлы, которые этот установщик сам положил в mktemp.
	for name in server.key server.crt ca.crt ca.der ca.mobileconfig; do
		rm -f "$TLS_STAGE/$name"
	done
	rmdir "$TLS_STAGE"
}

openwrt_ygg_zone() {
	uci show firewall | awk -F"'" '
		/^[^=]*\.name=/ && ($2 == "ygg" || $2 == "yggdrasil") { print $2; exit }
	'
}
