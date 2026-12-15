//! Norka — медиатека для OpenWrt.
//!
//! Сервер отдаёт исходные видео и аудио без декодирования и перекодирования.
//! Это принципиально: слабый роутер занимается только чтением файла и HTTP,
//! а декодирование выполняет устройство, на котором открыт браузер.

use std::{
    cmp::Ordering,
    collections::HashMap,
    env, fs,
    io::{Read, Write},
    net::{Ipv6Addr, SocketAddr, SocketAddrV6},
    path::{Component, Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex as StdMutex, OnceLock, RwLock},
    time::UNIX_EPOCH,
};

use axum::{
    Router,
    body::{Body, Bytes},
    extract::{ConnectInfo, OriginalUri, State},
    http::{HeaderMap, HeaderValue, Method, Response, StatusCode, header},
    routing::any,
};
use minijinja::{Environment, value::Serde};
use percent_encoding::{AsciiSet, CONTROLS, percent_decode_str, utf8_percent_encode};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use tokio::sync::Mutex;

// HTTP-порт: Norka работает напрямую по HTTP (доступ только из Ygg-сети
// по firewall-правилу), HTTPS-обёртка больше не используется.
const DEFAULT_PORT: u16 = 8080;
const DEFAULT_PORT_TEXT: &str = ":8080";

// Нативный разбор Matroska и конвертация субтитров: работают без ffmpeg.
mod belka_api;
mod mkv;
mod subs;
use tokio::{
    io::{AsyncReadExt, AsyncSeekExt, SeekFrom},
    net::TcpListener,
};
use tokio_stream::wrappers::ReceiverStream;
use tokio_util::io::ReaderStream;
use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};

const PATH_SEGMENT: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'%')
    .add(b'?')
    .add(b'<')
    .add(b'>')
    .add(b'`')
    .add(b'{')
    .add(b'}');

#[derive(Clone)]
struct AppState {
    root: PathBuf,
    data_dir: PathBuf,
    templates: Arc<Environment<'static>>,
    settings: Arc<RwLock<Settings>>,
    titles: Arc<RwLock<HashMap<String, Title>>>,
    sessions: Arc<Mutex<HashMap<String, String>>>,
    remux_cache_mb: u64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct Settings {
    theme: String,
    accent: String,
    fx: String,
    trail: String,
    speed: i32,
    density: i32,
    blur: i32,
    user: String,
    pass: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: "blood".into(),
            accent: "#ffffff".into(),
            fx: "none".into(),
            trail: "none".into(),
            speed: 40,
            density: 50,
            blur: 60,
            user: "yggflexmod".into(),
            pass: "mocha_ae".into(),
        }
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Title {
    name: String,
    year: String,
    status: String,
    desc: String,
    rating: i32,
    accent: String,
}

#[derive(Clone, Serialize)]
struct Entry {
    name: String,
    rel: String,
    url: String,
    kind: String,
    is_dir: bool,
    size: u64,
    size_text: String,
    count: usize,
    cover: String,
}

#[derive(Clone, Serialize)]
struct Episode {
    number: usize,
    files: Vec<Entry>,
}

#[derive(Clone, Default, Serialize)]
struct MediaInfo {
    duration: f64,
    video_codec: String,
    audio_tracks: Vec<TrackInfo>,
    subtitle_tracks: Vec<TrackInfo>,
    #[serde(skip)]
    matroska_track_numbers: bool,
    /// Для Matroska: номер дорожки -> порядковый индекс потока в файле.
    /// /atrack и /sub работают с номерами дорожек, а ffmpeg -map 0:N —
    /// с порядковыми индексами; без этой карты выбор озвучки ломался
    /// на роутере, где ffprobe есть, а ffmpeg нет.
    #[serde(skip)]
    stream_index_of: HashMap<usize, usize>,
}

#[derive(Clone, Serialize)]
struct TrackInfo {
    index: usize,
    label: String,
    language: String,
    codec: String,
    text: bool,
}

#[derive(Clone)]
struct ProbeCacheEntry {
    size: u64,
    modified_ns: u128,
    info: MediaInfo,
}

static PROBE_CACHE: OnceLock<StdMutex<HashMap<PathBuf, ProbeCacheEntry>>> = OnceLock::new();
static REMUX_LOCK: OnceLock<StdMutex<()>> = OnceLock::new();

/// Локи remux по ключу выходного файла: раньше один глобальный лок
/// останавливал перемотку второго файла, пока первый перекладывается.
static REMUX_LOCKS: OnceLock<StdMutex<HashMap<String, Arc<StdMutex<()>>>>> = OnceLock::new();

fn remux_lock_for(key: &str) -> Arc<StdMutex<()>> {
    let locks = REMUX_LOCKS.get_or_init(|| StdMutex::new(HashMap::new()));
    let mut map = locks.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    map.entry(key.to_owned()).or_insert_with(|| Arc::new(StdMutex::new(()))).clone()
}

#[tokio::main]
async fn main() {
    let root = arg_value("root", "/mnt/flash");
    // Корень из конфига мог устареть (флешку перемонтировали в /mnt/flash,
    // а в UCI остался старый путь). Если заданного каталога нет, а
    // /mnt/flash существует, медиатека там — не падаем в пустой каталог.
    let root = if !Path::new(&root).is_dir() && Path::new("/mnt/flash").is_dir() {
        eprintln!("Norka: корень {root} не найден, использую /mnt/flash");
        "/mnt/flash".to_owned()
    } else {
        root
    };
    // IPv4 0.0.0.0 не принимает Yggdrasil IPv6. Слушаем wildcard IPv6;
    // в штатной конфигурации Linux/OpenWrt сокет остаётся dual-stack.
    let addr_text = arg_value("addr", DEFAULT_PORT_TEXT);
    let addr = parse_listen_addr(&addr_text, DEFAULT_PORT).unwrap_or_else(|error| {
        panic!("Некорректный адрес прослушивания {addr_text:?}: {error}");
    });
    let data_dir = PathBuf::from(arg_value("data", "/etc/norka/data"));
    let remux_cache_mb = arg_value("cache-mb", "2048")
        .parse::<u64>()
        .unwrap_or(2048)
        .clamp(128, 16_384);

    if let Err(error) = fs::create_dir_all(&data_dir) {
        eprintln!(
            "Не удалось создать каталог настроек {}: {error}",
            data_dir.display()
        );
    }
    let settings = read_settings(&data_dir);
    let titles = read_titles(&data_dir);
    let mut templates = Environment::new();
    templates
        .add_template("layout.html", include_str!("../templates/layout.html"))
        .unwrap();
    templates
        .add_template("index.html", include_str!("../templates/index.html"))
        .unwrap();
    templates
        .add_template("browse.html", include_str!("../templates/browse.html"))
        .unwrap();
    templates
        .add_template("watch.html", include_str!("../templates/watch.html"))
        .unwrap();
    templates
        .add_template("comic.html", include_str!("../templates/comic.html"))
        .unwrap();
    templates
        .add_template("search.html", include_str!("../templates/search.html"))
        .unwrap();
    templates
        .add_template("about.html", include_str!("../templates/about.html"))
        .unwrap();
    templates
        .add_template("admin.html", include_str!("../templates/admin.html"))
        .unwrap();
    templates
        .add_template(
            "adminlogin.html",
            include_str!("../templates/adminlogin.html"),
        )
        .unwrap();
    templates
        .add_template(
            "comic_error.html",
            include_str!("../templates/comic_error.html"),
        )
        .unwrap();

    let root = PathBuf::from(root);
    let state = AppState {
        root: root.clone(),
        data_dir,
        templates: Arc::new(templates),
        settings: Arc::new(RwLock::new(settings)),
        titles: Arc::new(RwLock::new(titles)),
        sessions: Arc::new(Mutex::new(HashMap::new())),
        remux_cache_mb,
    };

    eprintln!(
        "Norka Rust запущена: медиатека {}, адрес http://{}",
        root.display(),
        addr
    );
    let listener = bind_dual_stack(addr).await.unwrap_or_else(|error| {
        panic!("Не удалось слушать {addr}: {error}");
    });
    let app = Router::new()
        .route("/", any(dispatch))
        .route("/{*path}", any(dispatch))
        .with_state(state.clone());
    // tlswrap transports bytes and cannot preserve the original peer IP.
    // Its dedicated loopback listener must never serve admin or internal API.
    if let Some(media_addr) = argparse_media_addr() {
        let listener = TcpListener::bind(media_addr)
            .await
            .expect("публичный HTTPS-прокси Norka: не удалось открыть локальный порт");
        let media = Router::new()
            .route("/", any(public_media))
            .route("/{*path}", any(public_media))
            .with_state(state);
        tokio::spawn(async move {
            if let Err(error) = axum::serve(listener, media.into_make_service_with_connect_info::<SocketAddr>()).await {
                eprintln!("Публичная медиатека: {error}");
            }
        });
    }
    if let Err(error) = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await
    {
        eprintln!("Ошибка HTTP-сервера: {error}");
    }
}

fn argparse_media_addr() -> Option<SocketAddr> {
    let value = arg_value("media-addr", "");
    if value.is_empty() { return None; }
    let addr = value.parse::<SocketAddr>().expect("-media-addr должен быть loopback-адресом");
    assert!(addr.ip().is_loopback(), "-media-addr должен быть loopback-адресом");
    Some(addr)
}

async fn public_media(
    state: State<AppState>, uri: OriginalUri, peer: ConnectInfo<SocketAddr>,
    method: Method, headers: HeaderMap, body: Bytes,
) -> Response<Body> {
    let path = decode_url_path(uri.0.path());
    if path.starts_with("/admin") || path.starts_with("/api/belka")
        || !matches!(method, Method::GET | Method::HEAD)
    { return text_response(StatusCode::FORBIDDEN, "HTTPS-фронт отдаёт только медиатеку"); }
    dispatch(state, uri, peer, method, headers, body).await
}
/// Слушаем wildcard всегда dual-stack. Полагаться на `net.ipv6.bindv6only`
/// нельзя: на OpenWrt он бывает включён, и тогда `[::]:PORT` не принимает
/// 127.0.0.1. Локальный HTTPS-фронт ходит именно на 127.0.0.1, получает
/// connection refused и отдаёт браузеру 502 Bad Gateway.
async fn bind_dual_stack(addr: SocketAddr) -> std::io::Result<TcpListener> {
    match addr {
        SocketAddr::V4(_) => TcpListener::bind(addr).await,
        SocketAddr::V6(v6) => {
            use socket2::{Domain, Protocol, Socket, Type};

            let socket = Socket::new(Domain::IPV6, Type::STREAM, Some(Protocol::TCP))?;
            // Единственное место, где это важно: IPv4-подключения к wildcard. Для
            // конкретного адреса (::1) dual-stack не нужен, а на части систем
            // IPV6_V6ONLY=0 для него возвращает EINVAL — поэтому только wildcard.
            if v6.ip().is_unspecified() {
                if let Err(error) = socket.set_only_v6(false) {
                    eprintln!(
                        "Не удалось включить dual-stack на {v6}: {error}; \
                         подключения по 127.0.0.1 могут не работать"
                    );
                }
            }
            socket.set_reuse_address(true)?;
            socket.bind(&SocketAddr::V6(v6).into())?;
            socket.listen(1024)?;
            socket.set_nonblocking(true)?;
            TcpListener::from_std(socket.into())
        }
    }
}

/// UCI в OpenWrt обрезает квадратные скобки в значении `[::]:PORT`,
/// и старая настройка превращается в `:8080`. Принимаем этот краткий
/// wildcard-синтаксис явно, чтобы сервис не уходил в crash loop.
fn parse_listen_addr(value: &str, default_port: u16) -> Result<SocketAddr, String> {
    let value = value.trim();
    if let Some(port) = value.strip_prefix(':') {
        let port = port
            .parse::<u16>()
            .map_err(|error| format!("неверный порт: {error}"))?;
        return Ok(SocketAddr::V6(SocketAddrV6::new(
            Ipv6Addr::UNSPECIFIED,
            port,
            0,
            0,
        )));
    }
    if let Ok(addr) = value.parse::<SocketAddr>() {
        return Ok(addr);
    }
    if let Ok(ip) = value.parse::<Ipv6Addr>() {
        // Порт берём из настройки, а не из константы: адрес без порта не должен
        // молча уезжать на чужой порт.
        return Ok(SocketAddr::V6(SocketAddrV6::new(ip, default_port, 0, 0)));
    }
    Err("ожидался :порт, IPv6-адрес или адрес:порт".into())
}

fn is_yggdrasil(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V6(ip) => ip.segments()[0] & 0xfe00 == 0x0200,
        std::net::IpAddr::V4(_) => false,
    }
}

fn arg_value(name: &str, fallback: &str) -> String {
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == format!("-{name}") {
            return args.next().unwrap_or_else(|| fallback.to_owned());
        }
    }
    fallback.to_owned()
}

