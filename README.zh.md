<p align="center">
  <img src="docs/logo.png" width="140" alt="Belka">
</p>

<h1 align="center">Belka</h1>

<p align="center">
  <strong>一套运行在您家用路由器上、位于 Yggdrasil 网络之内的开源 Discord 替代品。</strong><br>
  聊天与服务器、语音与视频通话、端到端加密。无需公网 IP，无需域名，
  也不怕「白名单」：Yggdrasil 网状网络自己找路。
</p>

<p align="center">
  <img src="https://img.shields.io/badge/Rust-axum%20%2B%20SQLite-8a5a2b?style=flat-square" alt="Rust">
  <img src="https://img.shields.io/badge/real--time-WebSocket%20%2B%20WebRTC-2b6cb0?style=flat-square" alt="WebSocket + WebRTC">
  <img src="https://img.shields.io/badge/E2E-ECDH%20%2B%20AES--GCM-276749?style=flat-square" alt="E2E">
  <img src="https://img.shields.io/badge/network-Yggdrasil%20mesh-718096?style=flat-square" alt="Yggdrasil">
</p>

<p align="center"><a href="README.md">Русский</a> · <a href="README.en.md">English</a> · <strong>中文</strong> · <a href="README.hi.md">हिन्दी</a></p>

> **无法手动安装？** 直接让您的 AI 助手按照本 README 执行安装即可。
> 本文档写成了逐字逐步的说明：命令、预期结果和检查方法一应俱全——
> 助手应当能理解并把安装完成到路由器上有一台可用的服务器为止。

Belka 是一款与 Discord 相当的即时通讯与语音聊天软件，但完全属于您自己：
服务器运行在家庭 OpenWrt 路由器上、位于 Yggdrasil 网络之内，
而不是他人的云端。注册只需要昵称和密码，不需要邮箱和手机号。
下面先从使用者角度介绍 Belka 能做什么，然后再讲架构和自部署安装脚本。

## 功能
- **四语言界面**——俄语、英语、中文、印地语；语言随系统区域自动选择，也可在设置中手动切换。
- **服务器通话邀请**——从服务器语音频道邀请好友，对方收到接受/拒绝提示，接受后自动加入服务器和该语音通话。群组邀请现在明确显示「已发送加入群组的邀请！」。
- **三套界面主题**——棕色 Belka（默认）、绿色、蓝色；方形几何与 Belka 风格复选框。在设置中切换，立即生效。
- **更清爽的聊天**——回应与可跳转原消息的回复、表情头像小气泡、气泡内显示日期与时间（`18.12.26 10:12`）、同一用户的连续消息堆叠而不重复昵称。
- **实例保护**——每个 IP 最多两个账号（Clearnet 用 IPv4，Yggdrasil 用 IPv6），首位注册者无需代码即成为管理员，昵称每小时可改一次。「隐身」状态对其他人隐藏在线状态。
- **一键更新**——管理员在网页或 Android 设置里按「从 GitHub 安装更新」，服务器自行升级，无需在 VPS 上手写脚本。
- **网站安全**——Content-Security-Policy、带 HttpOnly/SameSite=Strict 的 cookie、Origin 校验，以及 HTTP 端口防开放重定向。
- **管理员限额与清理**——Belka 管理员可设置实例限额（消息长度、聊天消息数上限、频道、语音、群组）、开关每周自动清理，并可立即清空所有消息；Android 中同样可用。
- **双通话传输**——WebSocket 媒体中继（主用，Yggdrasil 也可用）与 WebRTC（点对点，管理员开启；SDP/ICE 经 `voice_signal`，失败自动回退中继）。
- **服务器自动更新**：VPS 与路由器每天检查 GitHub 并自动安装新版本；管理员会看到更新提醒，并可点击「立即检查 GitHub 更新」。

- **服务器、频道与私聊**——文字频道、语音房、带权限的角色、好友、邀请链接。
- **端到端加密（E2E）**——消息在发送方设备上加密、在接收方设备上解密；
  服务器只能看到密文。
- **一对一与群组通话**（最多 20 人）：语音、摄像头、带**声音**的屏幕共享，
  浏览器与 Android 之间可用——全程在网状网络内，无需公网地址。
- **语音消息**最长 30 秒，仅限私聊；接收方听完后从服务器删除。
- **文件**——客户端把附件上传到外部文件托管（GoFile），聊天中出现链接卡片；
  陌生人发来的带有警告。
