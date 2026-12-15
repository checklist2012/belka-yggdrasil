# Belka для роутера (Yggdrasil / OpenWrt)

Belka + медиатека Norka для OpenWrt-роутера. Всё работает только внутри
Yggdrasil-сети: переживает цензуру и белые списки, наружу ничего не торчит.

В одном релизе — два самораспаковывающихся установщика:

| Файл | Что ставит |
|---|---|
| `belka-0.1.0-openwrt-arm64.run` | Belka (чат, звонки, голосовые, самообновление Android), TLS-front (tlswrap), свой CA |
| `norka-<версия>-openwrt-arm64.run` | Norka: медиатека на HTTP :8080, корень — флешка/диск |

## Быстрый деплой на голый роутер

От root на роутере (OpenWrt, ARM64):

```sh
curl -fsSL https://raw.githubusercontent.com/<checklist2012>/belka-yggdrasil/main/install.sh | sh
```

Скрипт сам ставит недостающие пакеты (`curl`, `ca-certificates` через apk/opkg),
качает свежий релиз с GitHub и запускает оба установщика. Бинари статические
(musl) — больше от роутера ничего не требуется.

Если Yggdrasil на роутере не настроен, скрипт поднимет его сам:
пакет `yggdrasil`, интерфейс `ygg0` со сгенерированным ключом и списком
TLS-пиров (`tls://…?sni=vk.ru`, файл `build/ygg-peers.txt` или встроенный
запас) — Belka сразу встанет на порт 8443 за tlswrap, как обычно.
Уже настроенный интерфейс скрипт не трогает.

Настройка без правок файла (env перед командой):

- `BELKA_REPO=owner/belka-yggdrasil` — репозиторий релизов (по умолчанию в файле стоит `checklist2012/...`, замени при первом запуске).
- `BELKA_RELEASE=v1.2.3` — конкретная версия вместо `latest`.
- `SKIP_NORKA=1` — поставить только Belka, без медиатеки.

Дальше: скопируй `/etc/belka/tls/ca.crt` на устройства и доверь ему (иначе
браузеры ругаются на самоподписанный сертификат), адрес сервера — Ygg-адрес
роутера (интерфейс `ygg0`, порт из `uci get belka.main.https_addr`, обычно 8443).

Если роутер без флешки — Norka работать не будет (медиатеке нужен носитель,
см. «Флешка/диск» ниже), Belka заработает и без неё.

## Обновление

Та же команда `install.sh`: скачает свежий релиз и обновит бинари.
База и данные не трогаются, перед заменой бинаря установщик делает бэкап БД
(держит три последние копии в `<data>/backups/`).

## Сборка из исходников

Нужны: `sh`, `curl`, Rust (`cargo`). Zig и кросс-обёртки скрипт качает и
генерирует сам в `~/.cache/belka-build`:

```sh
sh build/build.sh            # → build/dist/*.run (+ belka-bin/ с бинарями)
```

APK Android-клиента для самообновления клиентов:

- `BELKA_APK_FILE=/путь/belka.apk` — готовый файл;
- или `BELKA_APK_URL=https://.../belka.apk` — скачает APK и `android-latest.json` рядом;
- или положи готовые файлы в `build/belka-bin/` до сборки.

Без APK `.run` соберётся без него: сервер просто не будет раздавать обновления
клиентам, пока `belka.apk` не появится в `/mnt/flash/`.

Релиз на GitHub собирается workflow `.github/workflows/build.yml` по тегу `v*`:
ставит Rust+Zig, тянет APK из репозитория `belka-android` (если уже опубликован),
запускает `build/build.sh` и публикует `*.run` ассетами релиза.

## Чем Ygg-сборка отличается от Clearnet

Один и тот же серверный код (`belka-0.1.0/`), разная сборка:

