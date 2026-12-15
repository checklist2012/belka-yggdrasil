//! API для Belka.
//!
//! Это замена прежней интеграции «вставь Norka в iframe»: Belka больше не
//! открывает сайт Norka целиком, а спрашивает у этого модуля, какие папки есть
//! в медиатеке и кто сейчас смотрит трансляцию. Состояние трансляций живёт
//! здесь же — Norka владеет медиафайлами, значит она и знает, что и с какой
//! секунды играет.
//!
//! Всё под `/api/belka/…`, обычный JSON, без cookies: сервисы общаются внутри
//! роутера. Наружу этот префикс не публикуется (см. firewall в установщике),
//! но одной сети мало — префикс живёт на том же порту, что и публичная
//! медиатека, поэтому каждый запрос обязан нести ключ в заголовке
//! `X-Belka-Key`. Ключ берётся из `NORKA_BELKA_KEY` или из
//! `/etc/tlswrap/belka-api.key` (его создаёт установщик). Нет ключа — API
//! закрыт, а не открыт.
//!
//!   GET  /api/belka/health
//!   GET  /api/belka/folders
//!   GET  /api/belka/browse?path=Manga/One-Punch-Man
//!   GET  /api/belka/sessions?conversation=12
//!   POST /api/belka/sessions                    {title, rel, kind, host_id, host_name, conversation, server}
//!   GET  /api/belka/sessions/{id}?viewer=…
//!   POST /api/belka/sessions/{id}/join          {id, name, avatar}
//!   POST /api/belka/sessions/{id}/leave         {id}
//!   POST /api/belka/sessions/{id}/sync          {id, position, playing}
//!   POST /api/belka/sessions/{id}/end           {id}

use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, Mutex, OnceLock},
    time::{SystemTime, UNIX_EPOCH},
};

use axum::{
    body::{Body, Bytes},
    http::{HeaderMap, Method, Response, StatusCode},
};
use serde::Deserialize;
use serde_json::{Value as Json, json};

use crate::{AppState, clean_rel, list_dir, split_entries, url_path};

/// Зритель, который не подавал признаков жизни дольше этого срока, выпадает
/// из списка сам: закрыл вкладку — и через полминуты его уже нет.
const VIEWER_TTL: u64 = 25;
/// Трансляция без обновлений столько живёт максимум. Дальше сессию не жалко.
const SESSION_TTL: u64 = 12 * 60 * 60;

#[derive(Clone)]
struct Viewer {
    id: String,
    name: String,
    avatar: String,
    joined_at: u64,
    seen: u64,
}

#[derive(Clone)]
struct Session {
    id: String,
    title: String,
    rel: String,
    kind: String,
    host_id: String,
    host_name: String,
    conversation: String,
    server: String,
    viewers: HashMap<String, Viewer>,
    position: f64,
    playing: bool,
    rate: f64,
    position_at: std::time::Instant,
    page_count: Option<usize>,
    created_at: u64,
    updated_at: u64,
    // Сведения о дорожках из проба файла: Belka раздаёт их зрителю, чтобы
    // тот сам выбирал озвучку и субтитры, а не получал «немой» remux.
    audio_tracks: Json,
    subtitle_tracks: Json,
    external_subtitles: Json,
    external_audios: Json,
    japanese_audio: Option<usize>,
    native_audio: bool,
    siblings: Json,
}

impl Session {
    fn to_json(&self) -> Json {
        let mut viewers: Vec<&Viewer> = self.viewers.values().collect();
        viewers.sort_by_key(|viewer| viewer.joined_at);
        json!({
            "id": self.id,
            "title": self.title,
            "rel": self.rel,
            "kind": self.kind,
            "host_id": self.host_id,
            "host_name": self.host_name,
            "conversation": self.conversation,
            "server": self.server,
            "position": self.position + if self.playing && self.kind != "comic" { self.position_at.elapsed().as_secs_f64() * self.rate } else { 0.0 },
            "rate": self.rate,
            "page_count": self.page_count,
            "playing": self.playing,
            "created_at": self.created_at,
            "updated_at": self.updated_at,
            "stream_url": stream_url(&self.rel, &self.kind),
            "audio_tracks": self.audio_tracks.clone(),
            "subtitle_tracks": self.subtitle_tracks.clone(),
            "external_subtitles": self.external_subtitles.clone(),
            "external_audios": self.external_audios.clone(),
            "japanese_audio": self.japanese_audio,
            "native_audio": self.native_audio,
            "siblings": self.siblings.clone(),
            "viewers": viewers
                .into_iter()
                .map(|viewer| json!({
                    "id": viewer.id,
                    "name": viewer.name,
                    "avatar": viewer.avatar,
                    "joined_at": viewer.joined_at,
                }))
                .collect::<Vec<_>>(),
        })
    }
}

