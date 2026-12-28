//! tlswrap — HTTPS-фронт для локального HTTP-сервиса.
//!
//! Замена Go-бинарника один в один по контракту командной строки:
//!
//! ```text
//! tlswrap -dir /etc/tlswrap -init-hosts 192.168.1.1,200:da75::1   # выпуск сертификата
//! tlswrap -dir /etc/tlswrap -listen :8443 -upstream 127.0.0.1:8081
//! ```
//!
//! Проксирование сделано как прозрачный TCP-ретранслятор после TLS: сервис
//! получает уже расшифрованный поток и сам разбирает HTTP. Это осознанно —
//! так WebSocket-апгрейды Belka проходят без разбора
//! заголовков, а на роутере не тратится память на буферизацию тела.

use std::{
    env,
    fs,
    io::{self, Write},
    net::{Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    process::ExitCode,
    sync::Arc,
    time::Duration,
};

// Counts actual TCP payload bytes at the public listener, including TLS framing.
use std::{pin::Pin, task::{Context, Poll}, sync::atomic::{AtomicU64, Ordering}};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
static RX: AtomicU64 = AtomicU64::new(0);
static TX: AtomicU64 = AtomicU64::new(0);
static YGG_RX: AtomicU64 = AtomicU64::new(0);
static YGG_TX: AtomicU64 = AtomicU64::new(0);
struct Metered<T> { inner: T, ygg: bool }
impl<T> Metered<T> {
    fn new(inner: T, peer: SocketAddr) -> Self {
        Self { inner, ygg: matches!(peer.ip(), std::net::IpAddr::V6(ip) if ip.segments()[0] & 0xfe00 == 0x0200) }
    }
}
impl<T: AsyncRead + Unpin> AsyncRead for Metered<T> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let result = Pin::new(&mut self.inner).poll_read(cx, buf);
        if matches!(&result, Poll::Ready(Ok(()))) {
            let n = (buf.filled().len() - before) as u64;
            RX.fetch_add(n, Ordering::Relaxed);
            if self.ygg { YGG_RX.fetch_add(n, Ordering::Relaxed); }
        }
        result
    }
}
impl<T: AsyncWrite + Unpin> AsyncWrite for Metered<T> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, bytes: &[u8]) -> Poll<io::Result<usize>> {
        let result = Pin::new(&mut self.inner).poll_write(cx, bytes);
        if let Poll::Ready(Ok(n)) = &result {
            TX.fetch_add(*n as u64, Ordering::Relaxed);
            if self.ygg { YGG_TX.fetch_add(*n as u64, Ordering::Relaxed); }
        }
        result
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}
async fn traffic_report(path: PathBuf) {
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    loop {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs();
        let report = format!(r#"{{"pid":{},"timestamp":{},"rx":{},"tx":{},"ygg_rx":{},"ygg_tx":{}}}"#,
            std::process::id(), now, RX.load(Ordering::Relaxed), TX.load(Ordering::Relaxed),
            YGG_RX.load(Ordering::Relaxed), YGG_TX.load(Ordering::Relaxed));
        // create_new never follows a pre-existing symlink in /tmp.
        if let Ok(mut file) = fs::OpenOptions::new().write(true).create_new(true).open(&tmp) {
            let written = file.write_all(report.as_bytes()).is_ok();
            drop(file);
            if written { let _ = fs::rename(&tmp, &path); }
            let _ = fs::remove_file(&tmp);
        }
        tokio::time::sleep(Duration::from_secs(60)).await;
    }
}

/// Мёртвые Ygg-пиры без FIN/RST иначе держат слот по 2 часа (дефолт ядра).
fn tune_socket(stream: tokio::net::TcpStream) -> io::Result<tokio::net::TcpStream> {
    use socket2::{SockRef, TcpKeepalive};
    let std_stream = stream.into_std()?;
    let socket = SockRef::from(&std_stream);
    let keepalive = TcpKeepalive::new()
        .with_time(Duration::from_secs(30))
        .with_interval(Duration::from_secs(5))
        .with_retries(3);
    let _ = socket.set_tcp_keepalive(&keepalive);
    tokio::net::TcpStream::from_std(std_stream)
}