- **原生 Android 客户端**（[belka-android](https://github.com/checklist2012/belka-android)）
  内置 Yggdrasil 节点：手机自己接入网络，无需 VPN。
- **更新日志**、按申请授予的徽章、角色与管理员。
- **客户端自更新**：服务器分发最新 Android APK（`/mnt/flash/belka.apk`）。
- **省资源的路由器**：附件不存储在服务器上（只有链接）、语音消息听完即删、
  消息历史只保留最近 100 条——路由器上的闪存几乎没有被撑满的风险。
- **无需公网 IP 和域名**：服务器的地址就是它的 Ygg 地址，
  证书由安装脚本自行签发；对外没有任何东西暴露在互联网上。

## 2.59 新内容
- **通话更流畅且不增加流量：** 网页客户端以最高 30 帧/秒编码摄像头和屏幕共享，并使用自适应字节预算（摄像头 280 KB/s，屏幕 240 KB/s）：先降低 JPEG 质量，跳过多余帧，静态画面仍然不编码。
- **移除屏幕共享表情回应**（网页客户端和服务器 WebSocket 处理程序），聊天消息回应保留。
- **便捷的通话邀请：**“添加好友到通话”按钮现在也支持服务器语音频道和私聊/群组通话；用好友列表（与 Android 相同）替代手动输入昵称，网页、Android 和桌面端均可一键接受邀请。
- **Belka 工坊：** 新增 PC 客户端（Windows/macOS/Linux），链接到下载站 <https://checklist2012.github.io/belka-yggdrasil/>。
- **安全：** 语音消息音频 MIME 白名单和 sandbox CSP，更新分发时验证真实 APK SHA-256，登录用户名枚举防护（dummy Argon2），语音上传限速，GitHub 令牌文件权限 0600，新增安全响应头和 `badge_url` 校验。
- **性能：** 会话列表仅需两条 SQL 查询，事件通过 `Arc<str>` 广播避免逐订阅者字符串复制，优化 SQLite 索引和缓存。

- **用户搜索：** 可按昵称/姓名、表情头像（例如输入“панда”或“panda”找到 🐼）以及注册编号 `#1`、`#2`… 搜索；结果中会显示编号。
## 截图

<table>
  <tr>
    <td width="50%"><img src="docs/screenshots/web-login.png" alt="Belka 登录界面"><br><sub>登录窗口（网页界面）：只需要昵称和密码，不需要邮箱或手机号</sub></td>
    <td width="50%"><img src="docs/screenshots/web-chat.png" alt="Belka 聊天"><br><sub>端到端加密私聊</sub></td>
  </tr>
  <tr>
    <td width="50%" colspan="2" align="center"><img src="docs/screenshots/web-call.png" alt="Belka 视频通话" width="65%"><br><sub>通话界面：视频通话语音、摄像头、带声音的屏幕共享——媒体由服务器中继，因此在网状网络内无需端口转发即可工作</sub></td>
  </tr>
</table>

截图来自真实的 Ygg 构建（没有共同观看功能：它只存在于 Clearnet 构建）：
两个用户、两个浏览器、一次真实通话。

## 工作原理

```
┌─────────────────────────────── Yggdrasil mesh ───────────────────────────────┐
│                                                                              │
│  浏览器 ─HTTPS─► tlswrap:8443 ─► Belka (127.0.0.1:18081) ─► SQLite            │
│    ▲                    ▲                  ▲                                 │
│    │                    │                  │                                 │
│  Android ──SOCKS5──► 内置 Go Yggdrasil 节点  └── WebSocket：事件、            │
│  （应用内节点）                                  通话信令 + 媒体               │
│                                                                              │
│  路由器需要互联网仅为了让节点找到对等节点（TLS，sni=vk.ru）                    │
└──────────────────────────────────────────────────────────────────────────────┘
```

### 传输层：用 Yggdrasil 代替互联网

Yggdrasil 是架设在普通互联网之上的网状网络：每个参与者都有自己的加密 IPv6 地址，
流量经相邻节点跳转，没有通常意义上的「地址」。路由器上的 Belka 只在这一网络内
监听——WAN 方向没有任何东西暴露，「白名单」和封锁也看不见它。

- **路由器**就是一个普通 Yggdrasil 节点（OpenWrt 的 `yggdrasil` 包，接口 `ygg0`）。
  缺失时安装脚本会自己装包、生成密钥创建接口，并写入一组真实可用的 TLS
  对等节点（`tls://…?sni=vk.ru`——伪装成普通 TLS 流量），然后拉起节点。
- **HTTPS** 由它自己的 `tlswrap` 在 **8443** 端口终止，带本地 CA
  （`/etc/belka/tls/`）：证书需要复制到设备上并信任一次——这是没有公共域名时
  有意识付出的代价。
- **Android 客户端**把 Yggdrasil 节点带在应用本身里（Go、yggstack 库），
  通过本地 **SOCKS5** 访问路由器服务器——无需 VPN 模式，也无需安装任何其他东西。
  选择 Yggdrasil 网络时，同一节点会自动启动。
- **实例选择**：传输连通后，应用会显示同时包含两个网络（Clearnet 与 Ygg）
  服务器的页面：节点已经起来了，Clearnet 本来就能用。列表来自已连接服务器的
  `/instances.json`（每个服务器每天自行与 GitHub 同步）、belka-android 仓库里的
  `instances.json` 文件以及您自己添加的地址。不同实例的账号互不通用——数据库不共享。

### 服务器内部：一条 WebSocket

登录后客户端建立**一条 WebSocket 连接**：新消息、在线状态、通话信令和房间状态
都走这条连接。REST（HTTPS）只用于初始加载、发送消息、文件和语音消息。
连接断开会被自动修复：重连、补齐遗漏、按下「接听」后恢复通话画面。

### 加密：ECDH + AES-GCM 的 E2E

- 注册时在设备上生成 **ECDH P-256** 身份密钥对。
- 密码经 **PBKDF2-SHA-256（600,000 次迭代）** → `login_secret`；
  服务器只保存它的 **Argon2id** 哈希。
- 私钥由密码派生的 AES-GCM-256 密钥包裹后加密存储在服务器上——只有带密码的
  设备能读取它。
- 每个会话都有自己的密钥（AES-GCM 256）；新成员读不到旧历史——他没有那些密钥。

### 通话：两种传输——WebSocket 中继与 WebRTC

通话媒体（麦克风 PCM 24 kHz、摄像头与屏幕共享的 JPEG 帧、屏幕音频）默认以
**二进制帧通过服务器媒体中继、走同一条 WebSocket**：服务器分音频/视频通道，
VAD 门限剪静音，并跳过不变的帧。在网状网络里这比经典 WebRTC 更可靠：
无需打洞 NAT，所有参与者本来就能经节点互通。

普通网络有备用路径：`BELKA_MEDIA_TRANSPORT=webrtc` 开启经典的
**WebRTC 点对点**（STUN/TURN，服务器分发 ICE 服务器）。没有 AudioWorklet 的
WebRTC 失败时客户端会留在 WebSocket 中继上。两种模式信令都是 WebSocket。

### 其他细节

- **身份验证**——JWT Cookie：`HttpOnly; SameSite=Strict; Secure`。
- **数据库**——`/etc/belka/data` 的 SQLite；安装/更新时自动备份数据库
  （`<data>/backups/` 里保留最近 3 份）。
- **Ygg 构建没有共同观看**——`watch` 功能在构建时被裁掉（`--no-default-features`）：
  服务器路由和网页代码里都没有面板、按钮和 `watch.js`。想要共同观看请用
  公共构建 [belka-clearnet](https://github.com/checklist2012/belka-clearnet)。

---

## 在路由器上安装——逐步说明

安装脚本是**自部署**的：自己装包、缺节点时自己拉起 Yggdrasil（带对等节点和密钥）、
自己签证书、仅在 Ygg 区域打开防火墙端口、自己启动服务。
您要手动做的只剩三件事：运行一条命令、把 CA 证书在设备上信任一次、
注册第一个账号。下面逐步说明。

### 第 0 步：所需条件

- 一台 **OpenWrt ARM64** 路由器（如 Cudy WR3000U 等同类；检查：`uname -m`
  打印 `aarch64`）。包管理器为 `apk`（OpenWrt 24+）或 `opkg`（更早版本）。
- **root SSH 访问**：`ssh root@192.168.1.1`（多数型号默认管理地址为 192.168.1.1）。
- **安装时路由器能联网**——用于下载软件包和从 GitHub 拉取发行版。
  之后 Belka 在网状网络内工作。
- 建议 **512 MB 以上内存**：通话和网页都很轻，但弱路由器上历史与房间上限
  是有意收紧的。
- USB 闪存/硬盘**不是必需的**：Belka 无它也能跑。存储介质只用于客户端自更新文件
  （`/mnt/flash/belka.apk`），见下文「闪存/磁盘」。

### 第 1 步：一条命令运行安装脚本

以 root 登录路由器，执行下面这条命令：

```sh
curl -fsSL https://raw.githubusercontent.com/checklist2012/belka-yggdrasil/main/install.sh | sh
```

说明：`curl -fsSL …` 从 GitHub 下载脚本，`| sh` 运行它。脚本不提问、无需改文件；
可选设置用环境变量放在命令前：`BELKA_REPO=owner/belka-yggdrasil`（您的分支）、
`BELKA_RELEASE=v2.54`（指定版本，而非最新版）。

### 第 2 步：安装脚本接下来做什么（按顺序）

1. 装缺失的包 `curl`/`wget` 和 `ca-certificates`（用系统已有的 `apk` 或 `opkg`）。
2. **Yggdrasil**：若接口 `ygg0` 还没配——装包、生成节点密钥创建接口、写入
   TLS 对等节点列表（`tls://…?sni=vk.ru`，73 个，俄罗斯节点优先）并拉起节点。
   已配好的接口不碰；现有节点的 **PrivateKey 永远不改**——服务器的 Ygg 地址由它决定。
3. 从最新发行版页面下载 Belka 安装器（`belka-0.1.0-openwrt-arm64.run`）并运行。
4. Belka 安装器装入二进制和 `tlswrap`、procd init 脚本，签发本地 CA 和
   针对路由器地址的证书，仅在 `ygg` 防火墙区域放行 **8443** 端口，
   启用并启动 `belka` 服务。
5. 若 `/mnt/flash` 有空间——把 Android APK 放进去供自更新。

结束时安装脚本会打印路由器的 Ygg 地址和 CA 证书路径。
地址形如 `200:da75:…`——记住它，它就是您的服务器地址。

### 第 3 步：在设备上信任证书

路由器上的 HTTPS 由本地 CA 签名，浏览器未信任时会警告。这是正常的，
处理一次即可：

```sh
# 在同网络的电脑上：
scp -O root@192.168.1.1:/etc/belka/tls/ca.crt .
```

- **Windows**：右键 `ca.crt` →「安装证书」→「本地计算机」→「受信任的根证书颁发机构」。
- **macOS**：在「钥匙串访问」中打开 →「系统」钥匙串 → 双击 →「始终信任」。
- **Linux**：`sudo cp ca.crt /usr/local/share/ca-certificates/belka-ca.crt && sudo update-ca-certificates`
- **Android**：`ca.crt` 是 CA 证书：设置 → 安全 →「安装证书」
  （不同 Android 版本名称略有不同；应用可能需要高级设置里的用户 CA）。

之后 Chromium/Firefox 浏览器就能无警告打开。`server.key` 不要从路由器上
复制到任何地方。

### 第 4 步：打开 Belka 并注册

服务器地址：`https://[路由器Ygg地址]:8443`，例如：
`https://[200:da75:eb68:e589:12a9:ce76:3092:a3c8]:8443`。

如何看自己的地址（在路由器上）：`ip -6 addr show ygg0`——接口 `ygg0` 上的
`inet6` 行就是 Ygg 地址。

第一个注册的账号会自动成为**管理员**（路由器安装不设管理员代码）。
只需昵称和密码——不需要邮箱。

### 第 5 步：验证一切正常

```sh
/etc/init.d/belka status                 # running
logread | grep belka                      # 服务实时日志
ip -6 addr show ygg0                      # 服务器地址
uci get belka.main.https_addr             # 通常 :8443
```

网站应能无浏览器警告打开（第 3 步之后），Android 客户端在选择 Yggdrasil
网络时，列表里应出现您的服务器。

### 第 6 步：安装 Android 客户端（可选）

从 [belka-android](https://github.com/checklist2012/belka-android/releases/latest)
最新发行版下载 APK，或从您任一 Belka 实例下载（网站上的「工坊」按钮）。
安装与首次启动见该仓库的 README。

## 更新

与第 1 步相同的命令——下载最新发行版并更新二进制；数据库与数据不动。
替换二进制前安装器会备份数据库，并在 `<data>/backups/` 保留最近三份。

## 手动安装（下载好的 .run）

如果 `curl | sh` 不适用（比如安装时无互联网）：

```sh
# 在您的电脑上：从本仓库最新发行版下载 .run，然后传到路由器：
scp -O belka-0.1.0-openwrt-arm64.run root@192.168.1.1:/tmp/
ssh root@192.168.1.1
sh /tmp/belka-0.1.0-openwrt-arm64.run --check   # 只看内容，不安装
sh /tmp/belka-0.1.0-openwrt-arm64.run           # 安装
sh /tmp/belka-0.1.0-openwrt-arm64.run --clean   # 重新签发 HTTPS 套件（数据库与配置保留）
```

之后是主说明的第 3–5 步（证书、地址、注册）。

## 从源码构建

需要：`sh`、`curl`、Rust（`cargo`）。若未装 Rust，用官方安装器：

```sh
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
export PATH="$HOME/.cargo/bin:$PATH"
```

克隆仓库并构建 .run（Zig 和交叉编译包装由脚本自行下载生成到
`~/.cache/belka-build`，无需手动装任何东西）：

```sh
git clone https://github.com/checklist2012/belka-yggdrasil.git
cd belka-yggdrasil
BELKA_APK_FILE=$HOME/belka.apk sh build/build.sh
#    → build/dist/belka-0.1.0-openwrt-arm64.run（另有二进制在 build/belka-bin/）
```

客户端自更新用的 Android APK：

- `BELKA_APK_FILE=/path/belka.apk`——现成文件；
- 或 `BELKA_APK_URL=https://.../belka.apk`——下载 APK 及同目录的 `android-latest.json`；
- 或构建前把文件放到 `build/belka-bin/`。

没有 APK 时 `.run` 也能构建，只是服务器在 `belka.apk` 出现在 `/mnt/flash/`
之前不会向客户端分发更新。

GitHub 发布版由 `.github/workflows/build.yml` 在 `v*` 标签时构建：
装 Rust+Zig、从 `belka-android` 仓库拉 APK（若已发布）、运行 `build/build.sh`，
并把 `*.run` 作为发行版附件发布。

## Ygg 构建与 Clearnet 的不同

同一套服务器代码（`belka-0.1.0/`），不同构建方式：

- **以 `--no-default-features` 编译 main.rs**——`watch` 功能关闭。
  Ygg 版没有共同观看（YouTube/VK/Rutube）：服务器路由里没有，网页代码里也没有：
  无此功能时 `build.rs` 会从分发的页面中裁掉面板、按钮和 `watch.js`。
- 没有 Caddy/公共 HTTPS——它自己的 `tlswrap` 在 8443 终止 TLS，
  使用本地 CA（`/etc/belka/tls/`）。
- 只在 Yggdrasil 内工作：不需要公网 IP 和域名。

## 配置

UCI：`/etc/config/belka`（`main` 段）：

| UCI 选项 | 服务器环境变量 | 默认值 |
|---|---|---|
| `data` | `BELKA_DATA_DIR` | `/etc/belka/data` |
| `https_addr` | `BELKA_ADDR`（内部）+ tlswrap | `:8443` |
| `http_port` | — | `8081`（跳转到 HTTPS） |

服务器提供 `GET /instances.json`，带它自己的 Ygg 地址——Android 客户端在
选择实例时使用（该选择界面仅原生客户端有；网页版直接打开地址）。数据目录里的
`instances.json` 服务器首次启动时自己创建（文件内有格式和示例注释）——额外的
Clearnet/Ygg 实例写在里面。公共列表由服务器自己在启动时和每天从 GitHub
同步（`BELKA_INSTANCES_URL`）。

路由器节点的 Yggdrasil 对等节点在 `/etc/config/network` 中以
`yggdrasil_ygg0_peer` 段设定（地址 `tls://...?sni=vk.ru`）。
节点 PrivateKey **不得更改**——服务器的 Ygg 地址由它决定。

## 闪存/磁盘

`build/usb-flash.sh` 在热插拔时把任意 USB 存储挂载到 `/mnt/flash`，
并把 SMB 共享「flash」指向同一路径——Belka 在那里放 `belka.apk` 供
Android 客户端自更新。推荐由路由器供电的 SSD/HDD；专用磁盘用 ext4，
若存储经常插 Windows 则用 exFAT。

## 实例：如何把自己的服务器加入选择列表

服务器已经在 `GET /instances.json` 中提供自身。额外服务器有三种加法（完整指南在 belka-android 仓库）：
在自己仓库根目录的 `instances.json` 里加一行（Clearnet——belka-clearnet；Ygg——belka-yggdrasil；所有客户端可见，服务器启动时和每天同步）；或写进服务器数据目录的 `instances.json`（VPS：`/var/lib/belka-clearnet/`；路由器：`/etc/belka/data/`；首次启动自动创建，与 GitHub 列表合并，文件变化会自动使缓存失效，无需重启）；或在手机上手动添加。格式：`{"name": "...", "url": "https://..."}`；Ygg 用 `https://[IPv6]:8443`（方括号）。

通过 `http://…` 访问时，Yggdrasil 服务器会显示简短提示：请用 HTTPS 打开 Belka — 通话和实时消息依赖 WebRTC 与 WebSocket。提示中还有 `belka-yggdrasil` 源码链接供核查。

## 仓库地图（供 AI 助手）

- `belka-0.1.0/src/main.rs`——整个 Belka 服务器：认证、消息（E2E）、
  通话/信令、语音消息、更新日志、Android 更新（`/updates/android*`）。
- `belka-0.1.0/src/web.rs`——内嵌静态资源的分发；功能关闭时 `build.rs`
  从 `index.html` 裁掉 watch 区块。
- `belka-0.1.0/src/watch.rs`——共同观看（仅 Clearnet 构建）。
- `belka-0.1.0/src/voice_media.rs`——二进制通话媒体中继（音频/视频通道）。
- `belka-0.1.0/static/`——网页客户端：`app.js`（核心）、`voice-ui.js` + `voice-media.js`
  （通话）、`crypto.js`（E2E）、`watch.js`（仅 Clearnet）、`sounds.js`、`ui.js`（模态框）。
- `belka-0.1.0/openwrt/`——`install-belka.sh`、`belka.init`（procd + tlswrap）、`belka.config`（UCI 模板）。
- `tlswrap/`——带自签 CA 的 HTTPS 前端。
- `build/`——`build.sh`（构建 Belka + tlswrap 二进制与 .run）、`build-runs.sh`（打包）、
  `usb-flash.sh`、`check-router.sh`（路由器诊断）。
- `install.sh`——路由器一键部署。
- `docs/screenshots/`——本 README 的界面截图。

## 诊断

在路由器上运行 `sh build/check-router.sh`：查找 Ygg 配置、AdminListen、
重复端口、OOM、闪存路径。日志：`logread | grep belka`。

## 支持 Belka 开发者

如果 Belka 对你有帮助，可以直接支持项目的创建者和开发者（这不是实例赞助者徽章——那个由你的服务器所有者设置）：

- BTC：`bc1qtt67fvj2r8g9u60dxnlvp9q7h4r4cctl0ar7vp`
- ETH：`0x09a404df79d3521e6a317d8a455416e442b0a8a9`
- USDT（TRC-20）：`TBz6d1yGetZfkA9a4C1KphKYtTTjnTS5Zx`

## 许可证

MIT——见仓库根目录的 `LICENSE` 文件。
第三方组件（Yggdrasil 等）——见各目录中的其许可证。


---

### 传输现状（修正旧文档）

Belka 有**两种可用的通话传输**，而不是「WebSocket 加一个实验开关」：

1. **WebSocket 中继**——主路径。`/ws` 负责消息事件与信令；媒体走独立的 `/voice-media/{id}` WebSocket，二进制帧为 8 字节目标 id + 1 字节类型 + 12 字节 IV + AES-GCM。服务端拆分音频（0/3）与视频（1/2），VAD 剪静音，丢弃过期帧，不缓存。Yggdrasil 下无需端口映射即可工作。
2. **WebRTC**——第二路径，管理员通过 `media_transport = webrtc`（env `BELKA_MEDIA_TRANSPORT`）开启。SDP/ICE 放在 `voice_signal.signal.rtc` 中。`/rtc-config` 下发 ICE 服务器。Android 上 WebRTC 只接收（`caps{send:false,recv:true}`），麦克风始终走中继以免双重声音。WebRTC 失败时留在中继。

两种模式的信令都是 `/ws`；媒体**不在同一个 WebSocket 上**。
