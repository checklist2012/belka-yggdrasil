# Сборка Belka для OpenWrt

Belka и `tlswrap` — оба на Rust. `tlswrap` берётся из общего крейта `../tlswrap`
(он же используется Norka), поэтому Go в проекте больше нет. Всё вместе с
упаковкой `.run` делает `../build/build.sh`.

## По отдельности

```sh
cd belka-0.1.0
CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=../norka-9.4.0/scripts/aarch64-linker.sh \
    cargo build --release --target aarch64-unknown-linux-musl

cd ../tlswrap
CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=../norka-9.4.0/scripts/aarch64-linker.sh \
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

Сертификат хранится в `/etc/belka/tls`. См. [установку](../../build/RUN.md)
для настройки HTTPS и режима `--clean`.