fn log_throttled(slot: &std::sync::atomic::AtomicU64, period: u64, message: &str) {
    use std::sync::atomic::Ordering;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs();
    if now.saturating_sub(slot.load(Ordering::Relaxed)) >= period {
        slot.store(now, Ordering::Relaxed);
        eprintln!("{message}");
    }
}

static SLOT_LOG: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static UPSTREAM_LOG: AtomicU64 = AtomicU64::new(0);
static ACCEPT_LOG: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use rustls::{
    pki_types::{CertificateDer, PrivateKeyDer},
    ServerConfig,
};
use tokio::{
    io::{copy_bidirectional, AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::Semaphore,
    time::{sleep, timeout},
};
use tokio_rustls::TlsAcceptor;

mod turn_tcp;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_DIR: &str = "/etc/tlswrap";
const DEFAULT_LISTEN: &str = ":8443";
const DEFAULT_UPSTREAM: &str = "127.0.0.1:8080";

fn main() -> ExitCode {
    let args = Args::parse();

    if let Some(hosts) = args.hosts.as_deref() {
        return match issue_certificate(&args.dir, hosts) {
            Ok(()) => {
                println!("certificate issued in {}", args.dir.display());
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("failed to issue certificate: {error}");
                ExitCode::FAILURE
            }
        };
    }

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("failed to start runtime: {error}");
            return ExitCode::FAILURE;
        }
    };

    match runtime.block_on(serve(&args)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("tlswrap: {error}");
            ExitCode::FAILURE
        }
    }
}

struct Args {
    dir: PathBuf,
    listen: String,
    upstream: String,
    turn_upstream: Option<SocketAddr>,
    turn_source: Option<Ipv4Addr>,
    hosts: Option<String>,
}

impl Args {
    fn parse() -> Self {
        let mut args = Self {
            dir: PathBuf::from(DEFAULT_DIR),
            listen: String::new(),
            upstream: DEFAULT_UPSTREAM.to_owned(),
            turn_upstream: None,
            turn_source: None,
            hosts: None,
        };
        // Флаги те же, что у Go-версии: -dir, -listen, -upstream, -init-hosts.
        // Принимаем и «-flag value», и «-flag=value» — UCI-скрипты используют первое.
        let mut iter = env::args().skip(1);
        while let Some(flag) = iter.next() {
            let (name, inline) = match flag.split_once('=') {
                Some((name, value)) => (name.to_owned(), Some(value.to_owned())),
                None => (flag.clone(), None),
            };
            let mut value = |fallback: &str| match inline.clone() {
                Some(value) => value,
                None => iter.next().unwrap_or_else(|| fallback.to_owned()),
            };
            match name.as_str() {
                "-dir" => args.dir = PathBuf::from(value(DEFAULT_DIR)),
                "-listen" => args.listen = value(DEFAULT_LISTEN),
                "-upstream" => args.upstream = value(DEFAULT_UPSTREAM),
                "-turn-upstream" => {
                    let parsed = value("").parse::<SocketAddr>();
                    match parsed {
                        Ok(addr) if addr.ip() == std::net::Ipv4Addr::LOCALHOST => args.turn_upstream = Some(addr),
                        _ => {
                            eprintln!("-turn-upstream requires a 127.0.0.1:port address");
                            std::process::exit(2);
                        }
                    }
                }
                "-turn-source" => {
                    match value("").parse::<Ipv4Addr>() {
                        Ok(ip) if !ip.is_loopback() && !ip.is_unspecified() => args.turn_source = Some(ip),
                        _ => {
                            eprintln!("-turn-source requires a local LAN IPv4 address");
                            std::process::exit(2);
                        }
                    }
                }
                "-init-hosts" => args.hosts = Some(value("")),
                "-h" | "--help" | "-help" => {
                    println!(
                        "Usage: tlswrap [-dir {DEFAULT_DIR}] [-init-hosts hosts] \
                         [-listen {DEFAULT_LISTEN}] [-upstream {DEFAULT_UPSTREAM}] \
                         [-turn-upstream 127.0.0.1:порт -turn-source IP]"
                    );
                    std::process::exit(0);
                }
                other => {
                    eprintln!("unknown flag: {other}");
                    std::process::exit(2);
                }
            }
        }
        if args.listen.is_empty() {
            args.listen = DEFAULT_LISTEN.to_owned();
        }
        args
    }
}