async fn dispatch(
    State(state): State<AppState>,
    OriginalUri(uri): OriginalUri,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    method: Method,
    headers: HeaderMap,
    body: Bytes,
) -> Response<Body> {
    let raw_path = uri.path();
    let path = decode_url_path(raw_path);

    // Веб-библиотека публична внутри Yggdrasil, но управление роутером через
    // /admin доступно только из домашней сети, не из overlay-сети.
    if path.starts_with("/admin") && is_yggdrasil(peer.ip()) {
        return text_response(
            StatusCode::FORBIDDEN,
            "Админка доступна только из домашней сети.",
        );
    }

    // API для Belka: библиотека и трансляции. Живёт отдельным модулем, чтобы
    // не путать его с публичными страницами медиатеки.
    if path == "/api/belka" || path.starts_with("/api/belka/") {
        return belka_api::handle(
            &state,
            &method,
            path.trim_start_matches("/api/belka"),
            uri.query().unwrap_or(""),
            &body,
            &headers,
        )
        .await;
    }
    if let Some(asset) = path.strip_prefix("/www/") {
        return static_asset(asset);
    }
    if path == "/api/music" {
        return music_index(state.root.clone()).await;
    }
    if path == "/api/browse" {
        return api_browse(&state, uri.query().unwrap_or("")).await;
    }
    if path == "/api/media" {
        return api_media(&state, uri.query().unwrap_or("")).await;
    }
    if path == "/api/search" {
        return api_search(&state, uri.query().unwrap_or("")).await;
    }
    if path.starts_with("/f/") || path.starts_with("/s/") {
        let rel = path[3..].to_owned();
        return serve_media(
            state.root.clone(),
            rel,
            path.starts_with("/s/"),
            uri.query().unwrap_or("").to_owned(),
            state.remux_cache_mb,
            &method,
            &headers,
        )
        .await;
    }
    if let Some(rel) = path.strip_prefix("/z/") {
        return stream_zip(state.root.clone(), rel.to_owned()).await;
    }
    if let Some(rel) = path.strip_prefix("/cbz/") {
        return comic_page(state.root.clone(), rel, uri.query().unwrap_or("")).await;
    }
    if path == "/sub" || path == "/sub/" {
        return subtitle_response(state.root.clone(), uri.query().unwrap_or("")).await;
    }
    if path == "/atrack" || path == "/atrack/" {
        return audio_track_response(
            state.root.clone(),
            uri.query().unwrap_or(""),
            &headers,
        )
        .await;
    }
    if let Some(rel) = path.strip_prefix("/cinfo/") {
        return comic_info(state.root.clone(), rel).await;
    }
    if path == "/admin/login" && method == Method::POST {
        return admin_login(state, &body).await;
    }
    if path == "/admin/save" && method == Method::POST {
        return admin_save(state, &headers, &body).await;
    }
    if path == "/admin/title" && method == Method::POST {
        return admin_save_title(state, &headers, &body).await;
    }
    if path == "/admin/logout" && method == Method::POST {
        return admin_logout(state, &headers, &body).await;
    }
    if path == "/admin" || path == "/admin/" {
        return admin_page(
            &state,
            &headers,
            uri.query()
                .is_some_and(|query| query.split('&').any(|pair| pair == "saved=1")),
        )
        .await;
    }
    if path == "/about" {
        return render_page(
            &state,
            "about.html",
            json!({
                "title": "о сайте",
                "page": "about",
                "accent": settings(&state).accent
            }),
        );
    }

    if method != Method::GET && method != Method::HEAD {
        return text_response(StatusCode::METHOD_NOT_ALLOWED, "Метод не поддерживается");
    }

    if path == "/" {
        return index_page(&state).await;
    }
    if let Some(rel) = path.strip_prefix("/b/") {
        return browse_page(&state, rel).await;
    }
    if let Some(rel) = path.strip_prefix("/w/") {
        return watch_page(&state, rel).await;
    }
    if let Some(rel) = path.strip_prefix("/c/") {
        return comic_reader(&state, rel).await;
    }
    if path == "/search" {
        return search_page(&state, uri.query().unwrap_or("")).await;
    }
    if path == "/favicon.ico" {
        return empty_response(StatusCode::NO_CONTENT);
    }
    let _ = body;
    text_response(StatusCode::NOT_FOUND, "Страница не найдена")
}

async fn index_page(state: &AppState) -> Response<Body> {
    let root = state.root.clone();
    let entries = tokio::task::spawn_blocking(move || list_dir(&root, "")).await;
    let (mut dirs, files) = match entries {
        Ok(Ok(entries)) => split_entries(entries),
        _ => (Vec::new(), Vec::new()),
    };
    let titles = title_snapshot(state);
    for dir in &mut dirs {
        if let Some(title) = titles.get(&dir.rel).filter(|title| !title.name.is_empty()) {
            dir.name = title.name.clone();
        }
    }
    render_page(
        state,
        "index.html",
        json!({
            "title": "медиатека",
            "page": "home",
            "accent": settings(state).accent,
            "root": state.root.display().to_string(),
            "dirs": dirs,
            "files": files
        }),
    )
}

async fn browse_page(state: &AppState, rel: &str) -> Response<Body> {
    let Some(rel) = clean_rel(rel) else {
        return text_response(StatusCode::BAD_REQUEST, "Некорректный путь");
    };
    let root = state.root.clone();
    let rel_for_task = rel.clone();
    let result = tokio::task::spawn_blocking(move || {
        let entries = list_dir(&root, &rel_for_task)?;
        let (dirs, files) = split_entries(entries);
        let (episodes, loose) = episodes_of(&root, &rel_for_task)?;
        Ok::<_, std::io::Error>((dirs, files, episodes, loose))
    })
    .await;
    let Ok(Ok((dirs, files, episodes, loose))) = result else {
        return text_response(StatusCode::NOT_FOUND, "Папка не найдена");
    };
    let title = title_snapshot(state).remove(&rel).unwrap_or_default();
    let name = if title.name.is_empty() {
        display_name(&rel)
    } else {
        title.name.clone()
    };
    let page_accent = normalize_hex(&title.accent).unwrap_or_else(|| settings(state).accent);
    let breadcrumbs = breadcrumb_items(state, &rel);
    render_page(
        state,
        "browse.html",
        json!({
            "title": name,
            "page": "browse",
            "accent": page_accent,
            "name": name,
            "year": title.year,
            "status": title.status,
            "desc": title.desc,
            "rating": title.rating,
            "rel": rel,
            "url": url_path(&rel),
            "breadcrumbs": breadcrumbs,
            "dirs": dirs,
            "files": files,
            "episodes": episodes,
            "loose": loose,
            "is_title": !episodes.is_empty()
        }),
    )
}

async fn watch_page(state: &AppState, rel: &str) -> Response<Body> {
    let Some(rel) = clean_rel(rel) else {
        return text_response(StatusCode::BAD_REQUEST, "Некорректный путь");
    };
    let root = state.root.clone();
    let task_rel = rel.clone();
    let result = tokio::task::spawn_blocking(move || {
        let path = safe_path(&root, &task_rel)?;
        if !path.is_file() {
            return Err(std::io::Error::from(std::io::ErrorKind::NotFound));
        }
        let parent = Path::new(&task_rel)
            .parent()
            .and_then(Path::to_str)
            .unwrap_or("");
        let (episodes, loose) = episodes_of(&root, parent)?;
        let subtitles = external_subtitles(&root, &task_rel);
        let external_audios = external_audio(&root, &task_rel);
        let info = probe_media(&path);
        Ok::<_, std::io::Error>((path, episodes, loose, subtitles, external_audios, info))
    })
    .await;
    let Ok(Ok((_path, episodes, loose, subtitles, external_audios, info))) = result else {
        return text_response(StatusCode::NOT_FOUND, "Видео не найдено");
    };

    let current = Entry {
        name: file_name(&rel),
        url: format!("/s/{}", url_path(&rel)),
        rel: rel.clone(),
        kind: "video".into(),
        is_dir: false,
        size: 0,
        size_text: String::new(),
        count: 0,
        cover: String::new(),
    };
    let mut ordered = episodes
        .iter()
        .flat_map(|ep| ep.files.clone())
        .collect::<Vec<_>>();
    ordered.extend(loose.clone());
    let position = ordered.iter().position(|entry| entry.rel == rel);
    let previous = position
        .and_then(|index| index.checked_sub(1))
        .and_then(|index| ordered.get(index));
    let next = position.and_then(|index| ordered.get(index + 1));
    let dir_rel = Path::new(&rel)
        .parent()
        .and_then(Path::to_str)
        .unwrap_or("");
    let crumbs = breadcrumb_items(state, dir_rel);
    let title = title_snapshot(state).remove(dir_rel).unwrap_or_default();
    let name = if title.name.is_empty() {
        display_name(dir_rel)
    } else {
        title.name
    };
    let page_accent = normalize_hex(&title.accent).unwrap_or_else(|| settings(state).accent);
    let is_hevc = info.video_codec.eq_ignore_ascii_case("hevc")
        || current.name.to_lowercase().contains("hevc")
        || current.name.to_lowercase().contains("x265")
        || current.name.to_lowercase().contains("h265");
    render_page(
        state,
        "watch.html",
        json!({
            "title": file_name(&rel),
            "page": "watch",
            "accent": page_accent,
            "name": name,
            "breadcrumbs": crumbs,
            "file": file_name(&rel),
            "rel": rel,
            "url": url_path(&current.rel),
            "next_url": next.map(|entry| format!("/w/{}", url_path(&entry.rel))).unwrap_or_default(),
            "previous_url": previous.map(|entry| format!("/w/{}", url_path(&entry.rel))).unwrap_or_default(),
            "episodes": episodes,
            "loose": loose,
            "subtitles": subtitles,
            "embedded_subtitles": info.subtitle_tracks,
            "audio_tracks": info.audio_tracks,
            "japanese_audio": japanese_audio(&info.audio_tracks),
            "external_audios": external_audios,
            "duration": info.duration,
            // Нет ffmpeg — встроенные озвучки берём через /atrack/ и играем
            // отдельным <audio>. Шаблон выберет адрес по этому флагу.
            "native_audio": !ffmpeg_available(),
            "is_hevc": is_hevc
        }),
    )
}

async fn comic_reader(state: &AppState, rel: &str) -> Response<Body> {
    let Some(rel) = clean_rel(rel) else {
        return text_response(StatusCode::BAD_REQUEST, "Некорректный путь");
    };
    let root = state.root.clone();
    let task_rel = rel.clone();
    let result = tokio::task::spawn_blocking(move || comic_pages(&root, &task_rel)).await;
    let Ok(Ok(pages)) = result else {
        return render_page(
            state,
            "comic_error.html",
            json!({
                "title": "архив не читается",
                "page": "comic",
                "accent": settings(state).accent,
                "name": display_name(&rel),
                "url": url_path(&rel),
                "parent_url": url_path(Path::new(&rel).parent().and_then(Path::to_str).unwrap_or(""))
            }),
        );
    };
    if pages.is_empty() {
        return text_response(StatusCode::NOT_FOUND, "В архиве нет изображений");
    }
    let count = pages.len();
    render_page(
        state,
        "comic.html",
        json!({
            "title": display_name(&rel),
            "page": "comic",
            "accent": settings(state).accent,
            "name": display_name(&rel),
            "url": url_path(&rel),
            "count": count,
            "pages": pages.iter().enumerate().map(|(index, page)| json!({
                "index": index,
                "src": format!("/cbz/{}?n={index}", url_path(&rel)),
                "alt": page
            })).collect::<Vec<_>>(),
            "parent_url": url_path(Path::new(&rel).parent().and_then(Path::to_str).unwrap_or(""))
        }),
    )
}

async fn search_page(state: &AppState, query: &str) -> Response<Body> {
    let query = query
        .split('&')
        .find_map(|part| {
            let (key, value) = part.split_once('=')?;
            (key == "q").then(|| decode_component(value))
        })
        .unwrap_or_default();
    let root = state.root.clone();
    let search = query.clone();
    let hits = tokio::task::spawn_blocking(move || search_dirs(&root, &search, 300))
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default();
    let titles = title_snapshot(state);
    let mut hits = hits;
    for hit in &mut hits {
        if let Some(title) = titles.get(&hit.rel).filter(|title| !title.name.is_empty()) {
            hit.name = title.name.clone();
        }
    }
    render_page(
        state,
        "search.html",
        json!({
            "title": "поиск",
            "page": "search",
            "accent": settings(state).accent,
            "query": query,
            "hits": hits
        }),
    )
}

/// Публичное JSON API для Android-клиента Norka: только чтение медиатеки,
/// без ключа Belka и без HTML-вёрстки. Админка и /api/belka сюда не входят.
async fn api_browse(state: &AppState, query: &str) -> Response<Body> {
    let rel = query_value(query, "path").and_then(|path| clean_rel(&path)).unwrap_or_default();
    let root = state.root.clone();
    let task_rel = rel.clone();
    let titles = title_snapshot(state);
    // Акцент этой папки (админский) и акцент каждой записи: у папок цвет
    // свой, у файлов — цвет родительской папки. Клиент красит плитки им.
    let folder_accent = titles
        .get(&rel)
        .and_then(|title| normalize_hex(&title.accent))
        .unwrap_or_else(|| settings(state).accent);
    let global_accent = settings(state).accent;
    let result = tokio::task::spawn_blocking(move || {
        let mut entries = list_dir(&root, &task_rel)?;
        for entry in &mut entries {
            if let Some(title) = titles.get(&entry.rel).filter(|title| !title.name.is_empty()) {
                entry.name = title.name.clone();
            }
        }
        Ok::<_, std::io::Error>((entries, titles))
    })
    .await;
    match result {
        Ok(Ok((entries, titles))) => {
            let items: Vec<Json> = entries
                .into_iter()
                .map(|entry| {
                    let own = normalize_hex(titles.get(&entry.rel).map(|t| t.accent.as_str()).unwrap_or(""));
                    let accent = own.or_else(|| {
                        if entry.is_dir {
                            None
                        } else {
                            Path::new(&entry.rel)
                                .parent()
                                .and_then(Path::to_str)
                                .and_then(|parent| titles.get(parent))
                                .and_then(|title| normalize_hex(&title.accent))
                        }
                    }).unwrap_or_else(|| global_accent.clone());
                    json!({
                        "name": entry.name,
                        "rel": entry.rel,
                        "kind": entry.kind,
                        "is_dir": entry.is_dir,
                        "size_text": entry.size_text,
                        "count": entry.count,
                        "cover": entry.cover,
                        "url": entry.url,
                        "accent": accent,
                    })
                })
                .collect();
            json_response(StatusCode::OK, json!({"path": rel, "items": items, "accent": folder_accent}))
        }
        _ => text_response(StatusCode::NOT_FOUND, "Папка не найдена"),
    }
}

