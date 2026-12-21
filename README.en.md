<p align="center">
  <img src="docs/logo.png" width="140" alt="Belka">
</p>

<h1 align="center">Belka</h1>

<p align="center">
  <strong>An open-source Discord alternative that lives on your home router — inside Yggdrasil.</strong><br>
  Chats and servers, voice and video calls, end-to-end encryption. No public IP,
  no domain and no "allow-lists" needed: the Yggdrasil mesh finds its own way.
</p>

<p align="center">
  <img src="https://img.shields.io/badge/Rust-axum%20%2B%20SQLite-8a5a2b?style=flat-square" alt="Rust">
  <img src="https://img.shields.io/badge/real--time-WebSocket%20%2B%20WebRTC-2b6cb0?style=flat-square" alt="WebSocket + WebRTC">
  <img src="https://img.shields.io/badge/E2E-ECDH%20%2B%20AES--GCM-276749?style=flat-square" alt="E2E">
  <img src="https://img.shields.io/badge/network-Yggdrasil%20mesh-718096?style=flat-square" alt="Yggdrasil">
</p>

<p align="center"><a href="README.md">Русский</a> · <strong>English</strong> · <a href="README.zh.md">中文</a> · <a href="README.hi.md">हिन्दी</a></p>

> **Can't install it manually?** Just ask your AI agent to do the installation following this README.
> This document is written as a literal step-by-step instruction: commands, expected results and checks —
> an agent should be able to understand it and bring the installation to a working server on the router.

Belka is a messenger and voice chat on par with Discord, but fully yours:
the server runs on a home OpenWrt router inside the Yggdrasil network,
not on someone else's cloud. Registration needs only a nickname and a password —
no e-mail, no phone number. Below: what Belka can do from a user's perspective
first, then the architecture and the self-deploying installer.

## Features
- **UI in four languages** — Russian, English, Chinese and Hindi; the language follows your system locale or can be picked in settings.
- **Server call invitations** — invite a friend from a server voice channel; they get an accept/decline prompt and joining puts them straight into the server and that voice call. Group invites now honestly say “Invitation sent to the group!”.
- **Three interface themes** — brown Belka (default), green and blue; square geometry and Belka-styled checkboxes. Pick the theme in settings; it applies instantly.
- **A cleaner chat** — reactions and replies with jump-to-original, emoji avatar chips beside bubbles, date and time (`18.12.26 10:12`) inside the bubble, consecutive posts from one author stacked without repeating the nickname.
- **Instance protections** — at most two accounts per IP (IPv4 on Clearnet, IPv6 on Yggdrasil), the first registered user becomes admin with no code, and the nickname can change once an hour. The “Invisible” status hides your presence from others.
- **One-click updates** — the admin presses “Install updates from GitHub” in the web or Android settings and the server upgrades itself; no manual VPS scripts.
- **Web hardening** — Content-Security-Policy, cookies with HttpOnly/SameSite=Strict, Origin validation and protection against open redirects on the HTTP port.
- **Admin limits & cleanup** — a Belka administrator tunes instance limits (message length, messages per chat before wipe, channels, voice, groups), toggles weekly auto-cleanup and can wipe all messages now; same in Android.
- **Two call transports** — WebSocket media relay (primary, works everywhere including Yggdrasil) and WebRTC (P2P, enabled by an administrator; SDP/ICE go through `voice_signal`, with automatic fallback to the relay).
- **Server auto-updates**: the VPS and router check GitHub daily and install fresh releases themselves; the administrator sees an update reminder and can press "Check GitHub updates now".

- **Servers, channels and direct messages** — text channels, voice rooms,
  roles with permissions, friends, invite links.
- **End-to-end encryption (E2E)** — messages are encrypted on the sender's device
  and decrypted on the recipient's device; the server only ever sees ciphertext.
- **1-to-1 and group calls** (up to 20): voice, camera, screen sharing **with sound**,
  between browser and Android — all inside the mesh network, without public addresses.
- **Voice messages** up to 30 seconds in direct chats; deleted from the
  server after the recipient listens to them.
- **Files** — the client uploads attachments to an external file host
  (GoFile) and the chat gets a link card; from strangers — with a warning.
