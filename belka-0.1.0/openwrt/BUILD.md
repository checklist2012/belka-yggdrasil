# Сборка Belka для OpenWrt

Belka и `tlswrap` — оба на Rust, Go в проекте нет. Всё вместе с упаковкой
`.run` делает `../build/build.sh` (кросс-обёртки на zig скрипт генерирует сам).

## По отдельности

Для ручной сборки нужен линкер под aarch64-musl — проще всего сгенерированные
обёртки из `../build/build.sh` (кэш `~/.cache/belka-build/zig-wrappers`):

```sh
cd belka-0.1.0
CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=~/.cache/belka-build/zig-wrappers/aarch64-ld \
CC_aarch64_unknown_linux_musl=~/.cache/belka-build/zig-wrappers/aarch64-cc \
AR_aarch64_unknown_linux_musl=~/.cache/belka-build/zig-wrappers/zig-ar \
    cargo build --release --target aarch64-unknown-linux-musl

cd ../tlswrap
CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=~/.cache/belka-build/zig-wrappers/aarch64-ld \
CC_aarch64_unknown_linux_musl=~/.cache/belka-build/zig-wrappers/aarch64-cc \
AR_aarch64_unknown_linux_musl=~/.cache/belka-build/zig-wrappers/zig-ar \
    cargo build --release --target aarch64-unknown-linux-musl
```

Получатся `belka-0.1.0/target/aarch64-unknown-linux-musl/release/belka` и
`tlswrap/target/aarch64-unknown-linux-musl/release/tlswrap`. Оба нужны в каталоге
бинарников для `../build/build-runs.sh`.

## Что попадает в пакет

| Файл | Куда на роутере |
|---|---|
| `belka` | `/usr/sbin/belka` |
| `tlswrap` | `/usr/sbin/belka-tlswrap` |
| `belka.init` | `/etc/init.d/belka` |
| `belka.config` | `/etc/config/belka` |
| `static/*` | Встроены в бинарник `belka` |

Сертификат хранится в `/etc/belka/tls`. Установщик `belka.run` поддерживает
режим `--check` (распаковать и показать файлы без установки) и `--clean`
(заменить комплект HTTPS), см. `INSTALL.md` рядом.