/// Прямая ссылка на медиа: видео идёт через `/s/` (Norka сама решает, нужен ли
/// remux в mp4), страницы манги — через `/cbz/`.
fn stream_url(rel: &str, kind: &str) -> String {
    match kind {
        "video" => format!("/s/{}", url_path(rel)),
        "comic" => format!("/cbz/{}", url_path(rel)),
        _ => format!("/f/{}", url_path(rel)),
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|time| time.as_secs())
        .unwrap_or(0)
}

fn sessions() -> &'static Arc<Mutex<HashMap<String, Session>>> {
    static STORE: OnceLock<Arc<Mutex<HashMap<String, Session>>>> = OnceLock::new();
    STORE.get_or_init(|| Arc::new(Mutex::new(HashMap::new())))
}

/// Короткий случайный id: 12 hex-символов из /dev/urandom, а если его нет —
/// из времени. Читаем РОВНО шесть байт: `fs::read` на устройстве читает до
/// конца файла, а у `/dev/urandom` конца нет — запрос висел бы вечно.
/// Коллизии здесь безопасны: они означают лишь «перезапиши старую сессию»,
/// а сессии и так живут часами.
fn new_id() -> String {
    let mut bytes = [0u8; 6];
    let filled = std::fs::File::open("/dev/urandom")
        .and_then(|mut file| std::io::Read::read_exact(&mut file, &mut bytes))
        .is_ok();
    if !filled {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|time| time.as_nanos() as u64)
            .unwrap_or(0);
        bytes.copy_from_slice(&stamp.to_le_bytes()[..6]);
    }
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Убирает просроченное: выпавших зрителей и брошенные трансляции.
/// Вызывается при каждом обращении, отдельного таймера не нужно.
fn sweep(store: &mut HashMap<String, Session>) {
    let now = now();
    store.retain(|_, session| now.saturating_sub(session.updated_at) < SESSION_TTL);
    for session in store.values_mut() {
        let before = session.viewers.len();
        session
            .viewers
            .retain(|_, viewer| now.saturating_sub(viewer.seen) < VIEWER_TTL);
        if before != session.viewers.len() {
            session.updated_at = now;
        }
    }
}

fn bad_request(message: &str) -> Response<Body> {
    crate::text_response(StatusCode::BAD_REQUEST, message)
}

fn not_found(message: &str) -> Response<Body> {
    crate::text_response(StatusCode::NOT_FOUND, message)
}

fn read_json(body: &Bytes) -> Option<Json> {
    serde_json::from_slice(body).ok()
}

// ───────────────────────────── Общий секрет ─────────────────────────────
// Префикс `/api/belka/` живёт на том же порту, что и публичная медиатека, и
// firewall его не отделяет: правило открывает TCP/8444 целиком. Значит одной
// сети недостаточно — любой, кто дотянется до Norka, иначе сможет и папки
// перечислить, и чужую трансляцию закрыть. Ключ читаем отсюда же, где лежит
// сертификат, чтобы Belka и Norka брали его из одного места.

const KEY_ENV: &str = "NORKA_BELKA_KEY";
const KEY_PATH: &str = "/etc/tlswrap/belka-api.key";
/// Заголовок, которым Belka подтверждает, что это она. Не `Authorization`:
/// тот занят Basic-авторизацией админки и путался бы с ней в логах.
const KEY_HEADER: &str = "x-belka-key";
const KEY_MIN_LEN: usize = 16;

static API_KEY: OnceLock<Option<String>> = OnceLock::new();

fn api_key() -> Option<&'static str> {
    API_KEY
        .get_or_init(|| {
            if let Ok(value) = std::env::var(KEY_ENV) {
                let value = value.trim().to_owned();
                if value.len() >= KEY_MIN_LEN {
                    return Some(value);
                }
                eprintln!("{KEY_ENV} короче {KEY_MIN_LEN} символов — игнорирую");
            }
            match std::fs::read(KEY_PATH) {
                Ok(bytes) => match String::from_utf8(bytes) {
                    Ok(text) => {
                        let text = text.trim().to_owned();
                        if text.len() >= KEY_MIN_LEN {
                            Some(text)
                        } else {
                            eprintln!("{KEY_PATH} короче {KEY_MIN_LEN} символов — API закрыт");
                            None
                        }
                    }
                    Err(_) => {
                        eprintln!("{KEY_PATH} не текст — API закрыт");
                        None
                    }
                },
                Err(error) => {
                    eprintln!(
                        "ключ API для Belka не найден ({KEY_PATH}: {error}) — API закрыт, \
                         пока установщик его не создаст"
                    );
                    None
                }
            }
        })
        .as_deref()
}