- **Native Android client** ([belka-android](https://github.com/checklist2012/belka-android))
  with a built-in Yggdrasil node: the phone joins the network by itself, no VPN needed.
- **Patch notes** in the UI, badges on request, roles and administrators.
- **Self-updating clients**: the server hands out a fresh Android APK (`/mnt/flash/belka.apk`).
- **An economical router**: attachments are not stored on the server (links only),
  voice messages are deleted after listening, message history is limited to the
  last 100 — a router's flash drive has almost nothing to overflow with.
- **No public IP and no domain**: the server's address is its Yggdrasil address,
  certificates are issued by the installer itself; nothing sticks out into the internet.

## What's new in 2.59
- **Smoother calls without traffic growth:** the web client encodes camera and screen sharing up to 30 fps with an adaptive byte budget (camera 280 KB/s, screen 240 KB/s): JPEG quality drops first, excess frames are skipped, and static scenes are still never encoded.
- **Screen-sharing reactions removed** from the web client and the server WebSocket handler; chat message reactions remain.
- **Convenient call invitations:** the Add friend to call button now works in server voice channels and DM/group calls; a friend picker replaces the raw username prompt (like Android), and invitations can be accepted in one tap on web, Android and desktop.
- **Belka Workshop:** added the PC client (Windows/macOS/Linux) linking to the download site <https://checklist2012.github.io/belka-yggdrasil/>.
- **Security:** audio MIME allowlist and sandbox CSP for voice notes, real APK SHA-256 verification when serving updates, login username-enumeration protection (dummy Argon2), voice-upload rate limit, 0600 permissions for the GitHub token file, extra security headers and `badge_url` validation.
- **Performance:** conversation list in two SQL queries, events broadcast as `Arc<str>` without per-subscriber string copies, tuned SQLite indexes and cache.

- **People search:** by nickname/name, by emoji avatar (e.g. “панда” or “panda” finds 🐼) and by registration number `#1`, `#2`…; the number is shown in results.
## Screenshots

<table>
  <tr>
    <td width="50%"><img src="docs/screenshots/web-login.png" alt="Belka login screen"><br><sub>Login screen: nickname and password only, no e-mail or phone</sub></td>
    <td width="50%"><img src="docs/screenshots/web-chat.png" alt="Belka chat"><br><sub>End-to-end encrypted direct chat</sub></td>
  </tr>
  <tr>
    <td width="50%" colspan="2" align="center"><img src="docs/screenshots/web-call.png" alt="Belka video call" width="65%"><br><sub>Call UI: video call voice, camera, screen sharing with sound — media is relayed through the server, so it works inside the mesh without port forwarding</sub></td>
  </tr>
</table>

Screenshots of a live Ygg build (without watch-together: it exists only in the
Clearnet build): two users in two browsers, a real call between them.

## How it works

```
┌─────────────────────────────── Yggdrasil mesh ───────────────────────────────┐
│                                                                              │
│  Browser ─HTTPS─► tlswrap:8443 ─► Belka (127.0.0.1:18081) ─► SQLite          │
│    ▲                    ▲                  ▲                                 │
│    │                    │                  │                                 │
│  Android ──SOCKS5──► built-in             └── WebSocket: events,            │
│  (node in the app)   Go Yggdrasil node         call signaling + media        │
│                                                                              │
│  The router needs the internet only so the node can find peers (TLS, sni=vk.ru) │
└──────────────────────────────────────────────────────────────────────────────┘
```

### Transport: Yggdrasil instead of the internet

Yggdrasil is a mesh network on top of the regular internet: every participant
has its own cryptographic IPv6 address, traffic hops through neighboring nodes,
and there are no "addresses" in the usual sense. Belka on the router listens
only inside this network — nothing sticks out into the WAN, and allow-lists
and blocks cannot see it.

- **The router** is a plain Yggdrasil node (the `yggdrasil` package in OpenWrt,
  interface `ygg0`). If missing, the installer sets up the package itself,
  creates the interface with a generated key and a list of live TLS peers
  (`tls://…?sni=vk.ru` — camouflage as ordinary TLS traffic), and brings the
  node up.
- **HTTPS** is terminated by its own `tlswrap` on port **8443** with a local CA
  (`/etc/belka/tls/`): the certificate has to be copied to your devices and
  trusted once — the conscious price for having no public domain.
- **The Android client** carries a Yggdrasil node inside the app itself (Go,
  the yggstack library) and talks to the router server through a local
  **SOCKS5** — no VPN mode and nothing else to install. The same node comes
  up automatically when you pick the Yggdrasil network.
- **Instance selection**: after the transport connects, the app shows a page with
  servers from **both** networks at once (Clearnet and Ygg): the node is already
  up, and Clearnet works anyway. The list is assembled from the connected server's
  `/instances.json` (each server syncs it with GitHub daily), the `instances.json`
  files in the belka-clearnet and belka-yggdrasil repositories (one per type), and your own added addresses.
  Accounts on different instances are different — databases are not shared.

### Inside the server: one WebSocket

After login the client opens **one WebSocket connection**: new messages, presence,
call signaling and room states all flow over it. REST (HTTPS) is only for the
initial load, sending messages, files and voice messages. A dropped connection
is healed automatically: reconnect, catch-up, and restoration of the call screen
after pressing "answer".

### Encryption: E2E with ECDH + AES-GCM

- Registration generates an **ECDH P-256** identity key pair on the device.
- The password goes through **PBKDF2-SHA-256 (600,000 iterations)** → `login_secret`;
  the server stores only its **Argon2id** hash.
- The private key is wrapped with an AES-GCM-256 key derived from the password
  and stored encrypted on the server — only a device with the password can read it.
- Every conversation has its own key (AES-GCM 256); a new member cannot read
  the old history — they have no keys for it.

### Calls: two transports — WebSocket relay and WebRTC

Call media (microphone PCM 24 kHz, camera and screen-share JPEG frames, screen
audio) by default goes as **binary frames through the server media relay** over
a separate WebSocket `/voice-media/{id}`: the server splits audio/video lanes, cuts silence (VAD gate)
and drops unchanged frames. In a mesh network this is more reliable than classic
WebRTC: no NAT to punch, all participants are reachable through the node anyway.

For regular networks there is a fallback path: `BELKA_MEDIA_TRANSPORT=webrtc`
turns on classic **WebRTC P2P** with STUN/TURN (the server hands out ICE
servers). Browsers without AudioWorklet fall back to the WebRTC path by
themselves. Signaling is WebSocket in both modes.

### Other details

- **Authentication** — JWT cookie `HttpOnly; SameSite=Strict; Secure`.
- **Database** — SQLite in `/etc/belka/data`; install/update makes a DB backup
  (3 latest copies in `<data>/backups/`).
- **Watch-together does not exist in the Ygg build** — the `watch` feature is
  cut at build time (`--no-default-features`): there is no panel, button or
  `watch.js` in the served page. For watch-together use the public build,
  [belka-clearnet](https://github.com/checklist2012/belka-clearnet).

---

## Installation on a router — step by step

The installer is **self-deploying**: it installs packages itself, brings up the
Yggdrasil node if missing (with peers and keys), issues the certificate itself,
opens the firewall only from the Ygg zone and starts the service itself.
Three manual actions remain for you: run one command, trust the CA certificate
on your devices once, and register the first account. Step by step below.

### Step 0. What you need

- An **OpenWrt ARM64** router (e.g. Cudy WR3000U and similar; check:
  `uname -m` prints `aarch64`). Package manager — `apk` (OpenWrt 24+) or
  `opkg` (older).
- **Root SSH access**: `ssh root@192.168.1.1` (the default router address on
  most models is 192.168.1.1).
- **Internet on the router at least during installation** — to download packages
  and the release from GitHub. Afterwards Belka works in the mesh network.
- Preferably **512 MB+ RAM**: calls and the web are light, but on very weak
  routers history and rooms are deliberately limited.
- A USB flash drive/disk is **not required**: Belka works without one.
  Media needs the stick only for the client self-update file
  (`/mnt/flash/belka.apk`), see "Flash/disk" below.

### Step 1. Run the installer — one command

As root on the router, run exactly this:

```sh
curl -fsSL https://raw.githubusercontent.com/checklist2012/belka-yggdrasil/main/install.sh | sh
```

Breakdown: `curl -fsSL …` downloads the script from GitHub, `| sh` runs it.
The script works without questions and without editing the file; optional
settings via env before the command: `BELKA_REPO=owner/belka-yggdrasil`
(your fork), `BELKA_RELEASE=v2.54` (a specific version instead of the freshest).

### Step 2. What the installer does next (in order)

1. Installs missing packages `curl`/`wget` and `ca-certificates` (via `apk`
   or `opkg`, whichever the system has).
2. **Yggdrasil**: if the `yggdrasil` interface `ygg0` is not configured yet —
   installs the package, creates the interface with a generated node key and a
   list of TLS peers (`tls://…?sni=vk.ru`, 73 peers, Russian ones first) and
   brings the node up. An already configured interface is not touched;
   an existing node's **PrivateKey is never changed** — the server's Ygg
   address depends on it.
3. Downloads the Belka installer (`belka-0.1.0-openwrt-arm64.run`) from the
   latest release page and runs it.
4. The Belka installer puts the binary and `tlswrap`, the procd init script,
   issues a local CA and a certificate for the router's addresses, opens port
   **8443** only from the `ygg` firewall zone, enables and starts the `belka`
   service.
5. If there is room in `/mnt/flash` — puts the Android APK for self-updates there.

At the end the installer prints the router's Ygg address and the CA certificate
path. The address looks like `200:da75:…` — remember it, it is your server's address.

### Step 3. Trust the certificate on your devices

HTTPS on the router is signed by a local CA, so browsers will complain until
you trust it. This is normal and fixed once:

```sh
# on a computer on the same network as the router:
scp -O root@192.168.1.1:/etc/belka/tls/ca.crt .
```

- **Windows**: right-click `ca.crt` → "Install certificate" → "Local machine" →
  "Trusted Root Certification Authorities".
- **macOS**: open in Keychain Access → "System" keychain → double-click →
  "Always Trust".
- **Linux**: `sudo cp ca.crt /usr/local/share/ca-certificates/belka-ca.crt && sudo update-ca-certificates`
- **Android**: `ca.crt` is a CA certificate: Settings → Security → "Install
  certificate" (the item is named differently in different Android versions;
  for apps a user CA from the advanced settings may be required).

Browsers (Chromium/Firefox) will then open the site without warnings.
Never copy `server.key` from the router anywhere.

### Step 4. Open Belka and register

Server address: `https://[ROUTER-YGG-ADDRESS]:8443`, e.g.
`https://[200:da75:eb68:e589:12a9:ce76:3092:a3c8]:8443`.

How to find your address (on the router): `ip -6 addr show ygg0` — the `inet6`
line on interface `ygg0` is the Ygg address.

The first registered account automatically becomes the **administrator**
(on the router install no administrator code is set). A nickname and password
are enough — no e-mail needed.

### Step 5. Verify everything works

```sh
/etc/init.d/belka status                 # running
logread | grep belka                      # live service log
ip -6 addr show ygg0                      # server address
uci get belka.main.https_addr             # usually :8443
```

The site should open without browser warnings (after Step 3), and from the
Android client, when you pick the Yggdrasil network, your server should appear
in the instance list.

### Step 6. Install the Android client (optional)

Download the APK from the latest
[belka-android](https://github.com/checklist2012/belka-android/releases/latest)
release or from any of your Belka instances (the "Workshop" button on the site).
Installation and first run are described in that repository's README.

## Updating

The same command as in Step 1 — it downloads the freshest release and updates
the binary; the database and data are untouched. Before replacing the binary
the installer makes a DB backup and keeps the three latest copies in
`<data>/backups/`.

## Manual installation (downloaded .run)

If `curl | sh` doesn't suit you (e.g. no internet at install time):

```sh
# on your computer: download the .run from the latest release of this repository,
# then onto the router:
scp -O belka-0.1.0-openwrt-arm64.run root@192.168.1.1:/tmp/
ssh root@192.168.1.1
sh /tmp/belka-0.1.0-openwrt-arm64.run --check   # only list the contents, installs nothing
sh /tmp/belka-0.1.0-openwrt-arm64.run           # install
sh /tmp/belka-0.1.0-openwrt-arm64.run --clean   # re-issue the HTTPS kit (DB and config are kept)
```

Then Steps 3–5 of the main instruction (certificate, address, registration).

The installer also sets up a daily GitHub auto-updater (a systemd timer on the VPS, cron on the router): new releases are pulled and installed automatically. Turn it off with the "Server auto-update from GitHub" checkbox in the admin settings.

The updater reads its setting from the data directory (`auto-update`): `0` disables it. A private repository needs a fine-grained PAT (this repo only, Contents: Read-only): put it in `/etc/belka-clearnet/github-token` (VPS) or `/etc/belka/github-token` (router), mode 600, for auto-update; the admin force-check button reads `<data>/github-token` or the `BELKA_GITHUB_TOKEN` env var. Without a token a private repo is skipped; the reason is in `journalctl -u belka-updater` (VPS) or `/tmp/belka-updater.log` (router). The force-check button ignores the 1-hour response cache.

## Building from sources

You need: `sh`, `curl`, Rust (`cargo`). If Rust is not installed yet, use the
official installer:

```sh
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
export PATH="$HOME/.cargo/bin:$PATH"
```

Clone the repository and build the .run (Zig and the cross wrappers are
downloaded and generated by the script itself into `~/.cache/belka-build` —
there is nothing to install by hand):

```sh
git clone https://github.com/checklist2012/belka-yggdrasil.git
cd belka-yggdrasil
BELKA_APK_FILE=$HOME/belka.apk sh build/build.sh
#    → build/dist/belka-0.1.0-openwrt-arm64.run (+ binaries in build/belka-bin/)
```

Android APK for client self-updates:

- `BELKA_APK_FILE=/path/belka.apk` — a ready file;
- or `BELKA_APK_URL=https://.../belka.apk` — downloads the APK and the
  `android-latest.json` beside it;
- or put ready files into `build/belka-bin/` before building.

Without an APK the `.run` builds without one: the server simply won't hand out
updates to clients until `belka.apk` appears in `/mnt/flash/`.

The GitHub release is built by the workflow `.github/workflows/build.yml` on a
`v*` tag: it installs Rust+Zig, pulls the APK from the `belka-android`
repository (if already published), runs `build/build.sh` and publishes `*.run`
as release assets.

## How the Ygg build differs from Clearnet

One and the same server code (`belka-0.1.0/`), different builds:

- **main.rs is built with `--no-default-features`** — the `watch` feature is off.
  Watch-together (YouTube/VK/Rutube) does not exist in the Ygg version, neither
  in server routes nor in the web code: without the feature `build.rs` cuts the
  panel, the button and `watch.js` out of the served page.
- No Caddy/public HTTPS — its own `tlswrap` terminates TLS on 8443 with a
  local CA (`/etc/belka/tls/`).
- It works only inside Yggdrasil: no public IP or domain needed.

## Configuration

UCI: `/etc/config/belka` (section `main`):

| UCI option | Server env | Default |
|---|---|---|
| `data` | `BELKA_DATA_DIR` | `/etc/belka/data` |
| `https_addr` | `BELKA_ADDR` (internal) + tlswrap | `:8443` |
| `http_port` | — | `8081` (short HTTPS notice) |

The server serves `GET /instances.json` with its own Ygg address — the Android
client uses it in instance selection (selection in the UI is a native-client
feature only; the web opens at the direct address). The server creates the
`instances.json` file in the data directory by itself on first start (format
and examples with comments inside) — additional Clearnet/Ygg instances are
written there. The common list is synced from GitHub by the server itself
(`BELKA_INSTANCES_URL`) at startup and daily.

The router node's Yggdrasil peers are set in `/etc/config/network` as
`yggdrasil_ygg0_peer` sections (addresses `tls://...?sni=vk.ru`).
The node's PrivateKey must **not be changed** — the server's Ygg address
depends on it.

## Flash/disk

`build/usb-flash.sh` mounts any USB storage to `/mnt/flash` on hotplug and
points the SMB share "flash" at the same path — Belka keeps `belka.apk` there
for Android client self-updates. An SSD/HDD powered from the router is
recommended; ext4 for a dedicated disk, exFAT if the media is often plugged
into Windows.

## Instances: how to add your server to the selection list

The server already serves itself at `GET /instances.json`. Extra servers can be added
three ways (full guide in the belka-android repository, "How to add your instance"):
a line in the `instances.json` of its own repository (Clearnet — belka-clearnet,
Ygg — belka-yggdrasil; every client sees it; servers pull it at startup and daily); the
`instances.json` file in the server's data directory (VPS: `/var/lib/belka-clearnet/`,
router: `/etc/belka/data/`; created automatically at first start, extra addresses are
merged with the GitHub list and file changes invalidate the cache automatically (no restart needed)); and adding an address
manually on the phone. Format: `{"name": "...", "url": "https://..."}`; for Ygg —
`https://[IPv6]:8443` in square brackets.

At `http://…` the Yggdrasil server shows a short notice: open Belka over HTTPS — calls and live messages use WebRTC and WebSocket. It also links to the `belka-yggdrasil` source code for inspection.

## Repository map (for AI agents)

- `belka-0.1.0/src/main.rs` — the whole Belka server: auth, messages (E2E),
  calls/signaling, voice messages, patch notes, Android updates (`/updates/android*`).
- `belka-0.1.0/src/web.rs` — serving of embedded static assets; `build.rs` cuts
  watch blocks out of `index.html` with the feature off.
- `belka-0.1.0/src/watch.rs` — watch-together (Clearnet build only).
- `belka-0.1.0/src/voice_media.rs` — the binary call-media relay (audio/video lanes).
- `belka-0.1.0/static/` — the web client: `app.js` (core), `voice-ui.js` + `voice-media.js`
  (calls), `crypto.js` (E2E), `watch.js` (Clearnet only), `sounds.js`, `ui.js` (modals).
- `belka-0.1.0/openwrt/` — `install-belka.sh`, `belka.init` (procd + tlswrap), `belka.config` (UCI template).
- `tlswrap/` — the HTTPS front with a self-signed CA.
- `build/` — `build.sh` (builds the Belka + tlswrap binaries and the .run), `build-runs.sh`
  (packaging), `usb-flash.sh`, `check-router.sh` (router diagnostics).
- `install.sh` — the router one-shot deployment.
- `docs/screenshots/` — UI screenshots for this README.

## Diagnostics

`sh build/check-router.sh` on the router: looks for the Ygg config, AdminListen,
duplicate ports, OOM, the flash path. Logs: `logread | grep belka`.

## Support the Belka developers

If Belka is useful to you, you can support its creators and developers directly (this is not the instance sponsor badge — that one is configured by the owner of your server):

- BTC: `bc1qtt67fvj2r8g9u60dxnlvp9q7h4r4cctl0ar7vp`
- ETH: `0x09a404df79d3521e6a317d8a455416e442b0a8a9`
- USDT (TRC-20): `TBz6d1yGetZfkA9a4C1KphKYtTTjnTS5Zx`

## License

MIT — see the `LICENSE` file at the repository root.
Third-party components (Yggdrasil etc.) — see their licenses in the respective directories.


---

### Current transport state (correction of older documentation)

Belka has **two working call transports**, not "WebSocket plus an experimental checkbox":

1. **WebSocket relay** — primary path. The control channel `/ws` carries chat events and signaling; media uses a separate WebSocket `/voice-media/{id}` with binary frames (8-byte target id + 1-byte kind + 12-byte IV + AES-GCM). The server splits audio (0/3) and video (1/2), gates silence, drops stale frames, never buffers. Works over Yggdrasil without port forwarding.
2. **WebRTC** — second path, enabled by an administrator via `media_transport = webrtc` (env `BELKA_MEDIA_TRANSPORT`). SDP/ICE travel inside `voice_signal` as `signal.rtc`. `/rtc-config` provides ICE servers (default STUN, router TURN). On Android WebRTC is receive-only (`caps{send:false,recv:true}`): the microphone always goes over the relay to avoid double audio. If WebRTC fails, the client stays on the relay.

Signaling in both modes is `/ws`. Media is **not** on the same socket.