async fn serve(args: &Args) -> io::Result<()> {
    let acceptor = TlsAcceptor::from(Arc::new(load_server_config(&args.dir)?));
    let listen = normalize_listen(&args.listen)?;
    let listener = if listen.is_ipv6() && listen.ip().is_unspecified() {
        use socket2::{Domain, Protocol, Socket, Type};
        let socket = Socket::new(Domain::IPV6, Type::STREAM, Some(Protocol::TCP))?;
        // OpenWrt может выставить net.ipv6.bindv6only=1. Wildcard обслуживает
        // и LAN по IPv4, и Yggdrasil по IPv6 независимо от этого sysctl.
        socket.set_only_v6(false)?;
        socket.set_reuse_address(true)?;
        socket.bind(&listen.into())?;
        socket.listen(512)?;
        socket.set_nonblocking(true)?;
        TcpListener::from_std(socket.into())?
    } else {
        TcpListener::bind(listen).await?
    };
    let upstream = args.upstream.clone();
    let turn = args.turn_upstream.zip(args.turn_source);
    if args.turn_upstream.is_some() != args.turn_source.is_some() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "TURN requires both -turn-upstream and -turn-source"));
    }
    eprintln!("tlswrap: https://{listen} -> http://{upstream}");

    // Предел одновременных соединений: без него флуд коннектов плодит
    // задачи и TLS-хендшейки без ограничения. 256 с запасом для роутера;
    // TURN внутри ограничен своим семафором в turn_tcp (64).
    if let Some(path) = env::var_os("BELKA_TRAFFIC_FILE") {
        tokio::spawn(traffic_report(PathBuf::from(path)));
    }
    let slots = Arc::new(Semaphore::new(256));
    loop {
        // Ошибка accept (например, EMFILE при всплеске) не должна ронять
        // процесс: логируем, коротко ждём и пробуем снова.
        let (stream, peer) = match listener.accept().await {
            Ok(pair) => pair,
            Err(error) => {
                log_throttled(&ACCEPT_LOG, 60, &format!("tlswrap: accept: {error}"));
                sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let permit = match slots.clone().try_acquire_owned() {
            Ok(permit) => permit,
            Err(_) => { // все слоты заняты: роняем сокет, но не заливаем лог
                log_throttled(&SLOT_LOG, 60, "tlswrap: слоты соединений исчерпаны — соединение отклонено");
                continue;
            }
        };
        let acceptor = acceptor.clone();
        let upstream = upstream.clone();
        tokio::spawn(async move {
            let _permit = permit;
            // Ошибка одного соединения не должна ронять процесс: браузер сам
            // оборвёт TLS, если клиент передумал.
            let _ = handle(acceptor, stream, upstream, turn, peer).await;
        });
    }
}

/// `-listen` приходит из UCI в Go-виде: `:8443`, `8443` или полный адрес.
/// `TcpListener::bind(":8443")` в Rust не понимает такой записи, поэтому
/// дописываем wildcard-хост явно — `[::]` держит и IPv4, и IPv6 (Yggdrasil).
fn normalize_listen(raw: &str) -> io::Result<SocketAddr> {
    let raw = raw.trim();
    if let Ok(addr) = raw.parse::<SocketAddr>() {
        return Ok(addr);
    }
    let port = raw.strip_prefix(':').unwrap_or(raw);
    let port: u16 = port.parse().map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("некорректный адрес прослушивания {raw:?}"),
        )
    })?;
    Ok(SocketAddr::from(([0u16; 8], port)))
}