/// Сравнение без раннего выхода: длина ответа не должна выдавать, сколько
/// символов ключа угадано. Ключ здесь один и надолго, но это дешево.
fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0u8;
    for (a, b) in left.iter().zip(right) {
        diff |= a ^ b;
    }
    diff == 0
}

/// Пускаем только с верным ключом. Если ключа нет вообще — закрыто для всех:
/// молчаливый «открытый режим» был бы хуже падения интеграции, потому что
/// выглядел бы как рабочая система.
pub fn authorized(headers: &HeaderMap) -> bool {
    let Some(expected) = api_key() else {
        return false;
    };
    let Some(given) = headers.get(KEY_HEADER).and_then(|value| value.to_str().ok()) else {
        return false;
    };
    constant_time_eq(given.trim().as_bytes(), expected.as_bytes())
}

fn string_field(value: &Json, key: &str) -> String {
    value
        .get(key)
        .and_then(Json::as_str)
        .unwrap_or("")
        .chars()
        .filter(|ch| !ch.is_control())
        .take(120)
        .collect::<String>()
}

/// Точка входа из `dispatch`.
pub async fn handle(
    state: &AppState,
    method: &Method,
    rest: &str,
    query: &str,
    body: &Bytes,
    headers: &HeaderMap,
) -> Response<Body> {
    let rest = rest.trim_end_matches('/');
    let rest = if rest.is_empty() { "/" } else { rest };

    // `/health` открыт намеренно: по нему Belka отличает «Norka недоступна» от
    // «ключ не тот» и показывает в интерфейсе разные сообщения. Ничего, кроме
    // факта живости, он не отдаёт.
    if matches!(method, &Method::GET) && rest == "/health" {
        return crate::json_response(
            StatusCode::OK,
            json!({"ok": true, "service": "norka", "api": 1}),
        );
    }

    if !authorized(headers) {
        return crate::text_response(
            StatusCode::UNAUTHORIZED,
            "Нужен ключ Belka в заголовке X-Belka-Key",
        );
    }

    match (method, rest) {
        (&Method::GET, "/folders") => folders(state).await,
        (&Method::GET, "/browse") => browse(state, query).await,
        (&Method::GET, "/sessions") => list_sessions(query),
        (&Method::POST, "/sessions") => create_session(state, body).await,
        (&Method::GET, path) if path.starts_with("/sessions/") => {
            let id = path.trim_start_matches("/sessions/");
            read_session(id, query)
        }
        (&Method::POST, path) if path.starts_with("/sessions/") => {
            let (id, action) = match path.trim_start_matches("/sessions/").split_once('/') {
                Some((id, action)) => (id, action),
                None => return bad_request("Не указано действие"),
            };
            match action {
                "join" => join(id, body),
                "leave" => leave(id, body),
                "sync" => sync(id, body),
                "end" => end(id, body),
                _ => not_found("Неизвестное действие"),
            }
        }
        _ => not_found("Неизвестный метод API"),
    }
}

// ─────────────────────────── Библиотека ───────────────────────────

async fn folders(state: &AppState) -> Response<Body> {
    let root = state.root.clone();
    let scan = root.clone();
    let result = tokio::task::spawn_blocking(move || {
        let entries = list_dir(&scan, "")?;
        let (dirs, files) = split_entries(entries);
        // Тип папки определяем сразу: Belka рисует по нему иконку и решает,
        // открывать видео или читалку манги.
        let folders = dirs
            .into_iter()
            .map(|dir| {
                let kind = folder_kind(&scan, &dir.rel);
                json!({
                    "name": dir.name,
                    "rel": dir.rel,
                    "kind": kind,
                    "count": dir.count,
                    "cover": dir.cover,
                })
            })
            .collect::<Vec<_>>();
        let files = files
            .into_iter()
            .map(|file| {
                json!({
                    "name": file.name,
                    "rel": file.rel,
                    "kind": file.kind,
                    "count": 0,
                    "cover": file.cover,
                })
            })
            .collect::<Vec<_>>();
        Ok::<Json, std::io::Error>(json!({ "folders": folders, "files": files }))
    })
    .await;
    match result {
        Ok(Ok(payload)) => crate::json_response(StatusCode::OK, payload),
        _ => json_response_error("Медиатека недоступна"),
    }
}