async fn api_media(state: &AppState, query: &str) -> Response<Body> {
    let Some(rel) = query_value(query, "path").and_then(|path| clean_rel(&path)) else {
        return text_response(StatusCode::BAD_REQUEST, "Не указан файл");
    };
    let root = state.root.clone();
    let task_rel = rel.clone();
    let result = tokio::task::spawn_blocking(move || {
        let path = safe_path(&root, &task_rel)?;
        if !path.is_file() {
            return Err(std::io::Error::from(std::io::ErrorKind::NotFound));
        }
        let kind = media_kind(&task_rel).unwrap_or("file");
        let info = probe_media(&path);
        let parent = Path::new(&task_rel).parent().and_then(Path::to_str).unwrap_or("");
        let (episodes, loose) = episodes_of(&root, parent).unwrap_or_default();
        let external_subtitles = external_subtitles(&root, &task_rel);
        let external_audios = external_audio(&root, &task_rel);
        let pages = if kind == "comic" {
            comic_pages(&root, &task_rel).map(|pages| pages.len()).unwrap_or(0)
        } else {
            0
        };
        Ok::<_, std::io::Error>((kind, info, episodes, loose, pages, external_subtitles, external_audios))
    })
    .await;
    match result {
        Ok(Ok((kind, info, episodes, _loose, pages, external_subtitles, external_audios))) => {
            let adjacent: Vec<Json> = episodes
                .iter()
                .flat_map(|episode| &episode.files)
                .map(|file| json!({"name": file.name, "rel": file.rel, "kind": file.kind}))
                .collect();
            json_response(
                StatusCode::OK,
                json!({
                    "rel": rel,
                    "kind": kind,
                    "file_url": format!("/f/{}", url_path(&rel)),
                    "stream_url": format!("/s/{}", url_path(&rel)),
                    "duration": info.duration,
                    "page_count": pages,
                    "audio_tracks": info.audio_tracks,
                    "subtitle_tracks": info.subtitle_tracks,
                    "external_subtitles": external_subtitles,
                    "external_audios": external_audios,
                    "japanese_audio": japanese_audio(&info.audio_tracks),
                    "native_audio": !ffmpeg_available(),
                    "siblings": adjacent,
                }),
            )
        }
        _ => text_response(StatusCode::NOT_FOUND, "Файл не найден"),
    }
}

async fn api_search(state: &AppState, query: &str) -> Response<Body> {
    let needle = query_value(query, "q").unwrap_or_default();
    let root = state.root.clone();
    let search = needle.clone();
    let hits = tokio::task::spawn_blocking(move || search_dirs(&root, &search, 300)).await;
    match hits {
        Ok(Ok(hits)) => {
            let items: Vec<Json> = hits
                .into_iter()
                .map(|hit| json!({"name": hit.name, "rel": hit.rel, "kind": hit.kind, "is_dir": hit.is_dir, "url": hit.url}))
                .collect();
            json_response(StatusCode::OK, json!({"q": needle, "items": items}))
        }
        _ => json_response(StatusCode::INTERNAL_SERVER_ERROR, json!({"error": "Поиск недоступен"})),
    }
}

/// Индекс музыки: полный обход флешки на каждый запрос — секунды работы
/// на роутере, и первое открытие на телефоне висело именно на нём.
/// Держим результат в памяти две минуты: библиотека меняется не чаще.
static MUSIC_CACHE: OnceLock<StdMutex<Option<(u64, Vec<Json>)>>> = OnceLock::new();

async fn music_index(root: PathBuf) -> Response<Body> {
    let cache = MUSIC_CACHE.get_or_init(|| StdMutex::new(None));
    let now = std::time::SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    if let Ok(guard) = cache.lock() {
        if let Some((stamp, tracks)) = guard.as_ref() {
            if now.saturating_sub(*stamp) < 120 {
                return json_response(StatusCode::OK, json!({"tracks": tracks.clone()}));
            }
        }
    }
    let root_for_scan = root.clone();
    let result = tokio::task::spawn_blocking(move || scan_music(&root_for_scan)).await;
    match result {
        Ok(Ok(tracks)) => {
            if let Ok(mut guard) = cache.lock() {
                *guard = Some((now, tracks.clone()));
            }
            json_response(StatusCode::OK, json!({"tracks": tracks}))
        }
        _ => json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"error": "Не удалось прочитать медиатеку"}),
        ),
    }
}

static REMUX_ERR_LOGGED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

async fn serve_media(
    root: PathBuf,
    rel: String,
    is_stream: bool,
    query: String,
    cache_limit_mb: u64,
    method: &Method,
    headers: &HeaderMap,
) -> Response<Body> {
    let Some(rel) = clean_rel(&rel) else {
        return text_response(StatusCode::BAD_REQUEST, "Некорректный путь");
    };
    let source = match safe_path(&root, &rel) {
        Ok(path) if path.is_file() => path,
        _ => return text_response(StatusCode::NOT_FOUND, "Файл не найден"),
    };
    let path = if is_stream {
        let requested_audio =
            query_value(&query, "a").and_then(|value| value.parse::<usize>().ok());
        let external_audio = query_value(&query, "af").and_then(|path| clean_rel(&path));
        let track_switch = requested_audio.is_some() || external_audio.is_some();
        let ext = source
            .extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let needs_mp4 = matches!(ext.as_str(), "mkv" | "avi" | "m2ts" | "ts" | "wmv" | "flv")
            || requested_audio.is_some()
            || external_audio.is_some();
        if needs_mp4 && ffmpeg_available() {
            let root_for_work = root.clone();
            let rel_for_work = rel.clone();
            match tokio::task::spawn_blocking(move || {
                remux_for_browser(
                    &root_for_work,
                    &rel_for_work,
                    requested_audio,
                    external_audio.as_deref(),
                    cache_limit_mb,
                )
            })
            .await
            {
                Ok(Ok(path)) => path,
                Ok(Err(error)) => {
                    if REMUX_ERR_LOGGED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 20 {
                        eprintln!("Norka: remux copy {rel}: {error}; отдаю оригинал");
                    }
                    if track_switch {
                        return text_response(
                            StatusCode::UNSUPPORTED_MEDIA_TYPE,
                            "Не удалось собрать выбранную аудиодорожку без перекодирования.",
                        );
                    }
                    source
                }
                Err(error) => {
                    if REMUX_ERR_LOGGED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 20 {
                        eprintln!("Norka: remux task {rel}: {error}; отдаю оригинал");
                    }
                    source
                }
            }
        } else if track_switch {
            return text_response(StatusCode::UNSUPPORTED_MEDIA_TYPE, "Для этой озвучки нужен FFmpeg.");
        } else {
            source
        }
    } else {
        source
    };
    serve_file_path(path, method, headers).await
}

fn japanese_audio(tracks: &[TrackInfo]) -> Option<usize> {
    tracks.iter().find(|track| {
        matches!(track.language.to_ascii_lowercase().split('-').next(), Some("jpn" | "ja" | "jap"))
            || track.label.to_lowercase().contains("japanese")
            || track.label.to_lowercase().contains("япон")
    }).map(|track| track.index)
}

/// Создаёт кэшированный MP4 без перекодирования. Это только remux: декодер
/// видео не запускается, поэтому роутер не пережимает HEVC в реальном времени.
fn remux_for_browser(
    root: &Path,
    rel: &str,
    requested_audio: Option<usize>,
    external_audio: Option<&str>,
    cache_limit_mb: u64,
) -> std::io::Result<PathBuf> {
    let source = safe_path(root, rel)?;
    let metadata = fs::metadata(&source)?;
    let cache_limit_bytes = cache_limit_mb.saturating_mul(1024 * 1024);
    if metadata.len() > cache_limit_bytes {
        return Err(std::io::Error::other(format!(
            "размер файла {} превышает лимит remux {} MiB",
            metadata.len(),
            cache_limit_mb
        )));
    }
    let info = probe_media(&source);
    if info.video_codec.is_empty() {
        return Err(std::io::Error::other(
            "ffprobe не смог определить видеодорожку",
        ));
    }

    let selected_audio = if let Some(index) = requested_audio {
        if !info.audio_tracks.iter().any(|track| track.index == index) {
            return Err(std::io::Error::other("аудиодорожка не найдена"));
        }
        Some(index)
    } else {
        japanese_audio(&info.audio_tracks).or_else(|| info.audio_tracks.first().map(|track| track.index))
    };
    let external = external_audio
        .map(|path| safe_path(root, path))
        .transpose()?;
    if external.as_ref().is_some_and(|path| !path.is_file()) {
        return Err(std::io::Error::from(std::io::ErrorKind::NotFound));
    }

    let modified_ns = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let selection = if let Some(path) = external_audio {
        format!("external:{path}")
    } else {
        format!(
            "audio:{}",
            selected_audio.map_or_else(|| "none".into(), |index| index.to_string())
        )
    };
    let cache_key = stable_hash(&format!(
        "audio-v2|{}|{}|{}|{}",
        rel,
        metadata.len(),
        modified_ns,
        selection
    ));

    let root = fs::canonicalize(root)?;
    let cache_dir = root.join(".norka-cache").join("remux");
    fs::create_dir_all(&cache_dir)?;
    let cache_dir = fs::canonicalize(cache_dir)?;
    if !cache_dir.starts_with(&root) {
        return Err(std::io::Error::other(
            "кэш remux вышел за пределы медиатеки",
        ));
    }
    let output = cache_dir.join(format!("{cache_key}.mp4"));
    if let Some(cached) = valid_cache_file(&output, &root) {
        return Ok(cached);
    }

    let lock = remux_lock_for(&cache_key);
    let _guard = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(cached) = valid_cache_file(&output, &root) {
        return Ok(cached);
    }
    let temporary = cache_dir.join(format!("{cache_key}.part"));
    let _ = fs::remove_file(&temporary);

    let mut command = Command::new("ffmpeg");
    command
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y", "-i"])
        .arg(&source);
    if let Some(audio) = &external {
        command.arg("-i").arg(audio);
    }
    command.args(["-map", "0:v:0?"]);
    if external.is_some() {
        command.args(["-map", "1:a:0?"]);
    } else if let Some(index) = selected_audio {
        // В нативном режиме index — номер дорожки MKV, а ffmpeg -map 0:N
        // ждёт порядковый индекс потока в файле.
        let ffmpeg_index = if info.matroska_track_numbers {
            info.stream_index_of.get(&index).copied().unwrap_or(index)
        } else { index };
        command.args(["-map", &format!("0:{ffmpeg_index}?")]);
    } else {
        command.args(["-an"]);
    }
    command.args(["-c:v", "copy"]);
    let copy_audio = external.is_none() && info.audio_tracks.iter().any(|track| {
        Some(track.index) == selected_audio && matches!(track.codec.as_str(), "aac" | "mp3")
    });
    if copy_audio {
        command.args(["-c:a", "copy"]);
    } else {
        command.args(["-c:a", "aac", "-ac", "2", "-b:a", "160k"]);
    }
    command.args([
        "-map_metadata",
        "-1",
        "-sn",
        "-dn",
        "-movflags",
        "+faststart",
    ]);
    if info.video_codec.eq_ignore_ascii_case("hevc") {
        command.args(["-tag:v", "hvc1"]);
    }
    command.args(["-f", "mp4"]).arg(&temporary);

    let result = command.output()?;
    if !result.status.success() {
        let _ = fs::remove_file(&temporary);
        let error = String::from_utf8_lossy(&result.stderr);
        return Err(std::io::Error::other(format!(
            "ffmpeg stream-copy remux: {}",
            error.chars().take(500).collect::<String>()
        )));
    }
    if fs::metadata(&temporary)?.len() == 0 {
        let _ = fs::remove_file(&temporary);
        return Err(std::io::Error::other("ffmpeg создал пустой MP4"));
    }
    fs::rename(&temporary, &output)?;
    prune_remux_cache(&cache_dir, &output, cache_limit_bytes);
    Ok(output)
}

fn valid_cache_file(path: &Path, root: &Path) -> Option<PathBuf> {
    let metadata = fs::symlink_metadata(path).ok()?;
    if metadata.file_type().is_symlink() || !metadata.is_file() || metadata.len() == 0 {
        return None;
    }
    let canonical = fs::canonicalize(path).ok()?;
    canonical.starts_with(root).then_some(canonical)
}

fn prune_remux_cache(cache_dir: &Path, keep: &Path, limit_bytes: u64) {
    let Ok(entries) = fs::read_dir(cache_dir) else {
        return;
    };
    let mut files = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if path == keep || !path.extension().is_some_and(|ext| ext == "mp4") {
                return None;
            }
            let metadata = entry.metadata().ok()?;
            Some((path, metadata.len(), metadata.modified().ok()))
        })
        .collect::<Vec<_>>();
    let mut total = fs::metadata(keep)
        .map(|metadata| metadata.len())
        .unwrap_or(0);
    for (_, size, _) in &files {
        total = total.saturating_add(*size);
    }
    if total <= limit_bytes {
        return;
    }
    files.sort_by_key(|(_, _, modified)| *modified);
    for (path, size, _) in files {
        if total <= limit_bytes {
            break;
        }
        if fs::remove_file(path).is_ok() {
            total = total.saturating_sub(size);
        }
    }
}

