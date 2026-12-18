# Belka Yggdrasil

<img src="docs/logo.png" width="140" alt="Belka">

Belka is a self-hosted messenger and voice chat: the server runs on your VPS or router, the client is native Android or a browser. Registration needs only a nickname and password.

## Features
- Three themes: brown Belka UI (default), OLED with a fully white accent, green. Square geometry and Belka-styled checkboxes.
- Messages: stacking of consecutive posts, emoji avatar chips beside bubbles, time inside, reactions and replies with jump-to-original.
- Calls: voice, camera and screen sharing with audio; WebSocket relay by default, WebRTC optional.
- Nickname changes once per hour; login stays the same. Dense public account numbers.
- The first registered user becomes admin. Admin installs all GitHub updates with one button in settings.

## Install on router
One command on OpenWrt ARM64:
```sh
curl -fsSL https://raw.githubusercontent.com/checklist2012/belka-yggdrasil/main/install.sh | sh
```
It sets up Yggdrasil, the server, HTTPS on 8443 and daily updates. The APK goes to the flash drive when mounted.

The HTTP page on 8081 asks to open the site over HTTPS; language buttons switch RU/EN/ZH/HI.

## Update
Admin settings → “Install updates from GitHub”.

## Build
```sh
sh build/build.sh dist
```
Output: `dist/belka-0.1.0-openwrt-arm64.run`.

## Layout
- `belka-0.1.0/` — Rust/axum/SQLite server
- `build/` — .run builder and router checks
- `tlswrap/` — HTTPS front

## License
MIT. Belka logo belongs to the project.