/// Первый HTTP-запрос читаем целиком до конца заголовков и подменяем
/// X-Forwarded-For на реальный IP пира (Ygg-адрес). Иначе бэкенд слышит только
/// loopback, а клиент может подсунуть свой заголовок.
async fn forward_http<S>(
    client: &mut S, backend: &mut tokio::net::TcpStream, first: u8, peer: std::net::IpAddr,
) -> std::io::Result<()>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut buf = Vec::with_capacity(4096);
    buf.push(first);
    let deadline = tokio::time::Instant::now() + CONNECT_TIMEOUT;
    let header_end = loop {
        let mut chunk = [0u8; 4096];
        let n = tokio::time::timeout_at(deadline, client.read(&mut chunk)).await??;
        if n == 0 { return Err(io::ErrorKind::UnexpectedEof.into()); }
        buf.extend_from_slice(&chunk[..n]);
        if buf.len() > 64 * 1024 { return Err(io::ErrorKind::InvalidData.into()); }
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let headers = std::str::from_utf8(&buf[..header_end]).map_err(|_| io::ErrorKind::InvalidData)?;
    let mut lines = headers.split("\r\n");
    let request = lines.next().unwrap_or_default();
    let has_token = |name: &str, token: &str| lines.clone().any(|line| {
        line.split_once(':').is_some_and(|(key, value)| {
            key.eq_ignore_ascii_case(name)
                && value.split(',').any(|item| item.trim().eq_ignore_ascii_case(token))
        })
    });
    let upgrade = request.starts_with("GET ")
        && has_token("connection", "upgrade") && has_token("upgrade", "websocket");
    let mut out = Vec::with_capacity(buf.len() + 64);
    out.extend_from_slice(request.as_bytes());
    out.extend_from_slice(b"\r\n");
    for line in lines.filter(|line| !line.is_empty()) {
        let (key, _) = line.split_once(':').ok_or(io::ErrorKind::InvalidData)?;
        if key.is_empty() || key.bytes().any(|byte| byte.is_ascii_whitespace()) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        if ["x-forwarded-for", "x-real-ip", "forwarded", "proxy-connection",
            "connection", "keep-alive", "upgrade"].iter().any(|name| key.eq_ignore_ascii_case(name)) {
            continue;
        }
        if upgrade && ["content-length", "transfer-encoding"].iter().any(|name| key.eq_ignore_ascii_case(name)) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        out.extend_from_slice(line.as_bytes());
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(format!("X-Forwarded-For: {peer}\r\n").as_bytes());
    if upgrade {
        out.extend_from_slice(b"Connection: Upgrade\r\nUpgrade: websocket\r\n");
    } else {
        out.extend_from_slice(b"Connection: close\r\n");
    }
    out.extend_from_slice(b"\r\n");
    if !upgrade {
        out.extend_from_slice(&buf[header_end..]);
    }
    backend.write_all(&out).await?;
    if upgrade {
        return confirm_upgrade(client, backend, &buf[header_end..]).await;
    }
    copy_bidirectional(client, backend).await.map(|_| ())
}

async fn confirm_upgrade<S>(client: &mut S, backend: &mut TcpStream, pending: &[u8]) -> io::Result<()>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let deadline = tokio::time::Instant::now() + CONNECT_TIMEOUT;
    let mut response = Vec::new();
    let upgraded = loop {
        let mut chunk = [0; 4096];
        let size = tokio::time::timeout_at(deadline, backend.read(&mut chunk)).await??;
        if size == 0 { return Err(io::ErrorKind::UnexpectedEof.into()); }
        response.extend_from_slice(&chunk[..size]);
        if response.len() > 64 * 1024 { return Err(io::ErrorKind::InvalidData.into()); }
        if response.windows(4).any(|bytes| bytes == b"\r\n\r\n") {
            break response.starts_with(b"HTTP/1.1 101 ");
        }
    };
    client.write_all(&response).await?;
    if upgraded {
        backend.write_all(pending).await?;
        copy_bidirectional(client, backend).await.map(|_| ())
    } else {
        backend.shutdown().await?;
        timeout(CONNECT_TIMEOUT, tokio::io::copy(backend, client)).await??;
        Ok(())
    }
}