fn stable_hash(value: &str) -> String {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in value.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

async fn serve_file_path(path: PathBuf, method: &Method, headers: &HeaderMap) -> Response<Body> {
    let mut file = match tokio::fs::File::open(&path).await {
        Ok(file) => file,
        Err(_) => return text_response(StatusCode::NOT_FOUND, "Файл не найден"),
    };
    let Ok(metadata) = file.metadata().await else {
        return text_response(StatusCode::NOT_FOUND, "Файл не найден");
    };
    let total = metadata.len();
    let range = match parse_range(headers, total) {
        Ok(range) => range,
        Err(()) => {
            let mut response =
                text_response(StatusCode::RANGE_NOT_SATISFIABLE, "Недопустимый диапазон");
            response.headers_mut().insert(
                header::CONTENT_RANGE,
                HeaderValue::from_str(&format!("bytes */{total}")).unwrap(),
            );
            return response;
        }
    };
    // ETag по размеру и mtime: браузер с If-Range после паузы/перемотки
    // просит ровно тот кусок, и сервер отвечает 206 актуальным содержимым,
    // а не молча шлёт не тот диапазон. Не совпал If-Range — отдаём файл целиком.
    let etag = format!(
        "\"{total}-{}\"",
        metadata.modified().ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let if_range_ok = match headers.get(header::IF_RANGE) {
        None => true,
        Some(value) => value.to_str().map(|value| value.trim() == etag).unwrap_or(false),
    };
    let (start, end, partial) = if if_range_ok {
        range.unwrap_or((0, total.saturating_sub(1), false))
    } else {
        (0, total.saturating_sub(1), false)
    };
    let length = if total == 0 { 0 } else { end - start + 1 };
    let content_type = mime_guess::from_path(&path).first_or_octet_stream();
    let mut builder = Response::builder()
        .header(header::CONTENT_TYPE, content_type.as_ref())
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::ETAG, etag)
        .header(header::CONTENT_LENGTH, length.to_string())
        .header(header::CACHE_CONTROL, "private, max-age=60");
    if partial {
        builder = builder.status(StatusCode::PARTIAL_CONTENT).header(
            header::CONTENT_RANGE,
            format!("bytes {start}-{end}/{total}"),
        );
    }
    if method == Method::HEAD || total == 0 {
        return builder.body(Body::empty()).unwrap();
    }
    if file.seek(SeekFrom::Start(start)).await.is_err() {
        return text_response(StatusCode::INTERNAL_SERVER_ERROR, "Не удалось открыть файл");
    }
    // Большие чанки: с медленной USB-флешки поток из мелких чтений
    // душит перемотку и возобновление после паузы.
    let stream = ReaderStream::with_capacity(file.take(length), 256 * 1024);
    builder
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| empty_response(StatusCode::INTERNAL_SERVER_ERROR))
}

async fn stream_zip(root: PathBuf, rel: String) -> Response<Body> {
    let Some(rel) = clean_rel(&rel) else {
        return text_response(StatusCode::BAD_REQUEST, "Некорректный путь");
    };
    if safe_path(&root, &rel).is_err() {
        return text_response(StatusCode::NOT_FOUND, "Папка не найдена");
    }

    // Потоковый ZIP не складывает гигабайты видео ни в RAM, ни во временный
    // файл роутера: архиватор передаёт фрагменты прямо HTTP-ответу.
    let (sender, receiver) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(4);
    tokio::task::spawn_blocking(move || {
        if let Err(error) = write_zip(&root, &rel, sender.clone()) {
            let _ = sender.blocking_send(Err(error));
        }
    });
    let stream = ReceiverStream::new(receiver);
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/zip")
        .header(
            header::CONTENT_DISPOSITION,
            "attachment; filename=\"media.zip\"",
        )
        .body(Body::from_stream(stream))
        .unwrap()
}

fn write_zip(
    root: &Path,
    rel: &str,
    sender: tokio::sync::mpsc::Sender<Result<Bytes, std::io::Error>>,
) -> std::io::Result<()> {
    let selected = safe_path(root, rel)?;
    let zip_root = selected.parent().unwrap_or(&selected).to_path_buf();
    let mut writer = ZipWriter::new_stream(ChannelWriter { sender });
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    let mut stack = vec![selected.clone()];
    while let Some(path) = stack.pop() {
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) if !metadata.file_type().is_symlink() => metadata,
            _ => continue,
        };
        if metadata.is_dir() {
            let entries = match fs::read_dir(&path) {
                Ok(entries) => entries,
                Err(_) => continue,
            };
            for entry in entries.flatten() {
                if entry.file_name().to_string_lossy().starts_with('.') {
                    continue;
                }
                stack.push(entry.path());
            }
            continue;
        }
        let relative = path
            .strip_prefix(&zip_root)
            .map_err(std::io::Error::other)?;
        let archive_name = relative.to_string_lossy().replace('\\', "/");
        writer
            .start_file(archive_name, options)
            .map_err(std::io::Error::other)?;
        let mut file = fs::File::open(&path)?;
        std::io::copy(&mut file, &mut writer)?;
    }
    writer.finish().map_err(std::io::Error::other)?;
    Ok(())
}

struct ChannelWriter {
    sender: tokio::sync::mpsc::Sender<Result<Bytes, std::io::Error>>,
}

impl Write for ChannelWriter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.sender
            .blocking_send(Ok(Bytes::copy_from_slice(data)))
            .map_err(|_| {
                std::io::Error::new(std::io::ErrorKind::BrokenPipe, "клиент закрыл соединение")
            })?;
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn parse_range(headers: &HeaderMap, total: u64) -> Result<Option<(u64, u64, bool)>, ()> {
    let Some(value) = headers.get(header::RANGE) else {
        return Ok(None);
    };
    let value = value.to_str().map_err(|_| ())?;
    let spec = value.strip_prefix("bytes=").ok_or(())?;
    if spec.contains(',') {
        // Несколько диапазонов не поддерживаем: по RFC сервер вправе
        // проигнорировать Range и отдать файл целиком — так надёжнее,
        // чем 416, на который часть плееров встаёт намертво.
        return Ok(None);
    }
    if total == 0 {
        return Err(());
    }
    let (start, end) = spec.split_once('-').ok_or(())?;
    let (start, end) = if start.is_empty() {
        let suffix = end.parse::<u64>().map_err(|_| ())?;
        if suffix == 0 {
            return Err(());
        }
        (total.saturating_sub(suffix), total - 1)
    } else {
        let start = start.parse::<u64>().map_err(|_| ())?;
        let end = if end.is_empty() {
            total - 1
        } else {
            end.parse::<u64>().map_err(|_| ())?
        };
        (start, end.min(total - 1))
    };
    if start >= total || start > end {
        return Err(());
    }
    Ok(Some((start, end, true)))
}

async fn comic_info(root: PathBuf, rel: &str) -> Response<Body> {
    let Some(rel) = clean_rel(rel) else {
        return text_response(StatusCode::BAD_REQUEST, "Некорректный путь");
    };
    let result = tokio::task::spawn_blocking(move || comic_pages(&root, &rel)).await;
    match result {
        Ok(Ok(pages)) => json_response(
            StatusCode::OK,
            json!({"count": pages.len(), "pages": pages}),
        ),
        _ => text_response(StatusCode::NOT_FOUND, "Архив не найден"),
    }
}

async fn comic_page(root: PathBuf, rel: &str, query: &str) -> Response<Body> {
    let Some(rel) = clean_rel(rel) else {
        return text_response(StatusCode::BAD_REQUEST, "Некорректный путь");
    };
    let page = query
        .split('&')
        .find_map(|part| {
            let (key, value) = part.split_once('=')?;
            (key == "n").then(|| value.parse::<usize>().ok()).flatten()
        })
        .unwrap_or(0);
    let result = tokio::task::spawn_blocking(move || read_comic_page(&root, &rel, page)).await;
    match result {
        Ok(Ok((mime, data))) => Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, mime)
            .header(header::CACHE_CONTROL, "public, max-age=86400")
            .body(Body::from(data))
            .unwrap(),
        _ => text_response(StatusCode::NOT_FOUND, "Страница не найдена"),
    }
}

async fn subtitle_response(root: PathBuf, query: &str) -> Response<Body> {
    let styled = query_value(query, "format").as_deref() == Some("ass");
    let external = query_value(query, "f").and_then(|path| clean_rel(&path));
    let embedded = query_value(query, "p")
        .and_then(|path| clean_rel(&path))
        .zip(query_value(query, "i").and_then(|index| index.parse::<usize>().ok()));
    if external.is_none() && embedded.is_none() {
        return text_response(StatusCode::BAD_REQUEST, "Некорректный путь субтитров");
    }
    let result = tokio::task::spawn_blocking(move || {
        if let Some(rel) = external {
            load_external_subtitle(&root, &rel, styled)
        } else {
            let (rel, index) = embedded.expect("checked above");
            if styled { extract_styled_subtitle(&root, &rel, index) }
            else { extract_embedded_subtitle(&root, &rel, index) }
        }
    })
    .await;
    match result {
        // Не-ASS ответ дополнительно чистим от override-тегов: ffmpeg-конверсия
        // часть из них пропускает в WebVTT как обычный текст ({\\blur…}).
        Ok(Ok(text)) => Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, if styled { "text/plain; charset=utf-8" } else { "text/vtt; charset=utf-8" })
            .header(header::CACHE_CONTROL, "private, max-age=3600")
            .body(Body::from(if styled { text } else { subs::strip_override_tags(&text) }))
            .unwrap(),
        _ => text_response(StatusCode::NOT_FOUND, "Субтитры не найдены"),
    }
}

/// Отдаёт озвучку, извлечённую изнутри файла.
///
/// Зачем отдельная ручка. Раньше выбор встроенной дорожки шёл через
/// `/s/...?a=N`, а это перекладывание контейнера силами ffmpeg. Если ffmpeg
/// нет — ответ 415, и плеер просто умирал. Здесь дорожка вынимается нативно
/// и отдаётся как обычный аудиофайл, который играется вторым `<audio>`,
/// синхронно с приглушённым видео.
async fn audio_track_response(root: PathBuf, query: &str, headers: &HeaderMap) -> Response<Body> {
    let Some(rel) = query_value(query, "p").and_then(|path| clean_rel(&path)) else {
        return text_response(StatusCode::BAD_REQUEST, "Не указан файл");
    };
    let Some(number) = query_value(query, "i").and_then(|value| value.parse::<u64>().ok()) else {
        return text_response(StatusCode::BAD_REQUEST, "Не указана дорожка");
    };
    let result =
        tokio::task::spawn_blocking(move || extract_audio_track(&root, &rel, number)).await;
    match result {
        Ok(Ok(path)) => serve_file_path(path, &Method::GET, headers).await,
        Ok(Err(error)) => text_response(StatusCode::UNSUPPORTED_MEDIA_TYPE, &error.to_string()),
        Err(_) => text_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Не удалось извлечь аудиодорожку",
        ),
    }
}