async fn browse(state: &AppState, query: &str) -> Response<Body> {
    let rel = query_value(query, "path").unwrap_or_default();
    let Some(rel) = clean_rel(&rel) else {
        return bad_request("Некорректный путь");
    };
    let root = state.root.clone();
    let task_rel = rel.clone();
    let result = tokio::task::spawn_blocking(move || {
        let entries = list_dir(&root, &task_rel)?;
        // Для папок внутри показываем, что именно в них лежит, — по этому
        // признаку Belka рисует иконку «видео» или «манга».
        let mut items = Vec::new();
        for entry in entries {
            let kind = if entry.is_dir {
                folder_kind(&root, &entry.rel)
            } else {
                entry.kind.clone()
            };
            items.push(json!({
                "name": entry.name,
                "rel": entry.rel,
                "kind": kind,
                "is_dir": entry.is_dir,
                "size": entry.size,
                "size_text": entry.size_text,
                "count": entry.count,
                "cover": entry.cover,
                "media_url": if entry.is_dir { String::new() } else { stream_url(&entry.rel, &entry.kind) },
            }));
        }
        Ok::<Json, std::io::Error>(json!({
            "path": task_rel,
            "parent": Path::new(&task_rel)
                .parent()
                .and_then(Path::to_str)
                .unwrap_or("")
                .to_string(),
            "items": items,
        }))
    })
    .await;
    match result {
        Ok(Ok(payload)) => crate::json_response(StatusCode::OK, payload),
        _ => not_found("Папка не найдена"),
    }
}

/// Чем набита папка: видео, манга или музыка. Смотрим первый уровень и берём
/// то, чего больше; пустая папка остаётся «folder».
fn folder_kind(root: &std::path::Path, rel: &str) -> String {
    let Ok(entries) = list_dir(root, rel) else {
        return "folder".into();
    };
    let mut video = 0;
    let mut comic = 0;
    let mut audio = 0;
    let mut subdirs = Vec::new();
    for entry in entries {
        match entry.kind.as_str() {
            "video" => video += 1,
            "comic" => comic += 1,
            "audio" => audio += 1,
            _ => {
                // Папка сериала: файлы лежат уровнем ниже, заглядываем туда.
                if entry.is_dir && subdirs.len() < 8 {
                    subdirs.push(entry.rel);
                }
            }
        }
    }
    for subdir in subdirs {
        if let Ok(inner) = list_dir(root, &subdir) {
            for entry in inner {
                match entry.kind.as_str() {
                    "video" => video += 1,
                    "comic" => comic += 1,
                    "audio" => audio += 1,
                    _ => {}
                }
            }
        }
    }
    if video == 0 && comic == 0 && audio == 0 {
        "folder".into()
    } else if comic >= video && comic >= audio {
        "comic".into()
    } else if video >= audio {
        "video".into()
    } else {
        "audio".into()
    }
}

// ─────────────────────────── Трансляции ───────────────────────────

#[derive(Deserialize)]
struct CreateRequest {
    title: String,
    rel: String,
    #[serde(default)]
    kind: String,
    host_id: String,
    host_name: String,
    #[serde(default)]
    conversation: String,
    #[serde(default)]
    server: String,
}