async fn handle(
    acceptor: TlsAcceptor,
    mut stream: TcpStream,
    upstream: String,
    turn: Option<(SocketAddr, Ipv4Addr)>,
    peer: SocketAddr,
) -> io::Result<()> {
    let mut stream = tune_socket(stream)?;
    let _ = stream.set_nodelay(true);
    if let Some((target, source)) = turn {
        let mut first = [0];
        if timeout(CONNECT_TIMEOUT, stream.peek(&mut first)).await?? == 0 {
            return Ok(());
        }
        // A TURN Allocate or STUN Binding request starts with 0x00.
        // TLS ClientHello still goes through rustls; TURN/TCP only carries
        // TURN framing and WebRTC-encrypted media, never HTTP or WSS.
        if first[0] == 0 {
            let mut stream = Metered::new(stream, peer);
            let mut prefix = [0; 8];
            timeout(CONNECT_TIMEOUT, stream.read_exact(&mut prefix)).await??;
            if prefix[4..8] == [0x21, 0x12, 0xa4, 0x42] {
                return turn_tcp::relay(stream, prefix, target, source).await;
            }
            return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid TURN prefix"));
        }
    }
    let mut client = timeout(CONNECT_TIMEOUT, acceptor.accept(Metered::new(stream, peer))).await??;
    let mut prefix = [0; 8];
    // Первый байт ждём с таймаутом всегда, а не только в TURN-режиме:
    // иначе соединение, открывшее TLS и молчащее, висит до упора и держит
    // слот. HTTP-клиент шлёт запрос сразу после хендшейка, сервер первым
    // здесь не говорит никогда, поэтому паузы нет. Байт не теряется:
    // он уходит бэкенду префиксом ниже.
    timeout(CONNECT_TIMEOUT, client.read_exact(&mut prefix[..1])).await??;
    if let Some((target, source)) = turn {
        // HTTP methods begin with an ASCII letter; the initial STUN request
        // has two zero top bits and the RFC 8489 cookie at offset four.
        if prefix[0] >> 6 == 0 && !prefix[0].is_ascii_alphabetic() {
            timeout(CONNECT_TIMEOUT, client.read_exact(&mut prefix[1..])).await??;
            if prefix[4..8] == [0x21, 0x12, 0xa4, 0x42] {
                return turn_tcp::relay(client, prefix, target, source).await;
            }
            return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid protocol prefix"));
        }
    }
    let mut backend = match connect_upstream(&upstream).await {
        Ok(stream) => stream,
        Err(error) => {
            log_throttled(&UPSTREAM_LOG, 60, &format!("tlswrap: upstream {upstream} недоступен: {error}"));
            // Отдаём минимальный 502 вручную: TLS уже поднят, поэтому ответ
            // поймёт и браузер, и curl без разбора тела.
            let body = format!("upstream {upstream} недоступен: {error}");
            let response = format!(
                "HTTP/1.1 502 Bad Gateway\r\nContent-Type: text/plain; charset=utf-8\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = client.write_all(response.as_bytes()).await;
            let _ = client.shutdown().await;
            return Ok(());
        }
    };
    let mut backend = tune_socket(backend)?;
    let _ = backend.set_nodelay(true);
    forward_http(&mut client, &mut backend, prefix[0], peer.ip()).await?;
    Ok(())
}

/// Подключение к локальному сервису. Сначала как настроено, потом `::1`:
/// сервис мог занять только IPv6-сокет, и без этого шага браузер получает 502
/// на ровном месте (ровно та причина, что и в прошлой версии на Go).
async fn connect_upstream(upstream: &str) -> io::Result<TcpStream> {
    match timeout(CONNECT_TIMEOUT, TcpStream::connect(upstream)).await {
        Ok(Ok(stream)) => return Ok(stream),
        Ok(Err(error)) => {
            if let Some(port) = upstream.rsplit_once(':').map(|(_, port)| port)
                && upstream.starts_with("127.0.0.1:")
            {
                let fallback = format!("[::1]:{port}");
                if let Ok(Ok(stream)) = timeout(CONNECT_TIMEOUT, TcpStream::connect(fallback)).await {
                    return Ok(stream);
                }
            }
            return Err(error);
        }
        Err(_) => {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "истекло время подключения к upstream",
            ));
        }
    }
}