fn extract_styled_subtitle(root: &Path, rel: &str, index: usize) -> std::io::Result<String> {
    let source = safe_path(root, rel)?;
    // Кэш на диске: styled ASS раньше пересобирался полным сканом файла
    // на каждый запрос — отсюда долгое первое включение субтитров.
    let cache_path = (|| {
        let metadata = fs::metadata(&source).ok()?;
        let modified_ns = metadata.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_nanos();
        let root_abs = fs::canonicalize(root).ok()?;
        let dir = root_abs.join(".norka-cache").join("subs-styled");
        if !dir.starts_with(&root_abs) { return None; }
        fs::create_dir_all(&dir).ok()?;
        let path = dir.join(format!("{}.ass", stable_hash(&format!("v1|{rel}|{}|{modified_ns}|{index}", metadata.len()))));
        Some(path)
    })();
    if let Some(path) = &cache_path {
        if let Ok(text) = fs::read_to_string(path) {
            if text.contains("Dialogue:") { return Ok(text); }
        }
    }
    let info = probe_media(&source);
    if !info.matroska_track_numbers
        && let Ok(output) = Command::new("ffmpeg")
            .args(["-nostdin", "-v", "error", "-i"]).arg(&source)
            .args(["-map", &format!("0:{index}"), "-c:s", "copy", "-f", "ass", "pipe:1"])
            .output()
        && output.status.success()
        && !output.stdout.is_empty()
        && output.stdout.len() <= 8 * 1024 * 1024
    {
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    let text = mkv::styled_subtitles(&source, matroska_subtitle_number(&source, &info, index)?);
    if let Ok(text) = &text {
        if let Some(path) = &cache_path {
            let temporary = path.with_extension("ass.part");
            if fs::write(&temporary, text).is_ok() {
                let _ = fs::rename(&temporary, path);
            }
        }
    }
    text
}

fn load_external_subtitle(root: &Path, rel: &str, styled: bool) -> std::io::Result<String> {
    let path = safe_path(root, rel)?;
    let metadata = fs::metadata(&path)?;
    if metadata.len() > 2 * 1024 * 1024 {
        return Err(std::io::Error::other("файл субтитров слишком большой"));
    }
    let bytes = fs::read(&path)?;
    let text = String::from_utf8_lossy(&bytes)
        .trim_start_matches('\u{feff}')
        .to_owned();
    if text.trim_start().starts_with("WEBVTT") {
        return Ok(text);
    }
    let ext = Path::new(rel)
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if styled {
        return if matches!(ext.as_str(), "ass" | "ssa") { Ok(text) }
            else { Err(std::io::Error::other("субтитры не в формате ASS/SSA")) };
    }
    if ext == "srt" {
        let cues = text
            .lines()
            .map(|line| {
                if line.contains("-->") {
                    line.replace(',', ".")
                } else {
                    line.to_owned()
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        return Ok(format!("WEBVTT\n\n{cues}"));
    }
    if ext == "ass" || ext == "ssa" {
        // ASS/SSA разбираем сами. Раньше здесь вызывался ffmpeg с muxer
        // webvtt, а в урезанной сборке на роутере его нет — из-за этого
        // .ass «не работали» вообще, без единой ошибки в интерфейсе.
        return Ok(subs::to_webvtt(&text, &ext));
    }
    Err(std::io::Error::other(
        "поддерживаются только VTT, SRT, ASS и SSA",
    ))
}

fn extract_embedded_subtitle(root: &Path, rel: &str, index: usize) -> std::io::Result<String> {
    let source = safe_path(root, rel)?;
    let info = probe_media(&source);
    let subtitle = info
        .subtitle_tracks
        .iter()
        .find(|track| track.index == index && track.text)
        .ok_or_else(|| std::io::Error::other("встроенные растровые субтитры не поддерживаются"))?;
    let metadata = fs::metadata(&source)?;
    let modified_ns = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let root = fs::canonicalize(root)?;
    let cache_dir = root.join(".norka-cache").join("subs");
    fs::create_dir_all(&cache_dir)?;
    let cache_dir = fs::canonicalize(cache_dir)?;
    if !cache_dir.starts_with(&root) {
        return Err(std::io::Error::other(
            "кэш субтитров вышел за пределы медиатеки",
        ));
    }
    let output_path = cache_dir.join(format!(
        "{}.vtt",
        stable_hash(&format!(
            "v3|{rel}|{}|{modified_ns}|{}|{}",
            metadata.len(),
            subtitle.index,
            info.matroska_track_numbers,
        ))
    ));
    if output_path.is_file()
        && let Ok(text) = fs::read_to_string(&output_path)
        && text.starts_with("WEBVTT")
    {
        return Ok(text);
    }
    let lock = REMUX_LOCK.get_or_init(|| StdMutex::new(()));
    let _guard = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if output_path.is_file()
        && let Ok(text) = fs::read_to_string(&output_path)
        && text.starts_with("WEBVTT")
    {
        return Ok(text);
    }

    // Для Matroska текстовые дорожки разбираем нативно всегда: ffmpeg-
    // конверсия в WebVTT часть ASS-тегов ({\\blur…} и т.п.) пропускает
    // буквально, и они оказываются текстом на экране. ffmpeg остаётся
    // запасным путём только для немагросочных контейнеров (MP4 и т.п.).
    let native_first = mkv::is_matroska(&source)
        && matches!(subtitle.codec.as_str(), "ass" | "ssa" | "subrip" | "webvtt" | "text");
    // ffmpeg принимает индекс потока, а нативный разбор — номер дорожки MKV.
    // Не передаём номер дорожки в -map: там он может выбрать чужой поток.
    let converted = (!info.matroska_track_numbers && !native_first).then(|| Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(&source)
        .args([
            "-map",
            &format!("0:{}", subtitle.index),
            "-vn",
            "-an",
            "-f",
            "webvtt",
            "pipe:1",
        ])
        .output());
    let text = match converted {
        Some(Ok(result)) if result.status.success() && !result.stdout.is_empty() => {
            if result.stdout.len() > 8 * 1024 * 1024 {
                return Err(std::io::Error::other("субтитры слишком большие"));
            }
            let mut text = String::from_utf8_lossy(&result.stdout)
                .trim_start_matches('\u{feff}')
                .to_owned();
            if !text.starts_with("WEBVTT") {
                text.insert_str(0, "WEBVTT\n\n");
            }
            text
        }
        _ => {
            let number = matroska_subtitle_number(&source, &info, subtitle.index)?;
            let cues = mkv::subtitle_cues(&source, number)?;
            if cues.is_empty() {
                return Err(std::io::Error::other("в дорожке нет текста"));
            }
            subs::cues_to_vtt(&cues)
        }
    };
    let temporary = output_path.with_extension("vtt.part");
    fs::write(&temporary, &text)?;
    fs::rename(temporary, output_path)?;
    Ok(text)
}

/// Есть ли на устройстве рабочий ffmpeg.
///
/// Спрашиваем один раз за запуск: на роутере каждый запуск процесса — это
/// заметная работа, а ответ за время жизни службы не меняется.
static FFMPEG_AVAILABLE: OnceLock<bool> = OnceLock::new();

fn ffmpeg_available() -> bool {
    *FFMPEG_AVAILABLE.get_or_init(|| {
        Command::new("ffmpeg")
            .args(["-hide_banner", "-version"])
            .output()
            .map(|out| out.status.success())
            .unwrap_or(false)
    })
}

/// Разбор MKV своими силами → та же структура, что давал ffprobe.
///
/// Номер дорожки MKV используется как «индекс»: в нативном режиме другого
/// нумерования нет, и все последующие запросы (/sub/, /atrack/) идут с ним.
fn probe_native_matroska(path: &Path) -> std::io::Result<MediaInfo> {
    let native = mkv::probe(path)?;
    let mut info = MediaInfo {
        duration: native.duration,
        video_codec: native.video_codec.clone(),
        audio_tracks: Vec::new(),
        subtitle_tracks: Vec::new(),
        matroska_track_numbers: true,
        stream_index_of: native.tracks.iter().enumerate()
            .map(|(ordinal, track)| (track.number as usize, ordinal))
            .collect(),
    };
    // Для подписи считаем порядковый номер среди дорожек своего типа, а не
    // номер дорожки внутри MKV: иначе получалось «Дорожка 5» там, где у
    // человека первая озвучка.
    let (mut audio_no, mut subtitle_no) = (0usize, 0usize);
    for track in &native.tracks {
        match track.kind {
            mkv::KIND_AUDIO => {
                let label = track_label(
                    &track.language,
                    &track.name,
                    &track.codec,
                    audio_no,
                );
                audio_no += 1;
                info.audio_tracks.push(TrackInfo {
                    index: track.number as usize,
                    label,
                    language: track.language.clone(),
                    codec: track.codec.clone(),
                    text: false,
                });
            }
            mkv::KIND_SUBTITLE => {
                let label = track_label(
                    &track.language,
                    &track.name,
                    &track.codec,
                    subtitle_no,
                );
                subtitle_no += 1;
                info.subtitle_tracks.push(TrackInfo {
                    index: track.number as usize,
                    label,
                    language: track.language.clone(),
                    codec: track.codec.clone(),
                    text: track.text,
                });
            }
            _ => {}
        }
    }
    Ok(info)
}

/// Сопоставляет сквозной индекс ffprobe с номером дорожки Matroska.
fn matroska_subtitle_number(source: &Path, info: &MediaInfo, index: usize) -> std::io::Result<u64> {
    if !mkv::is_matroska(source) {
        return Err(std::io::Error::other(
            "для извлечения субтитров из этого контейнера нужен FFmpeg",
        ));
    }
    if info.matroska_track_numbers {
        return Ok(index as u64);
    }
    let ordinal = info.subtitle_tracks.iter().position(|track| track.index == index)
        .ok_or_else(|| std::io::Error::other("встроенная дорожка субтитров не найдена"))?;
    mkv::probe(source)?.subtitle_tracks().get(ordinal).filter(|track| track.text)
        .map(|track| track.number)
        .ok_or_else(|| std::io::Error::other("встроенная текстовая дорожка не найдена"))
}

/// Расширение файла кэша для извлечённой дорожки. Пусто — кодек, который
/// браузер не сыграет, и тогда сразу говорим об этом.
fn audio_cache_ext(codec: &str) -> Option<&'static str> {
    match codec {
        "aac" => Some("aac"),
        "mp3" => Some("mp3"),
        "flac" => Some("flac"),
        "opus" => Some("opus"),
        "ac3" | "eac3" | "dts" => Some("wav"),
        _ => None,
    }
}

/// Кладёт выбранную аудиодорожку в кэш рядом с медиатекой и возвращает путь.
///
/// Именно файл, а не поток: браузеру для перемотки нужны Range-запросы, а
/// отдавать их с генератора на лету — это лишний код и лишние сбои. Кэш
/// лежит в `.norka-cache/audio` и переиспользуется между запросами.
fn extract_audio_track(root: &Path, rel: &str, number: u64) -> std::io::Result<PathBuf> {
    let source = safe_path(root, rel)?;
    let metadata = fs::metadata(&source)?;
    let modified_ns = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();

    let probe = mkv::probe(&source)?;
    let track = probe
        .tracks
        .iter()
        .find(|track| track.number == number && track.kind == mkv::KIND_AUDIO)
        .ok_or_else(|| std::io::Error::other("аудиодорожка не найдена"))?;
    let ext = audio_cache_ext(&track.codec).ok_or_else(|| {
        std::io::Error::other(format!(
            "кодек {} браузер не декодирует — скачайте файл или перекодируйте его на компьютере",
            track.codec.to_uppercase()
        ))
    })?;

    let root = fs::canonicalize(root)?;
    let cache_dir = root.join(".norka-cache").join("audio");
    fs::create_dir_all(&cache_dir)?;
    let cache_dir = fs::canonicalize(cache_dir)?;
    if !cache_dir.starts_with(&root) {
        return Err(std::io::Error::other(
            "кэш озвучек вышел за пределы медиатеки",
        ));
    }
    let key = stable_hash(&format!(
        "extract-v3|{}|{}|{}|{}",
        rel,
        metadata.len(),
        modified_ns,
        number
    ));
    let output = cache_dir.join(format!("{key}.{ext}"));
    if output.is_file()
        && let Ok(cached) = fs::metadata(&output)
        && cached.len() > 0
    {
        return Ok(output);
    }

    // Лок по конкретному файлу кэша: извлечение разных дорожек не стоит в
    // очереди друг за другом, а одна и та же — не делается дважды.
    let lock = remux_lock_for(&key);
    let _guard = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if output.is_file()
        && let Ok(cached) = fs::metadata(&output)
        && cached.len() > 0
    {
        return Ok(output);
    }

    // Пишем потоком сразу в файл кэша: готовая дорожка в памяти не держится
    // (на роутере с 512 МБ RAM это был прямой путь к OOM-killer).
    let temporary = output.with_extension(format!("{ext}.part"));
    let write_result = (|| -> std::io::Result<()> {
        let file = fs::File::create(&temporary)?;
        let mut writer = std::io::BufWriter::with_capacity(256 * 1024, file);
        mkv::audio_stream_to_writer(&source, number, &mut writer)?;
        writer.flush()?;
        Ok(())
    })();
    if let Err(error) = write_result {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    fs::rename(&temporary, &output)?;
    Ok(output)
}

fn external_subtitles(root: &Path, video_rel: &str) -> Vec<Json> {
    let Ok(video) = safe_path(root, video_rel) else {
        return Vec::new();
    };
    let parent = video.parent().unwrap_or(root);
    let stem = video
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    let mut dirs = vec![parent.to_path_buf()];
    for folder in [
        "Subs",
        "subs",
        "Sub",
        "sub",
        "Subtitles",
        "subtitles",
        "RUS subs",
        "ENG subs",
        "RUS Subs",
        "ENG Subs",
    ] {
        let path = parent.join(folder);
        if path.is_dir() {
            dirs.push(path);
        }
    }
    let Ok(root) = fs::canonicalize(root) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for dir in dirs {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if !file_type.is_file() || file_type.is_symlink() {
                continue;
            }
            let path = entry.path();
            let ext = path
                .extension()
                .and_then(|value| value.to_str())
                .unwrap_or("")
                .to_owned();
            if !["srt", "vtt", "ass", "ssa"]
                .iter()
                .any(|supported| ext.eq_ignore_ascii_case(supported))
            {
                continue;
            }
            let name = path
                .file_name()
                .and_then(|value| value.to_str())
                .unwrap_or("")
                .to_owned();
            let sidecar_stem = Path::new(&name)
                .file_stem()
                .and_then(|value| value.to_str())
                .unwrap_or("")
                .to_owned();
            if sidecar_stem != stem
                && !sidecar_stem
                    .to_lowercase()
                    .starts_with(&(stem.to_lowercase() + "."))
            {
                continue;
            }
            let Ok(path) = fs::canonicalize(path) else {
                continue;
            };
            let Ok(rel) = path.strip_prefix(&root) else {
                continue;
            };
            let rel = rel.to_string_lossy().replace('\\', "/");
            let folder_label = dir
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let language = if folder_label.contains("rus") {
                Some("Русские")
            } else if folder_label.contains("eng") {
                Some("Английские")
            } else {
                None
            };
            let label = if let Some(language) = language {
                format!("{language} · {}", ext.to_uppercase())
            } else if sidecar_stem == stem {
                format!("Внешние · {}", ext.to_uppercase())
            } else {
                format!(
                    "{} · {}",
                    sidecar_stem
                        .trim_start_matches(stem)
                        .trim_start_matches('.'),
                    ext.to_uppercase()
                )
            };
            found.push(json!({
                "label": label,
                "rel": rel.clone(),
                "styled": ext.eq_ignore_ascii_case("ass") || ext.eq_ignore_ascii_case("ssa"),
                "url": format!("/sub/?f={}", url_path(&rel))
            }));
        }
    }
    found.sort_by(|a, b| {
        natural_cmp(
            a["label"].as_str().unwrap_or(""),
            b["label"].as_str().unwrap_or(""),
        )
    });
    found.truncate(8);
    found
}

fn external_audio(root: &Path, video_rel: &str) -> Vec<Json> {
    let Ok(video) = safe_path(root, video_rel) else {
        return Vec::new();
    };
    let parent = video.parent().unwrap_or(root);
    let video_stem = video
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    let episode = episode_number(video_stem);
    let Ok(root) = fs::canonicalize(root) else {
        return Vec::new();
    };
    let folders = [
        ("RUS sound", "Русская внешняя озвучка"),
        ("ENG sound", "Английская внешняя озвучка"),
        ("RUS Sound", "Русская внешняя озвучка"),
        ("ENG Sound", "Английская внешняя озвучка"),
        ("Audio", "Внешняя озвучка"),
        ("AudioTracks", "Внешняя озвучка"),
    ];
    let mut tracks = Vec::new();
    for (folder, label) in folders {
        let Ok(entries) = fs::read_dir(parent.join(folder)) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if !file_type.is_file() || file_type.is_symlink() {
                continue;
            }
            let path = entry.path();
            let ext = path
                .extension()
                .and_then(|ext| ext.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if !matches!(
                ext.as_str(),
                "mp3" | "m4a" | "aac" | "flac" | "opus" | "ogg" | "wav" | "ac3"
            ) {
                continue;
            }
            let stem = path
                .file_stem()
                .and_then(|name| name.to_str())
                .unwrap_or("")
                .to_owned();
            let same_name = stem.eq_ignore_ascii_case(video_stem)
                || stem
                    .to_ascii_lowercase()
                    .starts_with(&(video_stem.to_ascii_lowercase() + "."));
            let same_episode = episode.is_some() && episode_number(&stem) == episode;
            if !same_name && !same_episode {
                continue;
            }
            let Ok(path) = fs::canonicalize(path) else {
                continue;
            };
            let Ok(rel) = path.strip_prefix(&root) else {
                continue;
            };
            let rel = rel.to_string_lossy().replace('\\', "/");
            let filename = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or(&stem);
            tracks.push(json!({
                "label": format!("{label} · {filename}"),
                "rel": rel.clone(),
                "url": format!("/s/{}?af={}", url_path(video_rel), url_path(&rel)),
                "direct_url": format!("/f/{}", url_path(&rel)),
                "external": true
            }));
        }
    }
    tracks.sort_by(|a, b| {
        natural_cmp(
            a["label"].as_str().unwrap_or(""),
            b["label"].as_str().unwrap_or(""),
        )
    });
    tracks.truncate(12);
    tracks
}

fn query_value(query: &str, key: &str) -> Option<String> {
    query.split('&').find_map(|part| {
        let (name, value) = part.split_once('=')?;
        // '+' — это пробел в query (URLEncoder у клиентов): без замены
        // папка «Безоблачное завтра» искалась как «Безоблачное+завтра»
        // и не находилась. Настоящий плюс клиенты шлют как %2B.
        (name == key).then(|| percent_decode_str(&value.replace('+', " ")).decode_utf8_lossy().into_owned())
    })
}

async fn admin_login(state: AppState, body: &[u8]) -> Response<Body> {
    let fields = parse_form(body);
    let settings = settings(&state);
    let ok = fields
        .get("user")
        .is_some_and(|user| user == &settings.user)
        && fields
            .get("pass")
            .is_some_and(|pass| pass == &settings.pass);
    if ok {
        let session = random_token();
        let csrf = random_token();
        state.sessions.lock().await.insert(session.clone(), csrf);
        return Response::builder()
            .status(StatusCode::SEE_OTHER)
            .header(header::LOCATION, "/admin")
            .header(
                header::SET_COOKIE,
                format!(
                    "norka_session={session}; Path=/; HttpOnly; SameSite=Strict; Max-Age=86400"
                ),
            )
            .body(Body::empty())
            .unwrap();
    }
    render_page(
        &state,
        "adminlogin.html",
        json!({
            "title": "вход в админку",
            "page": "admin",
            "accent": settings.accent,
            "error": "неверный логин или пароль"
        }),
    )
}

async fn admin_page(state: &AppState, headers: &HeaderMap, saved: bool) -> Response<Body> {
    let Some((session, csrf)) = admin_session(state, headers).await else {
        return render_page(
            state,
            "adminlogin.html",
            json!({
                "title": "вход в админку",
                "page": "admin",
                "accent": settings(state).accent,
                "error": ""
            }),
        );
    };
    let current = settings(state);
    let titles = title_snapshot(state);
    let root = state.root.clone();
    let rows = tokio::task::spawn_blocking(move || title_rows(&root, &titles))
        .await
        .unwrap_or_default();
    render_page(
        state,
        "admin.html",
        json!({
            "title": "настройки",
            "page": "admin",
            "accent": current.accent,
            "user": current.user,
            "fx": current.fx,
            "trail": current.trail,
            "speed": current.speed,
            "density": current.density,
            "blur": current.blur,
            "csrf": csrf,
            "saved": saved,
            "session": session,
            "rows": rows
        }),
    )
}

async fn admin_save(state: AppState, headers: &HeaderMap, body: &[u8]) -> Response<Body> {
    let Some((_session, csrf)) = admin_session(&state, headers).await else {
        return text_response(StatusCode::UNAUTHORIZED, "Сначала войдите в админку");
    };
    let fields = parse_form(body);
    if fields.get("t") != Some(&csrf) {
        return text_response(StatusCode::FORBIDDEN, "Форма устарела. Обновите страницу.");
    }
    let mut current = settings(&state);
    if let Some(accent) = fields.get("accent") {
        current.accent = normalize_hex(accent).unwrap_or_else(|| "#ffffff".into());
    }
    if let Some(fx) = fields.get("fx") {
        current.fx = if [
            "",
            "blobs",
            "blood",
            "wind",
            "water",
            "waterfall",
            "scan",
            "ink",
            "neon",
            "none",
        ]
        .contains(&fx.as_str())
        {
            fx.clone()
        } else {
            "blood".into()
        };
    }
    if let Some(trail) = fields.get("trail") {
        current.trail = if ["", "blood", "spark", "ink", "none"].contains(&trail.as_str()) {
            trail.clone()
        } else {
            "blood".into()
        };
    }
    for (field, target) in [
        ("speed", &mut current.speed),
        ("density", &mut current.density),
        ("blur", &mut current.blur),
    ] {
        if let Some(value) = fields
            .get(field)
            .and_then(|value| value.parse::<i32>().ok())
        {
            *target = value.clamp(0, 100);
        }
    }
    if let Some(user) = fields
        .get("user")
        .map(|user| user.trim())
        .filter(|user| !user.is_empty())
    {
        current.user = user.chars().take(64).collect();
    }
    if let Some(pass) = fields.get("pass").filter(|pass| !pass.is_empty()) {
        current.pass = pass.chars().take(128).collect();
    }
    if save_settings(&state.data_dir, &current).is_err() {
        return text_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Не удалось сохранить настройки",
        );
    }
    if let Ok(mut settings) = state.settings.write() {
        *settings = current;
    }
    Response::builder()
        .status(StatusCode::SEE_OTHER)
        .header(header::LOCATION, "/admin?saved=1")
        .body(Body::empty())
        .unwrap()
}

async fn admin_save_title(state: AppState, headers: &HeaderMap, body: &[u8]) -> Response<Body> {
    let Some((_session, csrf)) = admin_session(&state, headers).await else {
        return text_response(StatusCode::UNAUTHORIZED, "Сначала войдите в админку");
    };
    let fields = parse_form(body);
    if fields.get("t") != Some(&csrf) {
        return text_response(StatusCode::FORBIDDEN, "Форма устарела. Обновите страницу.");
    }
    let Some(rel) = fields.get("rel").and_then(|rel| clean_rel(rel)) else {
        return text_response(StatusCode::BAD_REQUEST, "Некорректный путь папки");
    };
    if safe_path(&state.root, &rel).is_err() {
        return text_response(StatusCode::NOT_FOUND, "Папка не найдена");
    }
    let title = Title {
        name: fields
            .get("name")
            .cloned()
            .unwrap_or_default()
            .chars()
            .take(200)
            .collect(),
        year: fields
            .get("year")
            .cloned()
            .unwrap_or_default()
            .chars()
            .take(16)
            .collect(),
        status: fields
            .get("status")
            .cloned()
            .unwrap_or_default()
            .chars()
            .take(64)
            .collect(),
        desc: fields
            .get("desc")
            .cloned()
            .unwrap_or_default()
            .chars()
            .take(8000)
            .collect(),
        rating: fields
            .get("rating")
            .and_then(|value| value.parse::<i32>().ok())
            .unwrap_or(0)
            .clamp(0, 10),
        accent: fields
            .get("accent")
            .and_then(|value| normalize_hex(value))
            .unwrap_or_default(),
    };
    let mut titles = title_snapshot(&state);
    if title.name.is_empty()
        && title.year.is_empty()
        && title.status.is_empty()
        && title.desc.is_empty()
        && title.rating == 0
        && title.accent.is_empty()
    {
        titles.remove(&rel);
    } else {
        titles.insert(rel, title);
    }
    if save_titles(&state.data_dir, &titles).is_err() {
        return text_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Не удалось сохранить описание",
        );
    }
    if let Ok(mut current) = state.titles.write() {
        *current = titles;
    }
    Response::builder()
        .status(StatusCode::SEE_OTHER)
        .header(header::LOCATION, "/admin?saved=1")
        .body(Body::empty())
        .unwrap()
}

async fn admin_logout(state: AppState, headers: &HeaderMap, body: &[u8]) -> Response<Body> {
    if let Some((session, csrf)) = admin_session(&state, headers).await {
        if parse_form(body).get("t") == Some(&csrf) {
            state.sessions.lock().await.remove(&session);
        } else {
            return text_response(StatusCode::FORBIDDEN, "Форма устарела. Обновите страницу.");
        }
    }
    Response::builder()
        .status(StatusCode::SEE_OTHER)
        .header(header::LOCATION, "/admin")
        .header(
            header::SET_COOKIE,
            "norka_session=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0",
        )
        .body(Body::empty())
        .unwrap()
}

async fn admin_session(state: &AppState, headers: &HeaderMap) -> Option<(String, String)> {
    let cookie = headers.get(header::COOKIE)?.to_str().ok()?;
    let session = cookie
        .split(';')
        .filter_map(|pair| pair.trim().split_once('='))
        .find_map(|(name, value)| (name == "norka_session").then(|| value.to_owned()))?;
    let csrf = state.sessions.lock().await.get(&session).cloned()?;
    Some((session, csrf))
}

fn random_token() -> String {
    let mut bytes = [0u8; 24];
    if fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut bytes))
        .is_err()
    {
        // Админ-сессия не должна работать с предсказуемым токеном; если ОС
        // не дала криптографическую случайность, лучше завершиться явно.
        panic!("не удалось получить случайные байты из /dev/urandom");
    }
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn render_page(state: &AppState, name: &str, context: Json) -> Response<Body> {
    let active = settings(state);
    let mut context = context;
    if let Some(fields) = context.as_object_mut() {
        fields.entry("fx").or_insert_with(|| {
            json!(if active.fx.is_empty() {
                "blood"
            } else {
                &active.fx
            })
        });
        fields.entry("trail").or_insert_with(|| {
            json!(if active.trail.is_empty() {
                "blood"
            } else {
                &active.trail
            })
        });
        fields.entry("speed").or_insert_with(|| json!(active.speed));
        fields
            .entry("density")
            .or_insert_with(|| json!(active.density));
        fields.entry("blur").or_insert_with(|| json!(active.blur));
    }
    match state
        .templates
        .get_template(name)
        .and_then(|template| template.render(Serde(context)))
    {
        Ok(html) => Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
            .header(header::CACHE_CONTROL, "no-cache")
            .body(Body::from(html))
            .unwrap(),
        Err(error) => {
            eprintln!("Ошибка шаблона {name}: {error}");
            text_response(StatusCode::INTERNAL_SERVER_ERROR, "Ошибка страницы")
        }
    }
}