async fn create_session(state: &AppState, body: &Bytes) -> Response<Body> {
    let Ok(req) = serde_json::from_slice::<CreateRequest>(body) else {
        return bad_request("Некорректный запрос");
    };
    let Some(rel) = clean_rel(&req.rel) else {
        return bad_request("Некорректный путь");
    };
    if rel.is_empty() {
        return bad_request("Не выбран файл");
    }
    let kind = if req.kind.is_empty() { "video" } else { &req.kind };
    if !matches!(kind, "video" | "comic" | "audio") || crate::media_kind(&rel) != Some(kind) {
        return bad_request("Неизвестный тип медиа");
    }
    let root = state.root.clone();
    let file = rel.clone();
    let comic = kind == "comic";
    let probe_rel = rel.clone();
    let probed = match tokio::task::spawn_blocking(move || {
        let path = crate::safe_path(&root, &file)?;
        if !path.is_file() {
            return Err(std::io::Error::other("Ожидался файл"));
        }
        let pages = if comic { crate::comic_pages(&root, &file).map(|pages| Some(pages.len()))? } else { None };
        // Проба нужна только видео: у комикса дорожек нет, а у аудио одна.
        let info = if comic { None } else { Some(crate::probe_media(&path)) };
        let subs = if comic { Vec::new() } else { crate::external_subtitles(&root, &probe_rel) };
        let audios = if comic { Vec::new() } else { crate::external_audio(&root, &probe_rel) };
        // Братья по папке в порядке серий — для автоперехода «следующая серия»
        // в трансляции, как в плеере сайта.
        let parent = Path::new(&probe_rel).parent().and_then(Path::to_str).unwrap_or("");
        let siblings = if comic {
            Vec::new()
        } else {
            crate::episodes_of(&root, parent)
                .map(|(episodes, loose)| {
                    episodes.iter().flat_map(|ep| &ep.files).chain(loose.iter())
                        .map(|file| json!({"name": file.name, "rel": file.rel, "kind": file.kind}))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        };
        Ok::<_, std::io::Error>((pages, info, subs, audios, siblings))
    }).await {
        Ok(Ok(value)) => value,
        _ => return not_found("Файл недоступен"),
    };
    let (page_count, info, external_subtitles, external_audios, siblings) = probed;
    if page_count == Some(0) {
        return bad_request("В архиве манги нет страниц");
    }
    let (audio_tracks, subtitle_tracks, japanese_audio) = match &info {
        Some(info) => (
            serde_json::to_value(&info.audio_tracks).unwrap_or_else(|_| json!([])),
            serde_json::to_value(&info.subtitle_tracks).unwrap_or_else(|_| json!([])),
            crate::japanese_audio(&info.audio_tracks),
        ),
        None => (json!([]), json!([]), None),
    };
    let title = if req.title.trim().is_empty() {
        rel.rsplit('/').next().unwrap_or(&rel).to_string()
    } else {
        req.title.trim().chars().take(120).collect()
    };
    let now = now();
    let session = Session {
        id: new_id(),
        title,
        rel,
        kind: kind.to_string(),
        host_id: req.host_id.chars().take(64).collect(),
        host_name: req.host_name.chars().take(40).collect(),
        conversation: req.conversation.chars().take(32).collect(),
        server: req.server.chars().take(32).collect(),
        viewers: HashMap::new(),
        position: 0.0,
        playing: false,
        rate: 1.0,
        position_at: std::time::Instant::now(),
        page_count,
        created_at: now,
        updated_at: now,
        audio_tracks,
        subtitle_tracks,
        external_subtitles: json!(external_subtitles),
        external_audios: json!(external_audios),
        japanese_audio,
        native_audio: !crate::ffmpeg_available(),
        siblings: json!(siblings),
    };
    let payload = session.to_json();
    let mut store = sessions().lock().unwrap();
    sweep(&mut store);
    // У одного разговора — одна активная трансляция: новая вытесняет старую,
    // иначе зрителям пришлось бы выбирать из списка одинаковых.
    if !session.conversation.is_empty() {
        store.retain(|_, other| other.conversation != session.conversation);
    }
    store.insert(session.id.clone(), session);
    crate::json_response(StatusCode::CREATED, payload)
}

fn list_sessions(query: &str) -> Response<Body> {
    let conversation = query_value(query, "conversation");
    let mut store = sessions().lock().unwrap();
    sweep(&mut store);
    let mut items = store
        .values()
        .filter(|session| match &conversation {
            Some(wanted) => &session.conversation == wanted,
            None => true,
        })
        .map(Session::to_json)
        .collect::<Vec<_>>();
    items.sort_by_key(|item| {
        item.get("created_at")
            .and_then(Json::as_u64)
            .unwrap_or_default()
    });
    crate::json_response(StatusCode::OK, json!({ "sessions": items }))
}

fn read_session(id: &str, query: &str) -> Response<Body> {
    let viewer = query_value(query, "viewer");
    let mut store = sessions().lock().unwrap();
    sweep(&mut store);
    // Запрос состояния зрителем — это и есть его пульс: он держит зрителя
    // в списке, пока вкладка открыта.
    let now = now();
    if let Some(viewer) = viewer {
        if let Some(session) = store.get_mut(id) {
            if let Some(entry) = session.viewers.get_mut(&viewer) {
                entry.seen = now;
            }
        }
    }
    match store.get(id) {
        Some(session) => crate::json_response(StatusCode::OK, session.to_json()),
        None => not_found("Трансляция не найдена"),
    }
}

#[derive(Deserialize)]
struct JoinRequest {
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    avatar: String,
}

fn join(id: &str, body: &Bytes) -> Response<Body> {
    let Some(req) = serde_json::from_slice::<JoinRequest>(body).ok() else {
        return bad_request("Некорректный запрос");
    };
    if req.id.is_empty() {
        return bad_request("Не указан зритель");
    }
    let mut store = sessions().lock().unwrap();
    sweep(&mut store);
    let now = now();
    let Some(session) = store.get_mut(id) else {
        return not_found("Трансляция не найдена");
    };
    let viewer = session
        .viewers
        .entry(req.id.clone())
        .or_insert_with(|| Viewer {
            id: req.id.clone(),
            name: req.name.chars().take(40).collect(),
            avatar: req.avatar.chars().take(8).collect(),
            joined_at: now,
            seen: now,
        });
    viewer.seen = now;
    if !req.name.is_empty() {
        viewer.name = req.name.chars().take(40).collect();
    }
    if !req.avatar.is_empty() {
        viewer.avatar = req.avatar.chars().take(8).collect();
    }
    session.updated_at = now;
    let payload = session.to_json();
    drop(store);
    crate::json_response(StatusCode::OK, payload)
}

fn leave(id: &str, body: &Bytes) -> Response<Body> {
    let Some(req) = read_json(body) else {
        return bad_request("Некорректный запрос");
    };
    let viewer = string_field(&req, "id");
    let mut store = sessions().lock().unwrap();
    sweep(&mut store);
    let Some(session) = store.get_mut(id) else {
        return not_found("Трансляция не найдена");
    };
    session.viewers.remove(&viewer);
    session.updated_at = now();
    let payload = session.to_json();
    drop(store);
    crate::json_response(StatusCode::OK, payload)
}

#[derive(Deserialize)]
struct SyncRequest {
    id: String,
    position: f64,
    playing: bool,
    rate: Option<f64>,
}

fn sync(id: &str, body: &Bytes) -> Response<Body> {
    let Some(req) = serde_json::from_slice::<SyncRequest>(body).ok() else {
        return bad_request("Некорректный запрос");
    };
    let mut store = sessions().lock().unwrap();
    sweep(&mut store);
    let now = now();
    let Some(session) = store.get_mut(id) else {
        return not_found("Трансляция не найдена");
    };
    // Позицию двигает только хост: зритель не должен уметь перемотать всем.
    if req.id != session.host_id {
        return crate::text_response(StatusCode::FORBIDDEN, "Только ведущий управляет трансляцией");
    }
    session.position = if let Some(pages) = session.page_count {
        req.position.floor().clamp(0.0, pages.saturating_sub(1) as f64)
    } else if req.position.is_finite() {
        req.position.clamp(0.0, 24.0 * 60.0 * 60.0)
    } else {
        0.0
    };
    session.playing = session.page_count.is_none() && req.playing;
    session.rate = req.rate.filter(|rate| (0.25..=4.0).contains(rate)).unwrap_or(1.0);
    session.position_at = std::time::Instant::now();
    session.updated_at = now;
    let payload = session.to_json();
    drop(store);
    crate::json_response(StatusCode::OK, payload)
}

fn end(id: &str, body: &Bytes) -> Response<Body> {
    let Some(req) = read_json(body) else {
        return bad_request("Некорректный запрос");
    };
    let actor = string_field(&req, "id");
    let mut store = sessions().lock().unwrap();
    let Some(session) = store.get(id) else {
        return not_found("Трансляция не найдена");
    };
    if actor != session.host_id {
        return crate::text_response(StatusCode::FORBIDDEN, "Завершить трансляцию может только ведущий");
    }
    store.remove(id);
    drop(store);
    crate::json_response(StatusCode::OK, json!({ "ended": true, "id": id }))
}

fn json_response_error(message: &str) -> Response<Body> {
    crate::json_response(
        StatusCode::SERVICE_UNAVAILABLE,
        json!({ "error": message }),
    )
}

fn query_value(query: &str, key: &str) -> Option<String> {
    query.split('&').find_map(|pair| {
        let (name, value) = pair.split_once('=')?;
        (name == key).then(|| percent_decode(value))
    })
}

fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'%' if index + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).ok();
                match hex.and_then(|hex| u8::from_str_radix(hex, 16).ok()) {
                    Some(byte) => {
                        out.push(byte);
                        index += 3;
                    }
                    None => {
                        out.push(bytes[index]);
                        index += 1;
                    }
                }
            }
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).to_string()
}