- **main.rs собирается с `--no-default-features`** — фича `watch` выключена.
  Совместного просмотра (YouTube/VK/Rutube) в Ygg-версии нет ни в роутах
  сервера, ни в веб-коде: `build.rs` при отсутствии фичи вырезает панель,
  кнопку и `watch.js` из раздаваемой страницы.
- Нет Caddy/публичного HTTPS — TLS терминирует свой `tlswrap` на 8443
  с локальным CA (`/etc/belka/tls/`).
- Norka работает по HTTP :8080 только из Ygg-зоны.

## Конфигурация

UCI: `/etc/config/belka` (секция `main`):

| Опция UCI | Env на сервере | По умолчанию |
|---|---|---|
| `data` | `BELKA_DATA_DIR` | `/etc/belka/data` |
| `https_addr` | `BELKA_ADDR` (внутренний) + tlswrap | `:8443` |
| `http_port` | — | `8081` (редирект на HTTPS) |

Сервер отдаёт `GET /instances.json` со своим Ygg-адресом — Android-клиент
использует его в выборе инстанса (выбор в интерфейсе — только нативный клиент;
веб открывается по прямому адресу). Файл `instances.json` в каталоге данных
сервер создаёт сам при первом старте (формат и примеры с комментариями
внутри) — туда дописываются дополнительные Clearnet/Ygg-инстансы.
Общий список сервер сам синхронизирует с GitHub (`BELKA_INSTANCES_URL`)
при старте и раз в сутки.

Пиры Yggdrasil-ноды роутера задаются в `/etc/config/network`
секциями `yggdrasil_ygg0_peer` (адреса `tls://...?sni=vk.ru`).
PrivateKey ноды **не менять** — от него зависит Ygg-адрес сервера.

## Флешка/диск

Norka монтирует любое USB-хранилище в `/mnt/flash` (скрипт
`build/usb-flash.sh`, ставится установщиком Norka), правит SMB-шару
«flash» и корень медиатеки `norka.main.root`. Рекомендуется SSD/HDD от
питания роутера; ФС — ext4 для выделенного диска, exFAT, если носитель
часто подключают к Windows.

## Карта репозитория (для ИИ-агента)

- `belka-0.1.0/src/main.rs` — весь сервер Belka: auth, сообщения (E2E),
  звонки/сигналинг, голосовые, патчноуты, обновления Android (`/updates/android*`).
- `belka-0.1.0/src/web.rs` — раздача встроенной статики; `build.rs` вырезает
  watch-блоки из `index.html` при выключенной фиче.
- `belka-0.1.0/src/watch.rs` — совместный просмотр (только Clearnet-сборка).
- `belka-0.1.0/src/voice_media.rs` — бинарный релей медиа звонков (полосы аудио/видео).
- `belka-0.1.0/static/` — веб-клиент: `app.js` (ядро), `voice-ui.js` + `voice-media.js`
  (звонки), `crypto.js` (E2E), `watch.js` (только Clearnet), `sounds.js`, `ui.js` (модалки).
- `belka-0.1.0/openwrt/` — `install-belka.sh`, `belka.init` (procd + tlswrap), `belka.config` (UCI-шаблон).
- `tlswrap/` — HTTPS-front с самоподписанным CA.
- `norka-9.4.0/` — медиатека: сервер, плеер, субтитры, `scripts/build-openwrt.sh`, `install.sh`.
- `build/` — `build.sh` (сборка всех трёх бинарей + .run), `build-runs.sh` (упаковка),
  `usb-flash.sh`, `check-router.sh` (диагностика роутера), `transcode-h264-library.sh`.
- `install.sh` — роутерный one-shot деплой.

## Диагностика

`sh build/check-router.sh` на роутере: ищет конфиг Ygg, AdminListen, дубли
портов, OOM, путь флешки. Логи: `logread | grep belka`.

## Лицензия

Добавь сюда файл LICENSE по своему выбору при публикации репозитория.
Сторонние компоненты (Yggdrasil и др.) — см. их лицензии в соответствующих каталогах.