fn static_asset(name: &str) -> Response<Body> {
    let (mime, data): (&str, &'static [u8]) = match name {
        "style.css" => (
            "text/css; charset=utf-8",
            include_bytes!("../www/style.css"),
        ),
        "themes.css" => (
            "text/css; charset=utf-8",
            include_bytes!("../www/themes.css"),
        ),
        "player.js" => (
            "text/javascript; charset=utf-8",
            include_bytes!("../www/player.js"),
        ),
        "reader.js" => (
            "text/javascript; charset=utf-8",
            include_bytes!("../www/reader.js"),
        ),
        "music.js" => (
            "text/javascript; charset=utf-8",
            include_bytes!("../www/music.js"),
        ),
        "belka-sync.js" => (
            "text/javascript; charset=utf-8",
            include_bytes!("../www/belka-sync.js"),
        ),
        "ui.js" => (
            "text/javascript; charset=utf-8",
            include_bytes!("../www/ui.js"),
        ),
        "fx.js" => (
            "text/javascript; charset=utf-8",
            include_bytes!("../www/fx.js"),
        ),
        "admin.js" => (
            "text/javascript; charset=utf-8",
            include_bytes!("../www/admin.js"),
        ),
        "ass/subtitles-octopus.js" => ("text/javascript", include_bytes!("../www/ass/subtitles-octopus.js")),
        "ass/subtitles-octopus-worker.js" => ("text/javascript", include_bytes!("../www/ass/subtitles-octopus-worker.js")),
        "ass/subtitles-octopus-worker-legacy.js" => ("text/javascript", include_bytes!("../www/ass/subtitles-octopus-worker-legacy.js")),
        "ass/subtitles-octopus-worker.wasm" => ("application/wasm", include_bytes!("../www/ass/subtitles-octopus-worker.wasm")),
        "ass/Fallback.ttf" => ("font/ttf", include_bytes!("../www/ass/Fallback.ttf")),
        "ass/LICENSE" => ("text/plain; charset=utf-8", include_bytes!("../www/ass/LICENSE")),
        "ass/COPYRIGHT" => ("text/plain; charset=utf-8", include_bytes!("../www/ass/COPYRIGHT")),
        "ass/FONT-LICENSE" => ("text/plain; charset=utf-8", include_bytes!("../www/ass/FONT-LICENSE")),
        "ass/OXIDEAV-AC3-LICENSE" => ("text/plain; charset=utf-8", include_bytes!("../www/ass/OXIDEAV-AC3-LICENSE")),
        "ass/OXIDEAV-CORE-LICENSE" => ("text/plain; charset=utf-8", include_bytes!("../www/ass/OXIDEAV-CORE-LICENSE")),
        "ass/OXIDEAV-DTS-LICENSE" => ("text/plain; charset=utf-8", include_bytes!("../www/ass/OXIDEAV-DTS-LICENSE")),
        _ => return text_response(StatusCode::NOT_FOUND, "Файл не найден"),
    };
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, mime)
        .header(header::CACHE_CONTROL, "public, max-age=300")
        .body(Body::from(data))
        .unwrap()
}