#[allow(deprecated)] // ring-провайдер выбран осознанно: aws-lc-rs тянет cmake в кросс-сборку
fn load_server_config(dir: &Path) -> io::Result<ServerConfig> {
    let cert = read_certificates(&dir.join("server.crt"))?;
    let key = read_private_key(&dir.join("server.key"))?;
    // Провайдер задаём явно: с выключенными default-features у rustls
    // некому выбрать криптографию по умолчанию.
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))?
        .with_no_client_auth()
        .with_single_cert(cert, key)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))?;
    // Бэкенд — HTTP/1.1 (WebSocket-апгрейд проходит прозрачно). Явный ALPN
    // запрещает попытку договориться о HTTP/2, который мы не говорим.
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(config)
}

fn read_certificates(path: &Path) -> io::Result<Vec<CertificateDer<'static>>> {
    let bytes = fs::read(path)?;
    let mut reader = io::BufReader::new(bytes.as_slice());
    let certs = rustls_pemfile::certs(&mut reader)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))?;
    if certs.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("в {} нет сертификата", path.display()),
        ));
    }
    Ok(certs)
}

fn read_private_key(path: &Path) -> io::Result<PrivateKeyDer<'static>> {
    let bytes = fs::read(path)?;
    let mut reader = io::BufReader::new(bytes.as_slice());
    rustls_pemfile::private_key(&mut reader)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))?
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("в {} нет закрытого ключа", path.display()),
            )
        })
}

fn issue_certificate(dir: &Path, hosts: &str) -> Result<(), Box<dyn std::error::Error>> {
    if ["server.crt", "server.key", "ca.crt"].iter().any(|name| dir.join(name).exists()) {
        return Err(format!("в {} уже есть сертификат или ключ", dir.display()).into());
    }
    let hosts = parse_hosts(hosts);
    if hosts.is_empty() {
        return Err("не указан ни один адрес в -init-hosts".into());
    }

    // CA живёт 6 лет, лист — 2 года: ровно как в прежней версии, чтобы
    // установленный на телефон корневой сертификат не пришлось обновлять.
    let mut ca_params = rcgen::CertificateParams::new(Vec::new())?;
    let now = time::OffsetDateTime::now_utc();
    ca_params.not_before = now - time::Duration::days(1);
    ca_params.not_after = now + time::Duration::days(2190);
    ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    ca_params
        .distinguished_name
        .push(rcgen::DnType::CommonName, "Local HTTPS CA");
    ca_params
        .key_usages
        .push(rcgen::KeyUsagePurpose::KeyCertSign);
    ca_params.key_usages.push(rcgen::KeyUsagePurpose::CrlSign);
    let ca_key = rcgen::KeyPair::generate()?;
    let ca_cert = ca_params.self_signed(&ca_key)?;

    let mut leaf_params = rcgen::CertificateParams::new(hosts.clone())?;
    leaf_params.not_before = now - time::Duration::days(1);
    leaf_params.not_after = now + time::Duration::days(730);
    leaf_params.use_authority_key_identifier_extension = true;
    leaf_params
        .distinguished_name
        .push(rcgen::DnType::CommonName, "Local HTTPS");
    leaf_params
        .key_usages
        .push(rcgen::KeyUsagePurpose::DigitalSignature);
    leaf_params
        .extended_key_usages
        .push(rcgen::ExtendedKeyUsagePurpose::ServerAuth);
    let leaf_key = rcgen::KeyPair::generate()?;
    let leaf_cert = leaf_params.signed_by(&leaf_key, &ca_cert, &ca_key)?;

    fs::create_dir_all(dir)?;
    write_file(&dir.join("ca.crt"), ca_cert.pem().as_bytes())?;
    // Тот же корневой сертификат в DER: его открывают двойным щелчком в Windows
    // и macOS, а на Android он ставится как «сертификат ЦС» из настроек.
    write_file(&dir.join("ca.der"), &ca_cert.der())?;
    // Профиль для iOS/macOS: установка в один тап, без ручного импорта.
    write_file(
        &dir.join("ca.mobileconfig"),
        mobile_config(&ca_cert, &hosts)?.as_bytes(),
    )?;
    write_file(&dir.join("server.crt"), leaf_cert.pem().as_bytes())?;
    let key_pem = leaf_key.serialize_pem();
    // Ключ создаём сразу с правами 600: между File::create и последующим
    // chmod был короткий промежуток, где файл читался по умолчанию umask.
    write_private_file(&dir.join("server.key"), key_pem.as_bytes())?;
    Ok(())
}