fn list_dir(root: &Path, rel: &str) -> std::io::Result<Vec<Entry>> {
    let dir = safe_path(root, rel)?;
    let mut entries = Vec::new();
    for item in fs::read_dir(dir)? {
        let item = match item {
            Ok(item) => item,
            Err(_) => continue,
        };
        let name = item.file_name().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue;
        }
        if item
            .file_type()
            .map(|kind| kind.is_symlink())
            .unwrap_or(true)
        {
            continue;
        }
        let metadata = match item.metadata() {
            Ok(metadata) => metadata,
            Err(_) => continue,
        };
        let child_rel = if rel.is_empty() {
            name.clone()
        } else {
            format!("{rel}/{name}")
        };
        if metadata.is_dir() {
            let count = count_media(root, &child_rel, 2);
            let cover_name = [
                "poster.jpg",
                "poster.png",
                "cover.jpg",
                "cover.png",
                "folder.jpg",
                "folder.png",
                "fanart.jpg",
                "thumb.jpg",
            ]
            .into_iter()
            .find(|file| safe_path(root, &format!("{child_rel}/{file}")).is_ok());
            entries.push(Entry {
                name: name.replace('_', " "),
                url: format!("/b/{}", url_path(&child_rel)),
                rel: child_rel.clone(),
                kind: "folder".into(),
                is_dir: true,
                size: 0,
                size_text: format!("{count} файлов"),
                count,
                cover: cover_name
                    .map(|file| format!("/f/{}/{}", url_path(&child_rel), url_path(file)))
                    .unwrap_or_default(),
            });
        } else if let Some(kind) = media_kind(&name) {
            entries.push(Entry {
                name: name.clone(),
                url: match kind {
                    "video" => format!("/w/{}", url_path(&child_rel)),
                    "comic" => format!("/c/{}", url_path(&child_rel)),
                    _ => format!("/f/{}", url_path(&child_rel)),
                },
                rel: child_rel,
                kind: kind.into(),
                is_dir: false,
                size: metadata.len(),
                size_text: human_size(metadata.len()),
                count: 0,
                cover: String::new(),
            });
        }
    }
    entries.sort_by(|a, b| match (a.is_dir, b.is_dir) {
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
        _ => natural_cmp(&a.name, &b.name),
    });
    Ok(entries)
}

fn split_entries(entries: Vec<Entry>) -> (Vec<Entry>, Vec<Entry>) {
    let mut dirs = Vec::new();
    let mut files = Vec::new();
    for entry in entries {
        if entry.is_dir {
            dirs.push(entry);
        } else {
            files.push(entry);
        }
    }
    (dirs, files)
}

fn episodes_of(root: &Path, rel: &str) -> std::io::Result<(Vec<Episode>, Vec<Entry>)> {
    let entries = list_dir(root, rel)?;
    let mut episodes: HashMap<usize, Vec<Entry>> = HashMap::new();
    let mut loose = Vec::new();
    for entry in entries.into_iter().filter(|entry| entry.kind == "video") {
        if let Some(number) = episode_number(&entry.name) {
            episodes.entry(number).or_default().push(entry);
        } else {
            loose.push(entry);
        }
    }
    let mut episodes = episodes
        .into_iter()
        .map(|(number, mut files)| {
            files.sort_by(|a, b| natural_cmp(&a.name, &b.name));
            Episode { number, files }
        })
        .collect::<Vec<_>>();
    episodes.sort_by_key(|episode| episode.number);
    loose.sort_by(|a, b| natural_cmp(&a.name, &b.name));
    Ok((episodes, loose))
}

fn scan_music(root: &Path) -> std::io::Result<Vec<Json>> {
    let mut tracks = Vec::new();
    let mut stack = vec![PathBuf::new()];
    while let Some(rel_dir) = stack.pop() {
        let abs_dir = safe_path(root, rel_dir.to_str().unwrap_or(""))?;
        let entries = match fs::read_dir(abs_dir) {
            Ok(entries) => entries,
            Err(_) => continue,
        };
        for item in entries.flatten() {
            let name = item.file_name().to_string_lossy().to_string();
            if name.starts_with('.') {
                continue;
            }
            if item
                .file_type()
                .map(|kind| kind.is_symlink())
                .unwrap_or(true)
            {
                continue;
            }
            let child = rel_dir.join(&name);
            if item.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
                if stack.len() < 64 {
                    stack.push(child);
                }
                continue;
            }
            if !matches!(
                Path::new(&name)
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase()
                    .as_str(),
                "mp3" | "flac" | "m4a" | "aac" | "opus" | "ogg" | "oga" | "wav"
            ) {
                continue;
            }
            let rel = child.to_string_lossy().replace('\\', "/");
            let artist = child
                .parent()
                .and_then(Path::file_name)
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_default();
            tracks.push(json!({
                "name": Path::new(&name).file_stem().unwrap_or_default().to_string_lossy(),
                "file": name,
                "artist": artist,
                "url": format!("/f/{}", url_path(&rel)),
                "rel": rel
            }));
            if tracks.len() >= 5000 {
                break;
            }
        }
        if tracks.len() >= 5000 {
            break;
        }
    }
    tracks.sort_by(|a, b| {
        natural_cmp(
            a["name"].as_str().unwrap_or(""),
            b["name"].as_str().unwrap_or(""),
        )
    });
    Ok(tracks)
}

fn count_media(root: &Path, rel: &str, max_depth: usize) -> usize {
    // Корень канонизируем один раз, дальше идём по именам из read_dir:
    // они не могут содержать '/', traversal тут невозможен, а прежний
    // safe_path (canonicalize) на каждую папку стоил лишних сисколлов
    // на каждый показ каталога.
    let Ok(root_abs) = fs::canonicalize(root) else {
        return 0;
    };
    let mut count = 0;
    let mut stack = vec![(root_abs.join(rel), 0usize)];
    while let Some((abs, depth)) = stack.pop() {
        let Ok(entries) = fs::read_dir(&abs) else {
            continue;
        };
        for item in entries.flatten() {
            let name = item.file_name().to_string_lossy().to_string();
            if name.starts_with('.') {
                continue;
            }
            if item
                .file_type()
                .map(|kind| kind.is_symlink())
                .unwrap_or(true)
            {
                continue;
            }
            let child = abs.join(&name);
            if item.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
                if depth < max_depth {
                    stack.push((child, depth + 1));
                }
            } else if media_kind(child.file_name().and_then(|n| n.to_str()).unwrap_or("")).is_some()
            {
                count += 1;
            }
        }
    }
    count
}

fn search_dirs(root: &Path, query: &str, limit: usize) -> std::io::Result<Vec<Entry>> {
    if query.trim().is_empty() {
        return Ok(Vec::new());
    }
    let q = query.to_lowercase();
    let mut found = HashMap::new();
    let mut stack = vec![PathBuf::new()];
    while let Some(dir) = stack.pop() {
        let abs = match safe_path(root, dir.to_str().unwrap_or("")) {
            Ok(path) => path,
            Err(_) => continue,
        };
        let items = match fs::read_dir(abs) {
            Ok(items) => items,
            Err(_) => continue,
        };
        for item in items.flatten() {
            let name = item.file_name().to_string_lossy().to_string();
            if name.starts_with('.') {
                continue;
            }
            if item
                .file_type()
                .map(|kind| kind.is_symlink())
                .unwrap_or(true)
            {
                continue;
            }
            let child = dir.join(&name);
            if item.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
                if stack.len() < 10000 {
                    stack.push(child);
                }
            } else if media_kind(&name).is_some() && name.to_lowercase().contains(&q) {
                let parent = child.parent().unwrap_or(Path::new(""));
                let rel = parent.to_string_lossy().replace('\\', "/");
                found.entry(rel.clone()).or_insert_with(|| Entry {
                    name: display_name(&rel),
                    rel: rel.clone(),
                    url: format!("/b/{}", url_path(&rel)),
                    kind: "folder".into(),
                    is_dir: true,
                    size: 0,
                    size_text: String::new(),
                    count: 0,
                    cover: String::new(),
                });
            }
            if found.len() >= limit {
                break;
            }
        }
        if found.len() >= limit {
            break;
        }
    }
    let mut result = found.into_values().collect::<Vec<_>>();
    result.sort_by(|a, b| natural_cmp(&a.name, &b.name));
    Ok(result)
}

fn comic_pages(root: &Path, rel: &str) -> std::io::Result<Vec<String>> {
    let path = safe_path(root, rel)?;
    let file = fs::File::open(path)?;
    let mut archive = ZipArchive::new(file).map_err(std::io::Error::other)?;
    let mut names = (0..archive.len())
        .filter_map(|index| {
            let file = archive.by_index(index).ok()?;
            let name = file.name().ok()?.into_owned();
            if file.is_dir() || name.starts_with("__MACOSX/") {
                return None;
            }
            let base = Path::new(&name).file_name()?.to_string_lossy();
            if base.starts_with("._") {
                return None;
            }
            is_image(&name).then_some(name)
        })
        .collect::<Vec<_>>();
    names.sort_by(|a, b| natural_cmp(a, b));
    Ok(names
        .into_iter()
        .map(|name| {
            Path::new(&name)
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string()
        })
        .collect())
}

fn read_comic_page(
    root: &Path,
    rel: &str,
    page: usize,
) -> std::io::Result<(&'static str, Vec<u8>)> {
    let path = safe_path(root, rel)?;
    let file = fs::File::open(path)?;
    let mut archive = ZipArchive::new(file).map_err(std::io::Error::other)?;
    let mut names = (0..archive.len())
        .filter_map(|index| {
            let file = archive.by_index(index).ok()?;
            let name = file.name().ok()?.into_owned();
            if file.is_dir() || name.starts_with("__MACOSX/") {
                return None;
            }
            is_image(&name).then_some((index, name))
        })
        .collect::<Vec<_>>();
    names.sort_by(|a, b| natural_cmp(&a.1, &b.1));
    let (index, name) = names
        .get(page)
        .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound))?;
    let mut file = archive.by_index(*index).map_err(std::io::Error::other)?;
    if file.size() > 64 * 1024 * 1024 {
        return Err(std::io::Error::other("страница архива слишком большая"));
    }
    let mut data = Vec::new();
    file.read_to_end(&mut data)?;
    let mime = mime_guess::from_path(name)
        .first_or_octet_stream()
        .to_string();
    let static_mime = match mime.as_str() {
        "image/jpeg" => "image/jpeg",
        "image/png" => "image/png",
        "image/webp" => "image/webp",
        "image/gif" => "image/gif",
        "image/avif" => "image/avif",
        "image/bmp" => "image/bmp",
        _ => "application/octet-stream",
    };
    Ok((static_mime, data))
}

fn safe_path(root: &Path, rel: &str) -> std::io::Result<PathBuf> {
    let root = fs::canonicalize(root)?;
    let mut joined = root.clone();
    if !rel.is_empty() {
        for component in Path::new(rel).components() {
            match component {
                Component::Normal(part) => {
                    let name = part.to_string_lossy();
                    if name.starts_with('.') {
                        return Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
                    }
                    joined.push(part);
                }
                _ => return Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied)),
            }
        }
    }
    let canonical = fs::canonicalize(joined)?;
    if canonical != root && !canonical.starts_with(&root) {
        return Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
    }
    Ok(canonical)
}

fn clean_rel(rel: &str) -> Option<String> {
    let rel = rel.trim_matches('/').replace('\\', "/");
    if rel.is_empty() {
        return Some(String::new());
    }
    if rel
        .split('/')
        .any(|part| part.is_empty() || part == "." || part == ".." || part.starts_with('.'))
    {
        return None;
    }
    Some(rel)
}

fn decode_url_path(path: &str) -> String {
    path.split('/')
        .map(decode_component)
        .collect::<Vec<_>>()
        .join("/")
}

fn decode_component(value: &str) -> String {
    percent_decode_str(&value.replace('+', " "))
        .decode_utf8_lossy()
        .into_owned()
}

fn url_path(path: impl AsRef<str>) -> String {
    path.as_ref()
        .split('/')
        .map(|part| utf8_percent_encode(part, PATH_SEGMENT).to_string())
        .collect::<Vec<_>>()
        .join("/")
}

fn media_kind(name: &str) -> Option<&'static str> {
    match Path::new(name)
        .extension()?
        .to_str()?
        .to_ascii_lowercase()
        .as_str()
    {
        "mp4" | "mkv" | "webm" | "avi" | "mov" | "m4v" | "ts" | "m2ts" | "wmv" | "flv" | "mpg"
        | "mpeg" => Some("video"),
        "mp3" | "flac" | "m4a" | "aac" | "opus" | "ogg" | "oga" | "wav" => Some("audio"),
        "jpg" | "jpeg" | "png" | "webp" | "gif" | "avif" | "bmp" => Some("image"),
        "cbz" => Some("comic"),
        _ => None,
    }
}

fn is_image(name: &str) -> bool {
    matches!(
        Path::new(name)
            .extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or("")
            .to_ascii_lowercase()
            .as_str(),
        "jpg" | "jpeg" | "png" | "webp" | "gif" | "avif" | "bmp"
    )
}

fn episode_number(name: &str) -> Option<usize> {
    let lower = name.to_lowercase();
    let chars = lower.char_indices().collect::<Vec<_>>();
    let mut marker_end = None;
    for (index, (byte, ch)) in chars.iter().enumerate() {
        if *ch == 'e'
            && chars
                .get(index + 1)
                .is_some_and(|(_, next)| next.is_ascii_digit())
        {
            marker_end = Some(*byte + 1);
            break;
        }
        if lower[*byte..].starts_with("ep") {
            marker_end = Some(*byte + 2);
            break;
        }
    }
    if let Some(start) = marker_end {
        let digits = lower[start..].trim_start_matches(|c: char| !c.is_ascii_digit());
        if let Ok(number) = digits
            .chars()
            .take_while(char::is_ascii_digit)
            .collect::<String>()
            .parse()
        {
            return Some(number);
        }
    }
    let digits = name
        .chars()
        .skip_while(|ch| !ch.is_ascii_digit())
        .take_while(char::is_ascii_digit)
        .collect::<String>();
    digits.parse().ok().filter(|number| *number > 0)
}

fn probe_media(path: &Path) -> MediaInfo {
    let Ok(metadata) = fs::metadata(path) else {
        return MediaInfo::default();
    };
    let modified_ns = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let key = path.to_path_buf();

    let cache = PROBE_CACHE.get_or_init(|| StdMutex::new(HashMap::new()));
    if let Ok(cache) = cache.lock()
        && let Some(entry) = cache.get(&key)
        && entry.size == metadata.len()
        && entry.modified_ns == modified_ns
    {
        return entry.info.clone();
    }

    // Matroska разбираем нативно первым: тогда index дорожек — номера
    // дорожек MKV, и они же нужны /atrack и /sub нативно. Раньше при
    // живом ffprobe index был порядковым номером потока, и /atrack
    // отвечал 415 «дорожка не найдена» на роутере с ffprobe без ffmpeg.
    if mkv::is_matroska(path)
        && let Ok(native) = probe_native_matroska(path)
        && (!native.video_codec.is_empty() || !native.audio_tracks.is_empty() || !native.subtitle_tracks.is_empty())
    {
        let info = native;
        if let Ok(mut cache) = cache.lock() {
            if cache.len() >= 256 { cache.clear(); }
            cache.insert(key, ProbeCacheEntry { size: metadata.len(), modified_ns, info: info.clone() });
        }
        return info;
    }

    // ffprobe читает только заголовки/индекс контейнера: видео не декодирует.
    // Кэшируем результат по размеру и mtime, чтобы не сканировать флешку
    // повторно при каждом переключении серии или аудиодорожки.
    let output = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration:stream=index,codec_type,codec_name:stream_tags=language,title",
            "-of",
            "json",
        ])
        .arg(path)
        .output();
    let mut info = MediaInfo::default();
    if let Ok(output) = output
        && output.status.success()
        && let Ok(value) = serde_json::from_slice::<Json>(&output.stdout)
    {
        info.duration = value["format"]["duration"]
            .as_str()
            .and_then(|duration| duration.parse().ok())
            .unwrap_or_default();
        if let Some(streams) = value["streams"].as_array() {
            for stream in streams {
                let index = stream["index"].as_u64().unwrap_or_default() as usize;
                let codec = stream["codec_name"]
                    .as_str()
                    .unwrap_or("unknown")
                    .to_owned();
                let language = stream["tags"]["language"].as_str().unwrap_or("").to_owned();
                let title = stream["tags"]["title"].as_str().unwrap_or("").to_owned();
                let label = track_label(&language, &title, &codec, index);
                match stream["codec_type"].as_str().unwrap_or("") {
                    "video" if info.video_codec.is_empty() => info.video_codec = codec,
                    "audio" => info.audio_tracks.push(TrackInfo {
                        index,
                        label,
                        language,
                        codec,
                        text: false,
                    }),
                    "subtitle" => {
                        let text = matches!(
                            codec.as_str(),
                            "subrip" | "ass" | "ssa" | "webvtt" | "mov_text" | "text"
                        );
                        info.subtitle_tracks.push(TrackInfo {
                            index,
                            label,
                            language,
                            codec,
                            text,
                        });
                    }
                    _ => {}
                }
            }
        }
    }
    // ffprobe нет, или он не смог прочитать файл: разбираем MKV сами.
    // Без этого списки дорожек были пустыми, и в интерфейсе не появлялось
    // ни выбора озвучек, ни встроенных субтитров.
    if info.video_codec.is_empty()
        && info.audio_tracks.is_empty()
        && info.subtitle_tracks.is_empty()
        && mkv::is_matroska(path)
        && let Ok(native) = probe_native_matroska(path)
    {
        info = native;
    }
    if let Ok(mut cache) = cache.lock() {
        if cache.len() >= 256 {
            cache.clear();
        }
        cache.insert(
            key,
            ProbeCacheEntry {
                size: metadata.len(),
                modified_ns,
                info: info.clone(),
            },
        );
    }
    info
}

fn track_label(language: &str, title: &str, codec: &str, index: usize) -> String {
    let language = match language.to_ascii_lowercase().as_str() {
        "ru" | "rus" => "Русская".to_owned(),
        "en" | "eng" => "Английская".to_owned(),
        "ja" | "jpn" => "Японская".to_owned(),
        "" | "und" => String::new(),
        _ => language.to_owned(),
    };
    let name = if !title.trim().is_empty() {
        title.trim().to_owned()
    } else {
        format!("Дорожка {}", index + 1)
    };
    if language.is_empty() {
        format!("{name} · {}", codec.to_uppercase())
    } else {
        format!("{language} · {name} · {}", codec.to_uppercase())
    }
}

fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (a, b) = (a.to_lowercase(), b.to_lowercase());
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        let ca = a.as_bytes()[i];
        let cb = b.as_bytes()[j];
        if ca.is_ascii_digit() && cb.is_ascii_digit() {
            let (si, sj) = (i, j);
            while i < a.len() && a.as_bytes()[i].is_ascii_digit() {
                i += 1;
            }
            while j < b.len() && b.as_bytes()[j].is_ascii_digit() {
                j += 1;
            }
            let na = a[si..i].trim_start_matches('0').parse::<u64>().unwrap_or(0);
            let nb = b[sj..j].trim_start_matches('0').parse::<u64>().unwrap_or(0);
            if na != nb {
                return na.cmp(&nb);
            }
        } else {
            if ca != cb {
                return ca.cmp(&cb);
            }
            i += 1;
            j += 1;
        }
    }
    a.len().cmp(&b.len())
}

fn display_name(rel: &str) -> String {
    let base = Path::new(rel)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("медиатека");
    base.replace('_', " ")
}

fn breadcrumb_items(state: &AppState, rel: &str) -> Vec<Json> {
    let titles = title_snapshot(state);
    let mut accumulated = String::new();
    rel.split('/')
        .filter(|part| !part.is_empty())
        .map(|part| {
            if !accumulated.is_empty() {
                accumulated.push('/');
            }
            accumulated.push_str(part);
            let name = titles
                .get(&accumulated)
                .map(|title| title.name.trim())
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| part.replace('_', " "));
            json!({
                "name": name,
                "url": format!("/b/{}", url_path(&accumulated))
            })
        })
        .collect()
}

fn file_name(rel: &str) -> String {
    Path::new(rel)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(rel)
        .to_owned()
}

fn human_size(size: u64) -> String {
    // Единица выбирается по числу делений, поэтому "Б" входит в таблицу:
    // раньше индекс сдвигался на шаг и 3 МБ печатались как «3.0 ГБ».
    const UNITS: [&str; 5] = ["Б", "КБ", "МБ", "ГБ", "ТБ"];
    let mut value = size as f64;
    let mut index = 0;
    while value >= 1024.0 && index < UNITS.len() - 1 {
        value /= 1024.0;
        index += 1;
    }
    if index == 0 {
        format!("{size} Б")
    } else {
        format!("{value:.1} {}", UNITS[index])
    }
}

fn read_settings(data_dir: &Path) -> Settings {
    let mut result = fs::read(data_dir.join("settings.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Settings>(&bytes).ok())
        .unwrap_or_default();
    result.accent = normalize_hex(&result.accent).filter(|accent| accent != "#ff3355")
        .unwrap_or_else(|| "#ffffff".into());
    if result.fx == "blood" { result.fx = "none".into(); }
    if result.trail == "blood" { result.trail = "none".into(); }
    if result.user.trim().is_empty() {
        result.user = Settings::default().user;
    }
    if result.pass.is_empty() {
        result.pass = Settings::default().pass;
    }
    if ![
        "",
        "blobs",
        "blood",
        "wind",
        "water",
        "waterfall",
        "scan",
        "ink",
        "neon",
        "none",
    ]
    .contains(&result.fx.as_str())
    {
        result.fx = "blood".into();
    }
    if !["", "blood", "spark", "ink", "none"].contains(&result.trail.as_str()) {
        result.trail = "blood".into();
    }
    result.speed = result.speed.clamp(0, 100);
    result.density = result.density.clamp(0, 100);
    result.blur = result.blur.clamp(0, 100);
    result
}

fn read_titles(data_dir: &Path) -> HashMap<String, Title> {
    let mut titles = fs::read(data_dir.join("titles.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<HashMap<String, Title>>(&bytes).ok())
        .unwrap_or_default();
    for title in titles.values_mut() {
        title.accent = normalize_hex(&title.accent).filter(|accent| accent != "#ff3355").unwrap_or_default();
        title.rating = title.rating.clamp(0, 10);
    }
    titles
}

fn settings(state: &AppState) -> Settings {
    state.settings.read().map(|s| s.clone()).unwrap_or_default()
}

fn title_snapshot(state: &AppState) -> HashMap<String, Title> {
    state
        .titles
        .read()
        .map(|titles| titles.clone())
        .unwrap_or_default()
}

fn save_titles(data_dir: &Path, titles: &HashMap<String, Title>) -> std::io::Result<()> {
    let bytes = serde_json::to_vec_pretty(titles).map_err(std::io::Error::other)?;
    let path = data_dir.join("titles.json");
    let temporary = data_dir.join("titles.json.tmp");
    fs::write(&temporary, bytes)?;
    fs::rename(temporary, path)
}

fn title_rows(root: &Path, titles: &HashMap<String, Title>) -> Vec<Json> {
    let mut rows = Vec::new();
    let mut stack = vec![(String::new(), 0usize)];
    while let Some((rel, depth)) = stack.pop() {
        let Ok(entries) = list_dir(root, &rel) else {
            continue;
        };
        let (dirs, files) = split_entries(entries);
        if files.iter().any(|entry| entry.kind == "video") {
            let title = titles.get(&rel).cloned().unwrap_or_default();
            let fallback = display_name(&rel);
            rows.push(json!({
                "rel": rel,
                "url": format!("/b/{}", url_path(&rel)),
                "name": if title.name.is_empty() { fallback.clone() } else { title.name.clone() },
                "name_custom": title.name,
                "year": title.year,
                "status": title.status,
                "desc": title.desc,
                "rating": title.rating,
                "accent": title.accent
            }));
        }
        if depth < 5 {
            for dir in dirs {
                stack.push((dir.rel, depth + 1));
            }
        }
    }
    rows.sort_by(|a, b| {
        natural_cmp(
            a["name"].as_str().unwrap_or(""),
            b["name"].as_str().unwrap_or(""),
        )
    });
    rows
}

fn parse_form(body: &[u8]) -> HashMap<String, String> {
    String::from_utf8_lossy(body)
        .split('&')
        .filter_map(|part| {
            let (key, value) = part.split_once('=')?;
            Some((decode_component(key), decode_component(value)))
        })
        .collect()
}

fn save_settings(data_dir: &Path, settings: &Settings) -> std::io::Result<()> {
    let bytes = serde_json::to_vec_pretty(settings).map_err(std::io::Error::other)?;
    let path = data_dir.join("settings.json");
    let temporary = data_dir.join("settings.json.tmp");
    fs::write(&temporary, bytes)?;
    fs::rename(temporary, path)
}

fn normalize_hex(value: &str) -> Option<String> {
    let raw = value.trim().trim_start_matches('#');
    let expanded = if raw.len() == 3 {
        raw.chars().flat_map(|ch| [ch, ch]).collect::<String>()
    } else {
        raw.to_owned()
    };
    if expanded.len() != 6 || !expanded.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    Some(format!("#{}", expanded.to_ascii_lowercase()))
}

fn json_response(status: StatusCode, body: Json) -> Response<Body> {
    let bytes = serde_json::to_vec(&body).unwrap_or_else(|_| b"{}".to_vec());
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
        .body(Body::from(bytes))
        .unwrap()
}

fn text_response(status: StatusCode, text: &str) -> Response<Body> {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .body(Body::from(text.to_owned()))
        .unwrap()
}

fn empty_response(status: StatusCode) -> Response<Body> {
    Response::builder()
        .status(status)
        .body(Body::empty())
        .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_validation_rejects_traversal_and_hidden_files() {
        assert_eq!(
            clean_rel("Аниме/Ковбой Бибоп/01.mkv"),
            Some("Аниме/Ковбой Бибоп/01.mkv".into())
        );
        assert_eq!(clean_rel("../etc/passwd"), None);
        assert_eq!(clean_rel("folder/.secret"), None);
        assert_eq!(clean_rel("a//b"), None);
    }

    #[test]
    fn natural_sort_orders_episode_numbers() {
        assert_eq!(natural_cmp("EP2.mkv", "EP10.mkv"), Ordering::Less);
    }

    #[test]
    fn range_parser_handles_open_and_suffix_ranges() {
        let mut headers = HeaderMap::new();
        headers.insert(header::RANGE, HeaderValue::from_static("bytes=10-"));
        assert_eq!(parse_range(&headers, 100), Ok(Some((10, 99, true))));
        headers.insert(header::RANGE, HeaderValue::from_static("bytes=-5"));
        assert_eq!(parse_range(&headers, 100), Ok(Some((95, 99, true))));
    }

    #[test]
    fn uci_ipv6_wildcard_short_form_is_accepted() {
        assert_eq!(
            parse_listen_addr(":8080", DEFAULT_PORT).unwrap(),
            "[::]:8080".parse::<SocketAddr>().unwrap()
        );
    }

    #[test]
    fn yggdrasil_sources_are_detected_for_admin_filtering() {
        assert!(is_yggdrasil("200:da75::1".parse().unwrap()));
        assert!(is_yggdrasil("201:ffff::1".parse().unwrap()));
        assert!(!is_yggdrasil("2a0a:340::1".parse().unwrap()));
        assert!(!is_yggdrasil("192.168.1.1".parse().unwrap()));
    }
}