/// Профиль конфигурации Apple с корневым сертификатом.
///
/// Нужен только тем, кто хочет зелёный замок и доверие «по-настоящему»:
/// для работы звонков достаточно один раз принять предупреждение браузера.
/// Профиль просто избавляет от ручного копирования файла на iPhone.
fn mobile_config(
    ca_cert: &rcgen::Certificate,
    hosts: &[String],
) -> Result<String, Box<dyn std::error::Error>> {
    let der = BASE64.encode(ca_cert.der());
    let name = hosts.first().map(String::as_str).unwrap_or("Local HTTPS");
    Ok(format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>PayloadContent</key>
  <array>
    <dict>
      <key>PayloadCertificateFileName</key><string>ca.crt</string>
      <key>PayloadContent</key><data>{der}</data>
      <key>PayloadDescription</key><string>Корневой сертификат локального HTTPS</string>
      <key>PayloadDisplayName</key><string>Local HTTPS CA</string>
      <key>PayloadIdentifier</key><string>local.tlswrap.ca</string>
      <key>PayloadType</key><string>com.apple.security.root</string>
      <key>PayloadUUID</key><string>6F1B0C42-8E7A-4C1D-9B2E-1A5D3C7E9F04</string>
      <key>PayloadVersion</key><integer>1</integer>
    </dict>
  </array>
  <key>PayloadDescription</key><string>Доверие к сертификату {name} для звонков Belka</string>
  <key>PayloadDisplayName</key><string>Local HTTPS ({name})</string>
  <key>PayloadIdentifier</key><string>local.tlswrap</string>
  <key>PayloadOrganization</key><string>tlswrap</string>
  <key>PayloadType</key><string>Configuration</string>
  <key>PayloadUUID</key><string>2D9C4B18-73AE-4F60-8C51-6B0E2A94D731</string>
  <key>PayloadVersion</key><integer>1</integer>
</dict>
</plist>
"#
    ))
}

fn parse_hosts(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|host| !host.is_empty())
        .filter(|host| {
            // Не даём записать в SAN произвольную строку из UCI.
            host.len() <= 253
                && host
                    .chars()
                    .all(|symbol| symbol.is_ascii_alphanumeric() || matches!(symbol, '.' | ':' | '-'))
        })
        .map(str::to_owned)
        .collect()
}

fn write_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = fs::File::create(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

fn write_private_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        // mode применяется только при создании; если файл уже был с другими
        // правами — приводим их следом.
        set_private(path)
    }
    #[cfg(not(unix))]
    {
        write_file(path, bytes)
    }
}

fn set_private(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}
