use std::{
    collections::{HashMap, HashSet},
    fs,
    fs::OpenOptions,
    io::Read,
    os::unix::fs::OpenOptionsExt,
    path::PathBuf,
    sync::{Arc, atomic::{AtomicU64, Ordering}},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use argon2::password_hash::rand_core::RngCore;
use argon2::{
    Argon2,
    password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString, rand_core::OsRng},
};
use axum::{
    Json, Router,
    extract::{
        ConnectInfo, Path, Query, State,
        ws::{Message as WsMessage, WebSocket, WebSocketUpgrade},
    },
    http::{
        HeaderMap, StatusCode,
        header::{CACHE_CONTROL, CONTENT_SECURITY_POLICY, COOKIE, HeaderValue, SET_COOKIE},
    },
    response::Response,
    routing::{delete, get, post},
};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use jsonwebtoken::{DecodingKey, EncodingKey, Header, Validation, decode, encode};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{SqlitePool, sqlite::{SqliteConnectOptions, SqlitePoolOptions}};
use tokio::sync::{Mutex, Semaphore, broadcast};
use tower_http::set_header::SetResponseHeaderLayer;
mod web;
mod voice_relay;
mod voice_media;
mod calls;
mod history;
#[cfg(feature = "watch")]
mod watch;

// ============================================================
// Настройки
// ============================================================

// Секретный ключ для подписи токенов.
// В реальном проекте его хранят в переменной окружения или в секрете,
// а не прямо в коде. Для учебного проекта — просто строка.
static JWT_SECRET: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
static PASSWORD_WORK: Semaphore = Semaphore::const_new(2);
static DUMMY_LOGIN_HASH: std::sync::OnceLock<String> = std::sync::OnceLock::new();
// ============================================================
// Состояние приложения
// ============================================================

// Общие данные, доступные всем обработчикам.
// `Clone`, потому что axum отдаёт копию каждому обработчику.
#[derive(Clone)]
struct AppState {
    pool: SqlitePool,
    data_dir: PathBuf,
    // Канал рассылки: когда кто-то пишет сообщение, мы кладём его сюда,
    // а все WebSocket-клиенты его получают.
    // Events are shared as Arc<str>: every WebSocket subscriber clones the
    // cheap pointer instead of a fresh String allocation per event.
    tx: Realtime,
    // Активные голосовые комнаты: conversation_id -> участники.
    voice_users: Arc<Mutex<HashMap<i64, HashMap<i64, VoiceSeat>>>>,
    // Активные звонки: не более одного звонка на личную переписку.
    calls: calls::Calls,
    totp_attempts: Arc<Mutex<HashMap<i64, (i64, u8)>>>,
    relay: Vec<std::net::SocketAddr>,
    relay_tls: bool,
    online: Arc<Mutex<HashMap<i64, usize>>>,
    voice_media: voice_media::Clients,
    limits: Arc<tokio::sync::RwLock<InstanceLimits>>,
    #[cfg(feature = "watch")]
    watch: watch::Sessions,
}

#[derive(Clone, Copy)]
struct VoiceSeat {
    socket: u64,
    ticket: [u8; 16],
    audio_hq: bool,
    admin_muted: bool,
    self_muted: bool,
    deafened: bool,
    reconnecting: bool,
    speaking: bool,
    changed_at: tokio::time::Instant,
}

// ============================================================
// Точка входа
// ============================================================


/// Публичный ключ Ed25519 для проверки подписанного манифеста релиза.
/// Приватный ключ хранится только в GitHub Actions secret и никогда не
/// попадает в репозиторий или установленный пакет.
const RELEASE_PUBLIC_KEY: [u8; 32] = [0xeb, 0x1d, 0xe4, 0xc5, 0xf5, 0x2b, 0x02, 0xdc, 0xe6, 0xa2, 0x72, 0xa8, 0xa5, 0x84, 0x4d, 0xfd, 0xd7, 0x93, 0xc5, 0xe3, 0x9f, 0xaf, 0x3f, 0x23, 0x3e, 0x3a, 0xcd, 0x6a, 0x55, 0x68, 0xe5, 0x69];

/// `belka --verify-release <manifest> <signature>` — проверка подписи
/// манифеста обновления встроенным публичным ключом. Вызывается апдейтером
/// до распаковки/запуска скачанного пакета.
fn verify_release_manifest(args: &[String]) -> i32 {
    use base64::Engine as _;
    let (Some(manifest_path), Some(sig_path)) = (args.get(2), args.get(3)) else {
        eprintln!("usage: belka --verify-release <manifest> <signature>");
        return 2;
    };
    let manifest = match fs::read(manifest_path) {
        Ok(bytes) => bytes,
        Err(error) => {
            eprintln!("verify-release: cannot read manifest: {error}");
            return 1;
        }
    };
    let sig_text = match fs::read_to_string(sig_path) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("verify-release: cannot read signature: {error}");
            return 1;
        }
    };
    let sig_vec = match base64::engine::general_purpose::STANDARD.decode(sig_text.trim()) {
        Ok(bytes) => bytes,
        Err(_) => {
            eprintln!("verify-release: invalid signature encoding");
            return 1;
        }
    };
    let Ok(sig) = <[u8; 64]>::try_from(sig_vec.as_slice()) else {
        eprintln!("verify-release: invalid signature length");
        return 1;
    };
    match ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, &RELEASE_PUBLIC_KEY[..])
        .verify(&manifest, &sig)
    {
        Ok(()) => 0,
        Err(_) => {
            eprintln!("verify-release: release manifest signature is invalid");
            1
        }
    }
}

#[tokio::main]
async fn main() {
    let cli_args: Vec<String> = std::env::args().collect();
    if cli_args.get(1).map(String::as_str) == Some("--verify-release") {
        std::process::exit(verify_release_manifest(&cli_args));
    }
    if cli_args.get(1).map(String::as_str) == Some("--backup-db") {
        let (Some(source), Some(destination)) = (cli_args.get(2), cli_args.get(3)) else {
            eprintln!("usage: belka --backup-db <source> <destination>");
            std::process::exit(2);
        };
        if let Err(error) = backup_database(source, destination).await {
            eprintln!("backup-db: {error}");
            std::process::exit(1);
        }
        return;
    }
    // У Belka своя база данных.
    let data_dir = PathBuf::from(std::env::var("BELKA_DATA_DIR").unwrap_or_else(|_| ".".into()));
    fs::create_dir_all(&data_dir).expect("не удалось создать каталог данных Belka");
    let db_path = std::env::var("BELKA_DB")
        .map(PathBuf::from)
        .unwrap_or_else(|_| data_dir.join("belka.db"));
    let options = SqliteConnectOptions::new().filename(db_path).create_if_missing(true)
        .pragma("secure_delete", "ON")
        // Частые мелкие записи (сообщения и presence) не должны ждать друг
        // друга: busy_timeout снимает случайные "database is locked" при
        // параллельных запросах, а кэш держит горячие страницы в памяти.
        // WAL: писатель не ждёт читателей — без него частые BEGIN IMMEDIATE
        // блокируют весь пул, и сервер выглядит как «зависший».
        .pragma("journal_mode", "WAL")
        .pragma("synchronous", "NORMAL")
        .pragma("busy_timeout", "5000")
        .pragma("cache_size", "-4000")
        .pragma("temp_store", "MEMORY")
        .pragma("mmap_size", "33554432");
    let pool = SqlitePoolOptions::new()
        .max_connections(8)
        .connect_with(options)
        .await
        .unwrap();
    JWT_SECRET
        .set(load_jwt_secret(&data_dir.join("jwt.secret")))
        .expect("JWT secret must be initialized once");
    let (_relay_server, relay, relay_tls) = voice_relay::start().await;
    sqlx::query("CREATE TABLE IF NOT EXISTS message_limits (
        user_id INTEGER PRIMARY KEY, window_start INTEGER NOT NULL,
        sent INTEGER NOT NULL, strikes INTEGER NOT NULL, muted_until INTEGER NOT NULL
    )")
    .execute(&pool).await.unwrap();
    sqlx::query("CREATE TABLE IF NOT EXISTS voice_mutes (
        conversation_id INTEGER NOT NULL, user_id INTEGER NOT NULL,
        PRIMARY KEY (conversation_id, user_id)
    )").execute(&pool).await.unwrap();
    // Голосовые сообщения: файл на диске, метаданные здесь. Удаляются после
    // прослушивания всеми получателями (или через 7 дней — sweep ниже).
    sqlx::query("CREATE TABLE IF NOT EXISTS voice_messages (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        conversation_id INTEGER NOT NULL,
        sender_id INTEGER NOT NULL,
        duration_secs INTEGER NOT NULL DEFAULT 0,
        mime TEXT NOT NULL DEFAULT 'audio/webm',
        recipients TEXT NOT NULL DEFAULT '',
        created_at INTEGER NOT NULL,
        message_id INTEGER
    )").execute(&pool).await.unwrap();
    sqlx::query("CREATE TABLE IF NOT EXISTS voice_message_listens (
        voice_id INTEGER NOT NULL, user_id INTEGER NOT NULL,
        listened_at INTEGER NOT NULL,
        PRIMARY KEY (voice_id, user_id)
    )").execute(&pool).await.unwrap();
    // Связь голосового с сообщением чата: при прослушивании удаляется и оно.
    let voice_columns: Vec<String> =
        sqlx::query_scalar("SELECT name FROM pragma_table_info('voice_messages')")
            .fetch_all(&pool)
            .await
            .unwrap();
    if !voice_columns.iter().any(|name| name == "message_id") {
        sqlx::query("ALTER TABLE voice_messages ADD COLUMN message_id INTEGER")
            .execute(&pool)
            .await
            .unwrap();
    }
    sweep_expired_voice(&pool, &data_dir).await;
    sweep_orphan_voice_files(&pool, &data_dir).await;
    // Шаблон списка инстансов рядом с сервером: пользователь сам дописывает сюда
    // адреса своих инстансов (этот файл сервер мёржит в /instances.json).
    let instances_template = data_dir.join("instances.json");
    if !instances_template.exists() {
        let template = serde_json::json!({
            "_comment": [
                "Список инстансов Belka для Android-клиента (выбор сервера после выбора сети).",
                "Сервер добавляет себя в выдачу сам — сюда пиши только ДОПОЛНИТЕЛЬНЫЕ адреса.",
                "Общий список сервер сам подтягивает с GitHub при старте и раз в сутки (env BELKA_INSTANCES_URL), локальные записи мёржатся с ним.",
                "Формат: clearnet — публичные адреса VPS (домен с https или IPv4), ygg — Ygg-адреса роутеров (IPv6 в квадратных скобках, порт 8443).",
                "Пример clearnet: {\"name\": \"Мой VPS\", \"url\": \"https://chat.example.org\"}",
                "Пример ygg: {\"name\": \"Мой роутер\", \"url\": \"https://[200:xxxx::1]:8443\"}",
                "name — имя, которое увидит пользователь; url — без хвостового слэша."
            ],
            "clearnet": [],
            "ygg": []
        });
        let _ = tokio::fs::write(
            &instances_template,
            serde_json::to_string_pretty(&template).unwrap_or_default(),
        )
        .await;
    }
    // Синхронизация списка инстансов с GitHub: при старте и раз в сутки.
    {
        let sync_dir = data_dir.clone();
        tokio::spawn(async move {
            loop {
                sync_instances_from_github(&sync_dir).await;
                tokio::time::sleep(Duration::from_secs(24 * 3600)).await;
            }
        });
    }

    // Создаём таблицы, если их ещё нет.
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS users (
            id                    INTEGER PRIMARY KEY AUTOINCREMENT,
            username              TEXT NOT NULL UNIQUE,
            password_hash         TEXT NOT NULL,
            crypto_public_key     TEXT NOT NULL,
            private_key_wrapped   TEXT NOT NULL,
            key_salt              TEXT NOT NULL,
            key_iv                TEXT NOT NULL,
            avatar_emoji          TEXT NOT NULL,
            totp_secret           TEXT,
            totp_enabled          INTEGER NOT NULL DEFAULT 0,
            totp_last_step        INTEGER NOT NULL DEFAULT -1,
            auth_version          INTEGER NOT NULL DEFAULT 0,
            created_at            INTEGER NOT NULL
        )",
    )
    .execute(&pool)
    .await
    .unwrap();

    migrate_avatar_constraint(&pool).await.expect("migrate users.avatar_emoji");

    sqlx::query(
        "CREATE TABLE IF NOT EXISTS registration_ips (
            ip TEXT PRIMARY KEY, count INTEGER NOT NULL DEFAULT 0,
            created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL
        )",
    )
    .execute(&pool)
    .await
    .unwrap();

    sqlx::query("CREATE TABLE IF NOT EXISTS revoked_sessions (digest BLOB PRIMARY KEY, expires_at INTEGER NOT NULL)")
        .execute(&pool)
        .await
        .unwrap();

    let user_columns: Vec<String> =
        sqlx::query_scalar("SELECT name FROM pragma_table_info('users')")
            .fetch_all(&pool)
            .await
            .unwrap();
    for (column, alter) in [
        (
            "totp_last_step",
            "ALTER TABLE users ADD COLUMN totp_last_step INTEGER NOT NULL DEFAULT -1",
        ),
        (
            "auth_version",
            "ALTER TABLE users ADD COLUMN auth_version INTEGER NOT NULL DEFAULT 0",
        ),
        // Профиль, значок и приватность. ALTER, а не пересоздание таблицы:
        // у обновившихся уже есть переписка, её нельзя терять.
        ("bio", "ALTER TABLE users ADD COLUMN bio TEXT NOT NULL DEFAULT ''"),
        ("badge", "ALTER TABLE users ADD COLUMN badge TEXT"),
        (
            "badge_url",
            "ALTER TABLE users ADD COLUMN badge_url TEXT NOT NULL DEFAULT ''",
        ),
        (
            "dm_policy",
            "ALTER TABLE users ADD COLUMN dm_policy TEXT NOT NULL DEFAULT 'all'",
        ),
        (
            "is_admin",
            "ALTER TABLE users ADD COLUMN is_admin INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "badge_request_at",
            "ALTER TABLE users ADD COLUMN badge_request_at INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "presence_status",
            "ALTER TABLE users ADD COLUMN presence_status TEXT NOT NULL DEFAULT 'online'",
        ),
        ("display_name", "ALTER TABLE users ADD COLUMN display_name TEXT NOT NULL DEFAULT ''"),
        ("display_name_changed_at", "ALTER TABLE users ADD COLUMN display_name_changed_at INTEGER NOT NULL DEFAULT 0"),
        ("created_ip", "ALTER TABLE users ADD COLUMN created_ip TEXT NOT NULL DEFAULT ''"),
    ] {
        if !user_columns.iter().any(|name| name == column) {
            sqlx::query(alter).execute(&pool).await.unwrap();
        }
    }

    sqlx::query(
        "CREATE TABLE IF NOT EXISTS servers (
            id         INTEGER PRIMARY KEY AUTOINCREMENT,
            name       TEXT NOT NULL,
            owner_id   INTEGER NOT NULL,
            created_at INTEGER NOT NULL
        )",
    )
    .execute(&pool)
    .await
    .unwrap();

    sqlx::query(
        "CREATE TABLE IF NOT EXISTS server_members (
            server_id  INTEGER NOT NULL,
            user_id    INTEGER NOT NULL,
            role       TEXT NOT NULL DEFAULT 'member',
            role_id    INTEGER,
            joined_at  INTEGER NOT NULL,
            PRIMARY KEY (server_id, user_id)
        )",
    )
    .execute(&pool)
    .await
    .unwrap();

    let has_role_id: i64 = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('server_members') WHERE name = 'role_id')",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    if has_role_id == 0 {
        sqlx::query("ALTER TABLE server_members ADD COLUMN role_id INTEGER")
            .execute(&pool)
            .await
            .unwrap();
    }

    sqlx::query(
        "CREATE TABLE IF NOT EXISTS server_roles (
            id          INTEGER PRIMARY KEY AUTOINCREMENT,
            server_id   INTEGER NOT NULL,
            name        TEXT NOT NULL,
            permissions TEXT NOT NULL DEFAULT '{}',
            rank        INTEGER NOT NULL DEFAULT 0,
            UNIQUE(server_id, name)
        )",
    )
    .execute(&pool)
    .await
    .unwrap();

    // Цвет роли. ALTER, а не пересоздание таблицы: у существующих серверов
    // роли уже назначены людям, пересоздание потеряло бы эти связи.
    let role_columns: Vec<String> =
        sqlx::query_scalar("SELECT name FROM pragma_table_info('server_roles')")
            .fetch_all(&pool)
            .await
            .unwrap();
    if !role_columns.iter().any(|name| name == "color") {
        sqlx::query("ALTER TABLE server_roles ADD COLUMN color TEXT NOT NULL DEFAULT ''")
            .execute(&pool)
            .await
            .unwrap();
    }

    // Встроенные роли приводим к текущим наборам прав. Раньше «Администратор»
    // получал только invite/kick/ban — без права писать и заходить в голос,
    // то есть повышенный человек терял обычные возможности. Редактора ролей
    // в тех версиях не было, поэтому перезапись ничего пользовательского не
    // затирает. Признак старой записи — отсутствие ключа join_stream, так что
    // повторный запуск ничего не меняет.
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS server_invites (
            code       TEXT PRIMARY KEY,
            server_id  INTEGER NOT NULL,
            created_by INTEGER NOT NULL,
            expires_at INTEGER,
            max_uses   INTEGER,
            uses       INTEGER NOT NULL DEFAULT 0,
            created_at INTEGER NOT NULL
        )",
    )
    .execute(&pool)
    .await
    .unwrap();

    sqlx::query(
        "CREATE TABLE IF NOT EXISTS server_bans (
            server_id  INTEGER NOT NULL,
            user_id    INTEGER NOT NULL,
            banned_by  INTEGER NOT NULL,
            reason     TEXT NOT NULL DEFAULT '',
            created_at INTEGER NOT NULL,
            PRIMARY KEY (server_id, user_id)
        )",
    )
    .execute(&pool)
    .await
    .unwrap();

    sqlx::query(
        "CREATE TABLE IF NOT EXISTS conversations (
            id         INTEGER PRIMARY KEY AUTOINCREMENT,
            name       TEXT,
            kind       TEXT NOT NULL,
            server_id  INTEGER,
            created_at INTEGER NOT NULL
        )",
    )
    .execute(&pool)
    .await
    .unwrap();

    // Тип канала сервера: 'text' или 'voice'. `kind` для этого не годится —
    // там лежит класс беседы ('dm' / 'group'), один и тот же для обоих типов
    // каналов. Ветка одна: канал текстовый, пока не сказано обратное.
    let conversation_columns: Vec<String> =
        sqlx::query_scalar("SELECT name FROM pragma_table_info('conversations')")
            .fetch_all(&pool)
            .await
            .unwrap();
    if !conversation_columns.iter().any(|name| name == "channel_type") {
        sqlx::query(
            "ALTER TABLE conversations ADD COLUMN channel_type TEXT NOT NULL DEFAULT 'text'",
        )
        .execute(&pool)
        .await
        .unwrap();
    }

    sqlx::query(
        "CREATE TABLE IF NOT EXISTS conversation_members (
            conversation_id INTEGER NOT NULL,
            user_id         INTEGER NOT NULL,
            PRIMARY KEY (conversation_id, user_id)
        )",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS conversation_invites (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            conversation_id INTEGER NOT NULL,
            inviter_id INTEGER NOT NULL,
            invitee_id INTEGER NOT NULL,
            status TEXT NOT NULL DEFAULT 'pending',
            created_at INTEGER NOT NULL
        )",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("CREATE INDEX IF NOT EXISTS conversation_invites_target ON conversation_invites (invitee_id, status, id)")
        .execute(&pool)
        .await
        .unwrap();

    // Приглашения в голосовой канал сервера: принимающий попадает и на
    // сервер, и в сам канал, поэтому тип отдельный от приглашений в группу.
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS call_invites (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            server_id INTEGER NOT NULL,
            voice_conversation_id INTEGER NOT NULL,
            from_user INTEGER NOT NULL,
            to_user INTEGER NOT NULL,
            status TEXT NOT NULL DEFAULT 'pending',
            created_at INTEGER NOT NULL
        )",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("CREATE INDEX IF NOT EXISTS call_invites_target ON call_invites (to_user, status, id)")
        .execute(&pool)
        .await
        .unwrap();

    // В старых выпусках публичное вступление пропускало каналы. Состав
    // сервера — источник прав; E2E использует восстановленный состав канала.
    sqlx::query(
        "INSERT OR IGNORE INTO conversation_members (conversation_id, user_id)
         SELECT c.id, m.user_id FROM conversations c
         JOIN server_members m ON m.server_id = c.server_id
         WHERE NOT EXISTS (SELECT 1 FROM server_bans b
                           WHERE b.server_id = m.server_id AND b.user_id = m.user_id)",
    )
    .execute(&pool)
    .await
    .unwrap();

    sqlx::query(
        "CREATE TABLE IF NOT EXISTS messages (
            id              INTEGER PRIMARY KEY AUTOINCREMENT,
            conversation_id INTEGER NOT NULL,
            user_id         INTEGER NOT NULL,
            payload         TEXT NOT NULL,
            created_at      INTEGER NOT NULL
        )",
    )
    .execute(&pool)
    .await
    .unwrap();

    let message_columns: Vec<String> =
        sqlx::query_scalar("SELECT name FROM pragma_table_info('messages')")
            .fetch_all(&pool)
            .await
            .unwrap();
    if !message_columns.iter().any(|name| name == "payload") {
        sqlx::query("ALTER TABLE messages RENAME COLUMN text TO payload")
            .execute(&pool)
            .await
            .unwrap();
    }
    sqlx::query(
        "CREATE INDEX IF NOT EXISTS messages_conversation_id ON messages (conversation_id, id)",
    )
    .execute(&pool)
    .await
    .unwrap();
    // Short-lived request receipts survive history deletion without storing a
    // second copy of the ciphertext. Scope them to the authenticated sender.
    sqlx::query("CREATE TABLE IF NOT EXISTS message_receipts (
        user_id INTEGER NOT NULL, conversation_id INTEGER NOT NULL,
        request_id TEXT NOT NULL, message_id INTEGER NOT NULL, created_at INTEGER NOT NULL,
        PRIMARY KEY (user_id, conversation_id, request_id)
    )").execute(&pool).await.unwrap();
    sqlx::query("CREATE INDEX IF NOT EXISTS message_receipts_created ON message_receipts(created_at)")
        .execute(&pool).await.unwrap();
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS message_reactions (
            message_id INTEGER NOT NULL,
            user_id INTEGER NOT NULL,
            emoji TEXT NOT NULL,
            created_at INTEGER NOT NULL,
            PRIMARY KEY (message_id, user_id, emoji)
        )",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("DELETE FROM message_reactions WHERE message_id NOT IN (SELECT id FROM messages)")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("CREATE INDEX IF NOT EXISTS message_reactions_message ON message_reactions (message_id)")
        .execute(&pool)
        .await
        .unwrap();

    // Заявки в друзья. status: 'pending' / 'accepted' / 'declined'.
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS friend_requests (
            id         INTEGER PRIMARY KEY AUTOINCREMENT,
            from_user  INTEGER NOT NULL,
            to_user    INTEGER NOT NULL,
            status     TEXT NOT NULL,
            created_at INTEGER NOT NULL
        )",
    )
    .execute(&pool)
    .await
    .unwrap();

    sqlx::query(
        "CREATE TABLE IF NOT EXISTS user_blocks (
            blocker_id INTEGER NOT NULL,
            blocked_id INTEGER NOT NULL,
            created_at INTEGER NOT NULL,
            PRIMARY KEY (blocker_id, blocked_id)
        )",
    )
    .execute(&pool)
    .await
    .unwrap();

    // Заявки на значок артиста. status: 'pending' / 'approved' / 'declined'.
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS badge_requests (
            id         INTEGER PRIMARY KEY AUTOINCREMENT,
            user_id    INTEGER NOT NULL,
            url        TEXT NOT NULL,
            note       TEXT NOT NULL DEFAULT '',
            status     TEXT NOT NULL DEFAULT 'pending',
            reviewed_by INTEGER,
            kind       TEXT NOT NULL DEFAULT 'artist',
            created_at INTEGER NOT NULL
        )",
    )
    .execute(&pool)
    .await
    .unwrap();

    let has_badge_kind: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('badge_requests') WHERE name = 'kind')",
    ).fetch_one(&pool).await.unwrap();
    if !has_badge_kind {
        sqlx::query("ALTER TABLE badge_requests ADD COLUMN kind TEXT NOT NULL DEFAULT 'artist'")
            .execute(&pool).await.unwrap();
    }
    // Разобранные заявки удаляются сразу при разборе; здесь — подчищаем
    // накопленное до этого фикса (статусы/значки живут в users, не в заявках).
    let _ = sqlx::query("DELETE FROM badge_requests WHERE status != 'pending'")
        .execute(&pool)
        .await;
    sqlx::query("CREATE TABLE IF NOT EXISTS donation_settings (id INTEGER PRIMARY KEY CHECK(id=1), url TEXT NOT NULL)")
        .execute(&pool).await.unwrap();
    let has_payment_links: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('donation_settings') WHERE name = 'payment_links')",
    ).fetch_one(&pool).await.unwrap();
    if !has_payment_links {
        sqlx::query("ALTER TABLE donation_settings ADD COLUMN payment_links TEXT NOT NULL DEFAULT '{}'")
            .execute(&pool).await.unwrap();
    }

    // Индексы под горячие запросы: списки бесед/серверов и составы ходят по
    // user_id, а PK у таблиц-связок стоит на паре с conversation/server —
    // без этих индексов SQLite каждый раз сканировал таблицу целиком.
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS conversation_unreads (
            user_id INTEGER NOT NULL,
            conversation_id INTEGER NOT NULL,
            count INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY (user_id, conversation_id)
        )",
    )
    .execute(&pool)
    .await
    .unwrap();

    for index in [
        "CREATE INDEX IF NOT EXISTS conversation_members_user ON conversation_members (user_id, conversation_id)",
        "CREATE INDEX IF NOT EXISTS server_members_user ON server_members (user_id, server_id)",
        "CREATE INDEX IF NOT EXISTS conversations_server ON conversations (server_id, id)",
        "CREATE INDEX IF NOT EXISTS server_roles_server ON server_roles (server_id, id)",
        "CREATE INDEX IF NOT EXISTS friend_requests_to ON friend_requests (to_user, status)",
        "CREATE INDEX IF NOT EXISTS friend_requests_from ON friend_requests (from_user, status)",
        "CREATE INDEX IF NOT EXISTS messages_conversation_created ON messages (conversation_id, created_at)",
        "CREATE INDEX IF NOT EXISTS message_reactions_user ON message_reactions (user_id, message_id)",
        "CREATE INDEX IF NOT EXISTS messages_user_created ON messages (user_id, created_at)",
        "CREATE INDEX IF NOT EXISTS voice_messages_conversation ON voice_messages (conversation_id, id)",
        "DELETE FROM revoked_sessions WHERE expires_at <= ?",
        "DELETE FROM server_invites WHERE expires_at IS NOT NULL AND expires_at <= ?",
    ] {
        let query = sqlx::query(index);
        let query = if index.contains('?') {
            query.bind(now_ts())
        } else {
            query
        };
        query.execute(&pool).await.unwrap();
    }

    // Патчноуты: отдельная таблица, а не константа в коде — админ должен
    // уметь править текст уже опубликованной записи с сайта/приложения.
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS patch_notes (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            version TEXT NOT NULL,
            title TEXT NOT NULL DEFAULT '',
            body TEXT NOT NULL,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL,
            updated_by TEXT NOT NULL DEFAULT ''
        )",
    )
    .execute(&pool)
    .await
    .unwrap();
    let seeded: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM patch_notes")
        .fetch_one(&pool)
        .await
        .unwrap();
    if seeded == 0 {
        let stamp = now_ts();
        sqlx::query(
            "INSERT INTO patch_notes (version, title, body, created_at, updated_at, updated_by)
             VALUES (?, ?, ?, ?, ?, 'Belka')",
        )
        .bind("2.10")
        .bind("Что нового")
        .bind("Улучшен интерфейс звонков.\nИсправлены ошибки в логике трансляций.\nОптимизирована кодовая база.")
        .bind(stamp)
        .bind(stamp)
        .execute(&pool)
        .await
        .unwrap();
    }

    // Первая запись патчноутов из этого релиза была слишком подробной:
    // заменяем её короткой формулировкой там, где админ её не правил.
    sqlx::query(
        "UPDATE patch_notes SET body = ? WHERE version = '2.10' AND updated_by = 'Belka' AND length(body) > 300",
    )
    .bind("Улучшен интерфейс звонков.\nИсправлены ошибки в логике трансляций.\nОптимизирована кодовая база.")
    .execute(&pool)
    .await
    .unwrap();

    // Патчноуты 2.11: добавляем один раз, админ может править дальше.
    sqlx::query(
        "INSERT INTO patch_notes (version, title, body, created_at, updated_at, updated_by)
         SELECT '2.11', 'Звонки и трансляции',
                'Улучшен интерфейс звонков.\nИсправлены ошибки в логике трансляций.\nОптимизирована кодовая база.',
                ?1, ?1, 'Belka'
         WHERE NOT EXISTS (SELECT 1 FROM patch_notes WHERE version = '2.11')",
    )
    .bind(now_ts())
    .execute(&pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO patch_notes (version, title, body, created_at, updated_at, updated_by)
         SELECT '2.12', 'Логотип',
                'Обновлён логотип.\nУлучшен интерфейс звонков.\nОптимизирована кодовая база.',
                ?1, ?1, 'Belka'
         WHERE NOT EXISTS (SELECT 1 FROM patch_notes WHERE version = '2.12')",
    )
    .bind(now_ts())
    .execute(&pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO patch_notes (version, title, body, created_at, updated_at, updated_by)
         SELECT '2.13', 'Диалоги и каналы',
                'Добавлено удаление диалогов и каналов.\nУлучшен интерфейс звонков.\nОптимизирована кодовая база.',
                ?1, ?1, 'Belka'
         WHERE NOT EXISTS (SELECT 1 FROM patch_notes WHERE version = '2.13')",
    )
    .bind(now_ts())
    .execute(&pool)
    .await
    .unwrap();

    // Патчноуты 2.15–2.19: кратко о релизах Android/сайта, добавляются один раз.
    for (version, title, body) in [
        (
            "2.15",
            "Обновления в приложении",
            "Появилась проверка обновлений: Настройки → Обновления.\nПриложение само скачивает и ставит новую версию.\nНа сайте — кнопка «Мастерская» со ссылкой на Android-клиент.",
        ),
        (
            "2.16",
            "Звонки в фоне",
            "Звонок и Ygg-сеть продолжают работать при свёрнутом приложении.\nДемка экрана больше не чернеет при повороте телефона.\nВ настройках — разрешение работы без ограничений по батарее.",
        ),
        (
            "2.17",
            "Совместный просмотр и оптимизация",
            "Совместный просмотр удалён из Android и Ygg-версии сайта (остался на сайте Clearnet).\nОптимизированы звонки, сигналинг и расход памяти.\nГолосовое сообщение удаляется после прослушивания — вместе с самим сообщением в чате.",
        ),
        (
            "2.18",
            "Интерфейс звонка и сигналинг",
            "Исправлен hover интерфейса звонка при демонстрации экрана.\nСигналинг стал легче: меньше трафика и нагрузки.\nУскорена передача кадров видео.",
        ),
        (
            "2.60",
            "2.60: шифрование голосовых и смена ключей",
            "Новые голосовые сообщения шифруются на клиенте до загрузки. Вложения снова передаются через GoFile. Из-за смены ключей подписи Android и сервера обновление 2.59 не ставится автоматически: Android нужно удалить и установить 2.60 вручную, сервер обновить вручную пакетом 2.60.",
        ),
        (
            "2.58",
            "Звонки и стабильность",
            "В личках и группах появились системные сообщения о пропущенных звонках и завершённых звонках с длительностью. Из веб-версии полностью убраны реакции на демонстрацию экрана. Улучшены стабильность звонков, переключение маршрутов Yggdrasil, безопасность и производительность сервера.",
        ),
        (
            "2.57",
            "Серверы, каналы и аккаунт",
            "В настройках сайта появились кнопки выхода и удаления аккаунта. ПКМ по серверу в левом меню открывает окно выхода с сервера; владелец может удалить сервер. Администратор Belka теперь может удалять и создавать каналы на чужих серверах. Исправлена первичная загрузка списка серверов после входа. Android: меню ролей, выход с сервера и актуальные события сервера. Версия Android 2.57, код 80.",
        ),
        (
            "2.56",
            "Звонки и админка",
            "Приглашение в звонок на сервере приходит как настоящий входящий звонок: экран «тебе звонят», рингтон и кнопки принять/отклонить — в сайтовой и Android-версии. Лишний пункт в главном меню убран. Заголовок раздела админских обновлений исправлен с «Limits & cleanup». Скриншоты сайта пересняты.
",
        ),
        (
            "2.55",
            "Проверка обновлений и звонки",
            "Проверка обновлений больше не показывает старые релизы с большим versionCode: сравнение идёт по версии и по коду. Версия APK поднята до 77. Восстановлен индикатор говорящего в звонке Android. Пересняты скриншоты.
",
        ),
        (
            "2.54",
            "Звонки, иконки и статусы",
            "В сайтовой и Android-локализации исправлен заголовок «Приглашения в звонки». В Android починены svg-иконки звонка (наушники с дужкой и понятные настройки), зазоры между кнопками и отображение сигналинга. Кнопки выхода и удаления аккаунта стали читаемыми на мягком акценте original-темы. Исправлено определение текущей сети в настройках. Версия 2.54 выбрана намеренно: уведомления об удалённых 2.52/2.53 больше не появятся. Сделаны новые скриншоты сайта и приложения.",
        ),
        (
            "2.40",
            "Приглашения, темы и безопасность",
            "Приглашение в группу теперь честно говорит «Отправлено приглашение в группу!» — человек попадёт в группу только после принятия. Три темы (коричневая, зелёная, синяя) и единый стиль иконок сайта и Android. Время сообщения дополнено датой (18.12.26), точки присутствия и статус «невидимка» синхронизируются между устройствами. Файлы заливаются только на GoFile с предупреждением до загрузки. Сайт получил CSP, безопасные куки и защиту от открытого редиректа; исправлена локализация статуса «Тестер». Уведомления об удалённых версиях и старые APK на роутере убираются автоматически.",
        ),
        (
            "2.39",
            "Голосовые лимиты и интерфейс",
            "Лимит голосовых сообщений в диалоге (по умолчанию 10) настраивается в лимитах; при превышении удаляется самое старое сообщение.\nОтправитель может прослушивать своё голосовое сколько угодно; у получателя оно по-прежнему удаляется после прослушивания.\nAndroid: копирование своих сообщений, таймштампы и эмодзи возле ника, убраны серые точки в звонке, исправлен возврат из многозадачности.\nВеб: исправлены исчезновение удалённых сообщений и перевод карточек файлов.",
        ),
        (
            "2.38",
            "Аудит: исправления и стабильность",
            "Исправлена кнопка принудительной проверки обновлений (кэш теперь действительно игнорируется).\nУбрано дублирование звука в WebRTC, ICE-кандидаты буферизуются до SDP, пиеры очищаются при выходе участника.\nАрхив instances.json кэшируется по пути и времени изменения; Android загружает списки всех трёх репозиториев.\nПубличные репозитории обновляются без токена; установщик записывает версию из тега.\nУбраны неточности в документации на четырёх языках и XSS в подсказке HTTP→HTTPS.",
        ),
        (
            "2.37.1",
            "HTTPS на Yggdrasil",
            "По HTTP Yggdrasil-сервер теперь показывает короткую подсказку перейти на HTTPS: звонки и живые сообщения используют WebRTC и WebSocket. Ссылка на исходный код — для тех, кто хочет проверить сервер.",
        ),
        (
            "2.37",
            "Поддержка разработчиков",
            "В донатной модалке сайта и Android добавлены адреса создателей и разработчиков Belka: BTC, ETH и USDT. Кнопка владельца инстанса по-прежнему настраивается отдельно.",
        ),
        (
            "2.36",
            "WebRTC в Android",
            "В Android-клиент встроен настоящий WebRTC (экспериментально): звук с ПК идёт напрямую P2P, при недоступности WebRTC звонок остаётся на websocket-релее.",
        ),
        (
            "2.35",
            "Переводы до конца и мост WebRTC для Android",
            "Исправлены последние непереведённые окна: удаление аккаунта, права ролей, предупреждение о файлах и пустой экран чата. Язык в Android меняется без переподключения. При включённом WebRTC звук ПК теперь слышно и в Android — через серверный мост.",
        ),
        (
            "2.34",
            "Выход сразу к выбору инстанса и апдейтер серверов",
            "После выхода из аккаунта Android снова показывает выбор инстанса, а не экран входа; инстанс можно сменить и из настроек. Серверы сами обновляются с GitHub, администратору о новой версии подскажет всплывающее окно в настройках. Демонстрация экрана вернулась к экономным настройкам.",
        ),
        (
            "2.33",
            "Инстансы, автообновление и демка 30 fps",
            "Выход из аккаунта снова ведёт к выбору инстанса, инстанс меняется и из настроек. Демонстрация экрана стала плавнее — до 30 кадров в секунду без лишнего трафика. Серверы сами обновляются с GitHub, когда включено автообновление.",
        ),
        (
            "2.32",
            "Лимиты, очистка и переводы до конца",
            "Администратор Belka теперь настраивает лимиты экземпляра: символы сообщения, число сообщений в чате до очистки, каналы, голос и группы, недельная авто-очистка и очистка сейчас — на сайте и в Android. Переводы интерфейса доведены до конца.",
        ),
        (
            "2.31",
            "Четыре языка интерфейса",
            "Belka теперь на русском, английском, китайском и хинди. Язык выбирается автоматически по языку системы или вручную в настройках — на сайте и в Android.",
        ),
        (
            "2.30",
            "Проект на GitHub",
            "Исходники Belka теперь в открытых репозиториях: серверы сами подтягивают общий список инстансов с GitHub.",
        ),
        (
            "2.29",
            "Выбор сервера",
            "После подключения к сети Android сначала показывает страницу выбора инстанса — обеих сетей сразу.\nСписок серверы сами обновляют с GitHub, выбранный инстанс ведёт на свой логин/регистрацию.",
        ),
        (
            "2.28",
            "Звонок с другого устройства",
            "Если принять звонок с телефона — на компьютере рингтон сразу замолкает, и наоборот: входящий экран гаснет на всех устройствах аккаунта.",
        ),
        (
            "2.27",
            "Чистка и скорость сети",
            "Убран мёртвый код, ускорено подключение к Yggdrasil: пиры резолвятся параллельно, российские — первыми в списке.\nВ Android теперь можно и создавать записи патчноутов из приложения.\nВеб-версия не гоняет фоновые запросы в свёрнутой вкладке.\nЛоги повсеместно почищены от шума: ошибки — по делу, без флуда в файлы и журнал.",
        ),
        (
            "2.26",
            "Инстансы, иконки и связь Ygg",
            "Выбор сервера не зависает при недоступном GitHub: список собирается за секунды, запасной Ygg-сервер подхватывается автоматически.\nКнопки файла и голосового — аккуратные SVG-иконки вместо эмодзи.\nПрикрепление файлов теперь видно и в Ygg-сети.",
        ),
        (
            "2.25",
            "Заявки на значки",
            "Разобранные заявки на значки теперь удаляются сразу — в списке остаются только висящие на проверке.\nОт спама заявками — одна заявка на вид значка и пауза 7 дней между подачами.",
        ),
        (
            "2.24",
            "Пожертвования и интерфейс",
            "В пожертвованиях убрана своя сумма: оплата на странице сервиса, а «Доказать пожертвование» объясняет плашку «Спонсор» в профиле.\nАдмин-формы патчноутов приведены к общему стилю Belka.",
        ),
        (
            "2.23",
            "Инстансы и файловый обмен",
            "После выбора сети можно выбрать конкретный сервер — список приходит сам, можно добавить свой.\nВыбор инстанса — именно для нативных клиентов: в веб-версии открой адрес своего инстанса в браузере.\nФайлообмен: только GoFile, старые сервисы убраны.\nИсправлено соединение звонка после ответа при обрывах связи.",
        ),
        (
            "2.22",
            "Исходники и репозитории",
            "Проект разложен по открытым репозиториям: belka-yggdrasil, belka-clearnet, belka-android.\nАдреса серверов в Android вынесены в одно место конфига.",
        ),
        (
            "2.21",
            "Модалки и нагрузка",
            "Модальные окна теперь надёжно закрываются кликом мимо.\nСнят полноэкранный блюр интерфейса — слабым устройствам легче.\nДемка и камеры экономят трафик на статичной картинке.",
        ),
        (
            "2.20",
            "Модалка «Что нового»",
            "Окно «Что нового» теперь закрывается кликом или тапом мимо — кнопка «Закрыть» больше не нужна.",
        ),
        (
            "2.19",
            "Экономия трафика",
            "Тишина микрофона и звука экрана больше не гоняет трафик впустую.\nСтатичная картинка демки не отправляется лишними кадрами.\nИсправлена иконка приложения и индикатор говорящего в веб-звонке.\nГолосовые сообщения стали легче.",
        ),
    ] {
        sqlx::query(
            "INSERT INTO patch_notes (version, title, body, created_at, updated_at, updated_by)
             SELECT ?1, ?2, ?3, ?4, ?4, 'Belka'
             WHERE NOT EXISTS (SELECT 1 FROM patch_notes WHERE version = ?1)",
        )
        .bind(version)
        .bind(title)
        .bind(body)
        .bind(now_ts())
        .execute(&pool)
        .await
        .unwrap();
    }

    // Патчноуты удалённых релизов (2.41–2.51) оставались в базе и показывали
    // «доступно обновление» даже после того, как релизы исчезли с GitHub.
    let stored_versions: Vec<String> = sqlx::query_scalar("SELECT version FROM patch_notes")
        .fetch_all(&pool).await.unwrap_or_default();
    for version in stored_versions {
        if version_tuple(&version).is_some_and(|value| value > (2, 59, 0)) {
            sqlx::query("DELETE FROM patch_notes WHERE version = ?")
                .bind(version).execute(&pool).await.unwrap();
        }
    }

    // Уточнение формулировки 2.23 уже на живых базах (админские правки не трогаем):
    // выбор инстанса — функция нативных клиентов, на вебе инстанс открывается по URL.
    sqlx::query(
        "UPDATE patch_notes SET body = ? WHERE version = '2.23' AND updated_by = 'Belka' AND body LIKE '%выбрать конкретный сервер%'",
    )
    .bind("После выбора сети можно выбрать конкретный сервер — список приходит сам, можно добавить свой.\nВыбор инстанса — именно для нативных клиентов: в веб-версии открой адрес своего инстанса в браузере.\nФайлообмен: только GoFile, старые сервисы убраны.\nИсправлено соединение звонка после ответа при обрывах связи.")
    .execute(&pool)
    .await
    .unwrap();

    // Канал рассылки сообщений. Число 100 — размер буфера:
    // сколько сообщений удерживать, если клиент отстал.
    let tx = Realtime::default();
    // Precompute a dummy Argon2 hash so login timing does not reveal whether
    // an account exists (missing accounts still pay one password verification).
    if let Ok(hash) = tokio::task::spawn_blocking(|| {
        let salt = SaltString::generate(&mut OsRng);
        Argon2::default()
            .hash_password(b"belka-dummy-login-secret", &salt)
            .map(|hash| hash.to_string())
            .unwrap_or_default()
    }).await { let _ = DUMMY_LOGIN_HASH.set(hash); }

    let limits = load_limits(&pool).await;
    let state = AppState {
        pool,
        data_dir: data_dir.clone(),
        tx,
        voice_users: Arc::new(Mutex::new(HashMap::new())),
        calls: calls::Calls::default(),
        limits: Arc::new(tokio::sync::RwLock::new(limits)),
        totp_attempts: Arc::new(Mutex::new(HashMap::new())),
        relay,
        relay_tls,
        online: Arc::new(Mutex::new(HashMap::new())),
        voice_media: voice_media::Clients::default(),
        #[cfg(feature = "watch")]
        watch: watch::Sessions::default(),
    };
    history::start(&state).await.expect("weekly message history");
    // Домашний роутер живёт неделями: без реapers звонки/IP-записи/WAL
    // бесконечно растут, а через несколько часов сервер перестаёт отвечать.
    tokio::spawn({
        let state = state.clone();
        async move {
            let mut tick = tokio::time::interval(Duration::from_secs(20));
            loop {
                tick.tick().await;
                calls::reap_stale(&state, Duration::from_secs(60)).await;
            }
        }
    });
    tokio::spawn({
        let pool = state.pool.clone();
        async move {
            let mut tick = tokio::time::interval(Duration::from_secs(86400));
            loop {
                tick.tick().await;
                let _ = sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)").execute(&pool).await;
                let _ = sqlx::query("DELETE FROM registration_ips WHERE updated_at < ? AND count <= 1")
                    .bind(now_ts() - 30 * 86400).execute(&pool).await;
                let _ = sqlx::query("DELETE FROM revoked_sessions WHERE expires_at <= ?")
                    .bind(now_ts()).execute(&pool).await;
            }
        }
    });

    // Собираем маршруты.
    let app = Router::new()
        .route("/register", post(register))
        .route("/login", post(login))
        .route("/join", post(join))
        .route("/me", get(me).delete(delete_me))
        .route("/me/presence", post(set_presence_status))
        .route("/me/totp", post(configure_totp))
        .route("/logout", post(logout))
        .route("/users", get(list_users))
        .route("/servers", get(list_servers).post(create_server))
        .route("/servers/{id}", post(update_server).delete(delete_server))
        .route("/servers/{id}/leave", post(leave_server))
        .route("/servers/{id}/invite", post(create_server_invite))
        .route("/servers/{id}/members", get(list_server_members))
        .route(
            "/servers/{id}/members/{user_id}",
            post(moderate_server_member),
        )
        // Роли: права и цвет. Отдельно от участников, потому что роль живёт
        // дольше человека, который её носит.
        .route("/servers/{id}/roles", get(list_roles).post(create_role))
        .route(
            "/servers/{id}/roles/{role_id}",
            post(update_role).delete(delete_role),
        )
        .route(
            "/servers/{id}/members/{user_id}/role",
            post(assign_role),
        )
        // Каналы: не больше 4 текстовых и 2 голосовых на сервер.
        .route(
            "/servers/{id}/channels",
            get(list_channels).post(create_channel),
        )
        .route("/servers/{id}/channels/{channel_id}", delete(delete_channel))
        .route("/voice/{id}/mute/{user_id}", post(admin_voice_mute))
        .route("/invites/{code}", get(preview_server_invite))
        .route("/invites/{code}/join", post(join_server_invite))
        .route("/conversations/{id}/keys", get(list_conversation_keys))
        .route("/voice-messages", post(upload_voice_message))
        .route("/voice-messages/{id}", get(download_voice_message).delete(delete_voice_message))
        .route("/voice-messages/{id}/listened", post(mark_voice_listened))
        .route("/instances.json", get(instances_list))
        .route("/updates/android", get(android_update_info_handler))
        .route("/updates/android/belka.apk", get(android_apk_download))
        .route("/conversations/{id}", delete(delete_conversation))
        .route("/rooms", post(create_room))
        .route("/rooms/{id}/members", post(add_room_member))
        .route("/room-invites", get(list_room_invites))
        .route("/room-invites/{id}/accept", post(accept_room_invite))
        .route("/room-invites/{id}/decline", post(decline_room_invite))
        .route("/call-invites", get(list_call_invites).post(create_call_invite))
        .route("/call-invites/{id}/accept", post(accept_call_invite))
        .route("/call-invites/{id}/decline", post(decline_call_invite))
        .route("/dm", post(start_dm))
        .route("/conversations", get(list_conversations))
        .route("/conversations/{id}/members", get(list_conversation_members))
        .route("/conversations/{id}/read", post(mark_conversation_read))
        .route(
            "/conversations/{id}/messages",
            get(list_messages).post(send_message),
        )
        .route(
            "/conversations/{id}/messages/{message_id}",
            delete(delete_chat_message),
        )
        .route(
            "/conversations/{id}/messages/{message_id}/reactions",
            get(list_message_reactions).post(toggle_message_reaction),
        )
        .route("/friends", get(list_friends))
        .route(
            "/friends/requests",
            get(list_friend_requests).post(send_friend_request),
        )
        .route("/friends/requests/{id}/accept", post(accept_friend_request))
        .route(
            "/friends/requests/{id}/decline",
            post(decline_friend_request),
        )
        .route("/friends/{id}", delete(remove_friend))
        .route("/users/{id}/block", post(block_user).delete(unblock_user))
        .route("/profile", post(update_profile))
        .route("/me/nickname", post(change_nickname))
        .route("/users/{id}/profile", get(user_profile))
        .route("/badge/request", post(request_badge))
        .route("/badge/requests", get(list_badge_requests))
        .route("/donation", get(donation_settings).post(set_donation))
        .route("/badge/requests/{id}/review", post(review_badge_request))
        .route("/stats", get(public_stats))
        .route("/health", get(|| async { Json(serde_json::json!({"belka": true})) }))
        .route("/public-servers", get(list_public_servers))
        .route("/public-servers/{id}/join", post(join_public_server))
        .route("/ws", get(ws_handler))
        .route("/calls", get(calls::snapshot))
        .route("/message-mute", get(message_mute))
        .route("/voice-media/{id}", get(voice_media::upgrade))
        .route("/patch-notes", get(list_patch_notes).post(create_patch_note))
        .route("/patch-notes/{id}", post(update_patch_note).delete(delete_patch_note))
        .route("/rtc-config", get(rtc_config));
    let app = app
        .route("/admin/settings", get(admin_settings_get).post(admin_settings_set))
        .route("/admin/cleanup-now", post(admin_cleanup_now))
        .route("/admin/update-check", get(admin_update_check))
        .route("/admin/install-update", post(admin_install_update))
        .route("/admin/users/{id}/badge", post(remove_user_badge))
        .route("/admin/users/{id}/badge/grant", post(grant_user_badge))
        .route("/admin/users/{id}", delete(delete_user_account))
        .route("/admin/users/{id}/grant-admin", post(grant_admin));
    // Совместный просмотр — только Clearnet-сборка (Ygg/OpenWrt без фичи watch).
    #[cfg(feature = "watch")]
    let app = app.route("/conversations/{id}/watch", get(watch::get_state).post(watch::change));
    let app = app
        .fallback(web::asset)
        .layer(axum::middleware::from_fn(web::origin_guard))
        // CSP: никаких внешних/встроенных скриптов, только наши JS-файлы.
        // Inline-стили разрешены — они задаются атрибутами самой разметки.
        .layer(SetResponseHeaderLayer::if_not_present(
            CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(concat!(
                "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; ",
                "img-src 'self' data: blob:; media-src 'self' blob: data:; ",
                "connect-src 'self' ws: wss: https:; frame-src 'self' ",
                "https://www.youtube-nocookie.com https://rutube.ru https://vkvideo.ru https://vk.com; ",
                "object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'"
            )),
        ))
        // Defense-in-depth headers for every same-origin response.
        .layer(SetResponseHeaderLayer::if_not_present(
            axum::http::header::HeaderName::from_static("x-content-type-options"),
            HeaderValue::from_static("nosniff"),
        ))
        .layer(SetResponseHeaderLayer::if_not_present(
            axum::http::header::REFERRER_POLICY,
            HeaderValue::from_static("no-referrer"),
        ))
        .layer(SetResponseHeaderLayer::if_not_present(
            axum::http::header::HeaderName::from_static("permissions-policy"),
            HeaderValue::from_static("camera=(self), microphone=(self), display-capture=(self), geolocation=()"),
        ))
        .layer(SetResponseHeaderLayer::if_not_present(
            axum::http::header::HeaderName::from_static("cross-origin-opener-policy"),
            HeaderValue::from_static("same-origin"),
        ))
        // Запрещаем браузеру кэшировать ответы — при разработке
        // это помогает всегда получать свежие HTML/JS/CSS.
        .layer(SetResponseHeaderLayer::if_not_present(
            CACHE_CONTROL,
            HeaderValue::from_static("no-store"),
        ))
        .with_state(state);

    // Внутренний HTTP: по умолчанию только loopback, наружу не публикуется.
    // Публичный вход — HTTPS на 8443 (tlswrap), иначе браузер не даст микрофон
    // и звонки/голос работать не будут.
    let addr = std::env::var("BELKA_ADDR").unwrap_or_else(|_| "127.0.0.1:8081".into());
    println!("Belka запущена на http://{addr}");
    if let Ok(public) = std::env::var("BELKA_PUBLIC_URL") {
        println!("Публичный адрес: {public}");
    }

    let listener = tokio::net::TcpListener::bind(addr).await.unwrap();
    if let Ok(redirect) = std::env::var("BELKA_REDIRECT_ADDR") {
        let port = std::env::var("BELKA_HTTPS_PORT").ok().and_then(|port| port.parse().ok()).unwrap_or(8443);
        tokio::spawn(async move {
            if let Err(error) = web::redirect_listener(&redirect, port).await {
                eprintln!("Белка: HTTP-переадресация на {redirect} не запустилась: {error}");
            }
        });
    }
    axum::serve(listener, app.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap();
}

// JWT-ключ создаётся один раз во внутреннем каталоге Belka и не хранится
// в исходниках или переменных окружения, которые легко случайно вывести в лог.
fn load_jwt_secret(path: &std::path::Path) -> Vec<u8> {
    if let Ok(secret) = fs::read(path) {
        if secret.len() >= 32 {
            return secret;
        }
    }

    let mut secret = vec![0u8; 32];
    fs::File::open("/dev/urandom")
        .and_then(|mut source| source.read_exact(&mut secret))
        .expect("не удалось получить криптографическую случайность");

    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
    {
        Ok(mut file) => {
            use std::io::Write;
            file.write_all(&secret)
                .expect("не удалось сохранить JWT-ключ");
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            let existing = fs::read(path).expect("не удалось прочитать JWT-ключ");
            if existing.len() >= 32 {
                return existing;
            }
            panic!("файл JWT-ключа повреждён");
        }
        Err(error) => panic!("не удалось создать JWT-ключ: {error}"),
    }
    secret
}

// ============================================================
// Регистрация
// ============================================================

#[derive(Deserialize)]
struct RegisterRequest {
    username: String,
    login_secret: String,
    crypto_public_key: String,
    private_key_wrapped: String,
    key_salt: String,
    key_iv: String,
    /// Одноразовый код первого администратора (BELKA_BOOTSTRAP_CODE).
    /// Нужен только на пустой базе; после создания первого аккаунта не проверяется.
    #[serde(default)]
    bootstrap_code: Option<String>,
}

#[derive(Serialize)]
struct AuthResponse {
    id: i64,
    username: String,
    display_name: String,
    token: String,
    avatar_emoji: String,
    crypto_public_key: String,
    private_key_wrapped: String,
    key_salt: String,
    key_iv: String,
    totp_enabled: bool,
}

#[derive(Serialize)]
struct UserResponse {
    id: i64,
    /// Публичный номер без дыр; id остаётся внутренним адресом аккаунта.
    account_no: i64,
    username: String,
    display_name: String,
    avatar_emoji: String,
    crypto_public_key: String,
    bio: String,
    badge: Option<String>,
    badge_url: String,
    dm_policy: String,
    is_admin: bool,
    totp_enabled: bool,
    presence_status: String,
}

/// Примитивная защита от script-spam по авторизации и реконнектов:
/// Argon2 и проверка токенов стоят CPU, а спамерский скрипт гонял бы их
/// без остановки. Лимит — на IP за минуту; за Caddy (VPS) берём
/// X-Forwarded-For только от loopback-прокси, напрямую — реальный IP пира.
/// Это не замена нормальной защиты, а дешёвый фильтр первого уровня:
/// окно скользящее, чистка при каждом обращении (память не течёт).
static RATE_HITS: std::sync::OnceLock<
    Mutex<std::collections::HashMap<String, (std::collections::VecDeque<tokio::time::Instant>, tokio::time::Instant)>>,
> = std::sync::OnceLock::new();

async fn rate_says_ok(bucket: &str, ip: std::net::IpAddr, limit: usize, window: Duration) -> bool {
    let hits = RATE_HITS.get_or_init(|| Mutex::new(std::collections::HashMap::new()));
    let key = format!("{bucket}:{ip}");
    let now = tokio::time::Instant::now();
    let mut map = hits.lock().await;
    // Ключи от подменённого X-Forwarded-For больше не живут вечно: чистим
    // давние и ограничиваем размер, иначе флуд съедает всю память.
    // Старые ключи истекли даже если обращений меньше 10 000: иначе
    // подменённый X-Forwarded-For живёт в карте до перезагрузки роутера.
    {
        use std::sync::atomic::Ordering;
        static CLEAN_LAST: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
        let secs = now_ts();
        let last = CLEAN_LAST.load(Ordering::Relaxed);
        if secs - last >= 60
            && CLEAN_LAST.compare_exchange(last, secs, Ordering::Relaxed, Ordering::Relaxed).is_ok()
        {
            map.retain(|_, (_, last)| now.duration_since(*last) < Duration::from_secs(600));
        }
    }
    if map.len() > 10_000 { return false; }
    let cutoff = now - window;
    let entry = map.entry(key).or_insert_with(|| (std::collections::VecDeque::new(), now));
    let queue = &mut entry.0;
    while queue.front().is_some_and(|at| *at < cutoff) { queue.pop_front(); }
    if queue.len() >= limit { return false; }
    queue.push_back(now);
    // Обновляем last только для принятого запроса: отклонённые не продлевают ключ.
    entry.1 = now;
    true
}

async fn rate_guard(bucket: &str, headers: &HeaderMap, peer: std::net::SocketAddr, limit: usize) -> Result<(), (StatusCode, String)> {
    let ip = if peer.ip().is_loopback() {
        headers
            .get("x-forwarded-for")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(',').next())
            .and_then(|value| value.trim().parse::<std::net::IpAddr>().ok())
            .unwrap_or_else(|| peer.ip())
    } else {
        peer.ip()
    };
    if rate_says_ok(bucket, ip, limit, Duration::from_secs(60)).await {
        Ok(())
    } else {
        Err((StatusCode::TOO_MANY_REQUESTS, "Слишком много попыток. Подождите минуту и попробуйте снова.".into()))
    }
}

async fn register(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<RegisterRequest>,
) -> Result<(StatusCode, HeaderMap, Json<AuthResponse>), (StatusCode, String)> {
    rate_guard("auth", &headers, peer, 8).await?;
    // Реальный Ygg/IP-адрес приходит от tlswrap в доверенном X-Forwarded-For.
    let client_ip = if peer.ip().is_loopback() {
        headers
            .get("x-forwarded-for")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(',').next())
            .and_then(|value| value.trim().parse::<std::net::IpAddr>().ok())
            .unwrap_or_else(|| peer.ip())
    } else {
        peer.ip()
    };
    let ip_key = client_ip.to_string();
    let username = req.username.trim();
    if !valid_nickname(username) {
        return Err((
            StatusCode::BAD_REQUEST,
            "Ник должен быть длиной 2–32 символа и содержать только буквы, цифры, _ или -"
                .to_string(),
        ));
    }
    if !valid_crypto_bundle(&req) {
        return Err((
            StatusCode::BAD_REQUEST,
            "Клиент прислал некорректный E2E-ключ".to_string(),
        ));
    }
    let permit = password_slot()?;
    let hash = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let salt = SaltString::generate(&mut OsRng);
        Argon2::default()
            .hash_password(req.login_secret.as_bytes(), &salt)
            .map(|hash| hash.to_string())
    })
    .await
    .map_err(|error| {
        eprintln!("Belka: password worker failed: {error}");
        (StatusCode::INTERNAL_SERVER_ERROR, "Внутренняя ошибка сервера".to_string())
    })?
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Ошибка хеширования".into(),
        )
    })?;

    let mut tx = state
        .pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(db_err)?;
    // Первый зарегистрировавшийся становится админом Belka: иначе заявки на
    // значки некому рассматривать и функция мертва на пустой установке.
    // Первый аккаунт создаёт администратора только по одноразовому секрету
    // установщика (BELKA_BOOTSTRAP_CODE). Проверка и вставка идут в одной
    // IMMEDIATE-транзакции, поэтому два параллельных запроса не создадут
    // двух администраторов и не обойдут проверку.
    let has_users: i64 = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM users)")
        .fetch_one(&mut *tx)
        .await
        .map_err(db_err)?;
    let bootstrap_admin = has_users == 0;
    if bootstrap_admin {
        let expected = std::env::var("BELKA_BOOTSTRAP_CODE")
            .ok()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Первый администратор не настроен: задайте BELKA_BOOTSTRAP_CODE в окружении сервера"
                        .to_string(),
                )
            })?;
        let provided = req.bootstrap_code.as_deref().unwrap_or("").trim();
        if !constant_time_eq(provided.as_bytes(), expected.as_bytes()) {
            return Err((
                StatusCode::FORBIDDEN,
                "bootstrap_required: Введите код первого администратора (BELKA_BOOTSTRAP_CODE из установки сервера)"
                    .to_string(),
            ));
        }
    }
    // Не более двух аккаунтов с одного адреса (первый админ не считается).
    if !bootstrap_admin {
        let registered: Option<i64> = sqlx::query_scalar("SELECT count FROM registration_ips WHERE ip = ?")
            .bind(&ip_key).fetch_optional(&mut *tx).await.map_err(db_err)?;
        if registered.unwrap_or(0) >= 2 {
            return Err((StatusCode::TOO_MANY_REQUESTS,
                "У вас уже есть два аккаунта — удалите или попросите администратора удалить один из них".to_string()));
        }
    }
    let avatar = unique_avatar(&mut tx).await?;
    let result = sqlx::query(
        "INSERT INTO users (
            username, password_hash, crypto_public_key, private_key_wrapped,
            key_salt, key_iv, avatar_emoji, created_at, is_admin, created_ip
         ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(username)
    .bind(&hash)
    .bind(&req.crypto_public_key)
    .bind(&req.private_key_wrapped)
    .bind(&req.key_salt)
    .bind(&req.key_iv)
    .bind(&avatar)
    .bind(now_ts())
    .bind(if bootstrap_admin { 1 } else { 0 })
    .bind(&ip_key)
    .execute(&mut *tx)
    .await;

    match result {
        Ok(res) => {
            if !bootstrap_admin {
                let now = now_ts();
                sqlx::query(
                    "INSERT INTO registration_ips (ip, count, created_at, updated_at) VALUES (?, 1, ?, ?)
                     ON CONFLICT(ip) DO UPDATE SET count = count + 1, updated_at = excluded.updated_at",
                )
                .bind(&ip_key).bind(now).bind(now)
                .execute(&mut *tx).await.map_err(db_err)?;
            }
            tx.commit().await.map_err(db_err)?;
            let id = res.last_insert_rowid();
            let token = make_token(id, username, 0);
            Ok((
                StatusCode::CREATED,
                session_cookie(&token),
                Json(AuthResponse {
                    id,
                    username: username.to_owned(),
                    display_name: username.to_owned(),
                    token,
                    avatar_emoji: avatar,
                    crypto_public_key: req.crypto_public_key,
                    private_key_wrapped: req.private_key_wrapped,
                    key_salt: req.key_salt,
                    key_iv: req.key_iv,
                    totp_enabled: false,
                }),
            ))
        }
        Err(e) => {
            let message = if e.to_string().contains("UNIQUE") {
                "Имя уже занято".to_string()
            } else {
                "Ошибка базы данных".to_string()
            };
            Err((StatusCode::CONFLICT, message))
        }
    }
}

fn valid_nickname(nickname: &str) -> bool {
    let count = nickname.chars().count();
    (2..=32).contains(&count)
        && nickname
            .chars()
            .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '-'))
}

fn valid_crypto_bundle(req: &RegisterRequest) -> bool {
    valid_base64(&req.login_secret, 32..=32)
        && req.crypto_public_key.len() == 88
        && BASE64
            .decode(&req.crypto_public_key)
            .is_ok_and(|key| key.len() == 65 && key[0] == 4)
        && valid_base64(&req.private_key_wrapped, 64..=256)
        && valid_base64(&req.key_salt, 16..=16)
        && valid_base64(&req.key_iv, 12..=12)
}

fn valid_base64(value: &str, size: std::ops::RangeInclusive<usize>) -> bool {
    value.len() <= size.end().div_ceil(3) * 4
        && BASE64
            .decode(value)
            .is_ok_and(|bytes| size.contains(&bytes.len()))
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

async fn backup_database(source: &str, destination: &str) -> Result<(), sqlx::Error> {
    use sqlx::ConnectOptions as _;

    let mut source = SqliteConnectOptions::new().filename(source).connect().await?;
    sqlx::query("VACUUM INTO ?").bind(destination).execute(&mut source).await?;
    let mut snapshot = SqliteConnectOptions::new()
        .filename(destination).read_only(true).connect().await?;
    let checks: Vec<String> = sqlx::query_scalar("PRAGMA quick_check")
        .fetch_all(&mut snapshot).await?;
    if checks != ["ok"] {
        return Err(sqlx::Error::Protocol(format!("invalid SQLite snapshot: {checks:?}")));
    }
    Ok(())
}

async fn migrate_avatar_constraint(pool: &sqlx::SqlitePool) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let schema: String =
        sqlx::query_scalar("SELECT sql FROM sqlite_schema WHERE type = 'table' AND name = 'users'")
            .fetch_one(&mut *tx).await?;
    if schema.contains("avatar_emoji          TEXT NOT NULL UNIQUE") {
        let replacement = schema
            .replacen("CREATE TABLE users", "CREATE TABLE users_new", 1)
            .replacen("avatar_emoji          TEXT NOT NULL UNIQUE", "avatar_emoji TEXT NOT NULL", 1);
        let sequence: Option<i64> =
            sqlx::query_scalar("SELECT seq FROM sqlite_sequence WHERE name = 'users'")
                .fetch_optional(&mut *tx).await?;
        sqlx::query(&replacement).execute(&mut *tx).await?;
        for sql in [
            "INSERT INTO users_new SELECT * FROM users",
            "DROP TABLE users",
            "ALTER TABLE users_new RENAME TO users",
        ] {
            sqlx::query(sql).execute(&mut *tx).await?;
        }
        if let Some(sequence) = sequence {
            sqlx::query("INSERT INTO sqlite_sequence (name, seq)
                         SELECT 'users', ? WHERE NOT EXISTS (SELECT 1 FROM sqlite_sequence WHERE name = 'users')")
                .bind(sequence).execute(&mut *tx).await?;
            sqlx::query("UPDATE sqlite_sequence SET seq = MAX(seq, ?) WHERE name = 'users'")
                .bind(sequence).execute(&mut *tx).await?;
        }
    }
    sqlx::query("CREATE INDEX IF NOT EXISTS users_avatar ON users(avatar_emoji)")
        .execute(&mut *tx).await?;
    tx.commit().await
}

async fn unique_avatar(conn: &mut sqlx::SqliteConnection) -> Result<String, (StatusCode, String)> {
    const EMOJI: &[&str] = &[
        "🐻", "🐼", "🦊", "🐸", "🐵", "🐧", "🦉", "🐺", "🐱", "🐶", "🦄", "🐙", "🦋", "🐝", "🐢",
        "🦖", "🐬", "🦈", "🦩", "🦔", "🐰", "🦝", "🦦", "🦭", "🐨", "🐯", "🦁", "🐮", "🐷", "🐹",
        "🐭", "🐤", "🦆", "🦚", "🦜", "🦇", "🐲", "🐳", "🦕", "🐞", "🪲", "🕷️", "🐌", "🦀", "🦐",
        "🦑", "🐠", "🐡", "🌻", "🌙", "⭐", "🔥", "💎", "🍀", "🍄", "🍓", "🍉", "🥝", "🍋", "🥑",
        "🎧", "🎨", "🎲", "🪁", "🚀", "🛸", "🎸", "🎹", "⚡", "🌈", "🧩", "🪐",
    ];
    let mut query = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
        "SELECT DISTINCT avatar_emoji FROM users WHERE avatar_emoji IN (",
    );
    let mut values = query.separated(", ");
    for emoji in EMOJI {
        values.push_bind(*emoji);
    }
    values.push_unseparated(")");
    let used: Vec<String> = query.build_query_scalar().fetch_all(&mut *conn).await.map_err(db_err)?;
    let used: std::collections::HashSet<&str> = used.iter().map(String::as_str).collect();
    let mut start = (OsRng.next_u32() as usize) % EMOJI.len();
    for _ in 0..EMOJI.len() {
        let emoji = EMOJI[start];
        if !used.contains(emoji) {
            return Ok(emoji.to_owned());
        }
        start = (start + 1) % EMOJI.len();
    }
    // Пул уникальных эмодзи исчерпан: уникальность аккаунта не должна
    // зависеть от количества эмодзи, поэтому разрешаем повтор аватара.
    Ok(EMOJI[(OsRng.next_u32() as usize) % EMOJI.len()].to_owned())
}

// ============================================================
// Вход
// ============================================================

#[derive(Deserialize)]
struct LoginRequest {
    username: String,
    login_secret: String,
    totp_code: Option<String>,
}

#[derive(sqlx::FromRow)]
struct LoginAccount {
    id: i64,
    username: String,
    display_name: String,
    password_hash: String,
    avatar_emoji: String,
    crypto_public_key: String,
    private_key_wrapped: String,
    key_salt: String,
    key_iv: String,
    totp_secret: Option<String>,
    totp_enabled: bool,
    auth_version: i64,
}

async fn login(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<LoginRequest>,
) -> Result<(HeaderMap, Json<AuthResponse>), (StatusCode, String)> {
    rate_guard("auth", &headers, peer, 8).await?;
    if !valid_base64(&req.login_secret, 32..=32) {
        return Err((StatusCode::UNAUTHORIZED, "Неверное имя или пароль".into()));
    }
    let row: Option<LoginAccount> = sqlx::query_as(
        "SELECT id, username, COALESCE(NULLIF(display_name, ''), username) AS display_name, password_hash, avatar_emoji, crypto_public_key,
                private_key_wrapped, key_salt, key_iv, totp_secret, totp_enabled, auth_version
         FROM users WHERE username = ?",
    )
    .bind(req.username.trim())
    .fetch_optional(&state.pool)
    .await
    .map_err(db_err)?;

    let account = match row {
        Some(account) => account,
        None => {
            // Dummy verification keeps the response time close to a wrong
            // password for an existing account (no username enumeration).
            if let Some(dummy) = DUMMY_LOGIN_HASH.get().cloned() {
                let _ = verify_password(req.login_secret, dummy).await;
            }
            return Err(invalid_credentials());
        }
    };
    verify_password(req.login_secret, account.password_hash).await?;
    if account.totp_enabled {
        let code = req
            .totp_code
            .ok_or((StatusCode::PRECONDITION_REQUIRED, "Введите код 2FA".into()))?;
        let step = totp_step(&state, account.id, account.totp_secret.as_deref(), &code).await?;
        let accepted = sqlx::query(
            "UPDATE users SET totp_last_step = ?1
             WHERE id = ?2 AND auth_version = ?3 AND totp_last_step < ?1",
        )
        .bind(step)
        .bind(account.id)
        .bind(account.auth_version)
        .execute(&state.pool)
        .await
        .map_err(db_err)?
        .rows_affected();
        if accepted == 0 {
            return Err(invalid_totp());
        }
    }
    let token = make_token(account.id, &account.username, account.auth_version);
    Ok((session_cookie(&token), Json(AuthResponse {
        id: account.id,
        username: account.username.clone(),
        display_name: account.display_name,
        token,
        avatar_emoji: account.avatar_emoji,
        crypto_public_key: account.crypto_public_key,
        private_key_wrapped: account.private_key_wrapped,
        key_salt: account.key_salt,
        key_iv: account.key_iv,
        totp_enabled: account.totp_enabled,
    })))
}

fn invalid_credentials() -> (StatusCode, String) {
    (StatusCode::UNAUTHORIZED, "Неверное имя или пароль".into())
}

fn password_slot() -> Result<tokio::sync::SemaphorePermit<'static>, (StatusCode, String)> {
    PASSWORD_WORK.try_acquire().map_err(|_| {
        (
            StatusCode::TOO_MANY_REQUESTS,
            "Сервер проверяет другие пароли. Повторите вход.".into(),
        )
    })
}

async fn verify_password(secret: String, hash: String) -> Result<(), (StatusCode, String)> {
    if !valid_base64(&secret, 32..=32) {
        return Err(invalid_credentials());
    }
    let permit = password_slot()?;
    let valid = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        PasswordHash::new(&hash).is_ok_and(|hash| {
            Argon2::default()
                .verify_password(secret.as_bytes(), &hash)
                .is_ok()
        })
    })
    .await
    .unwrap_or_else(|error| {
        eprintln!("Belka: password worker failed: {error}");
        false
    });
    valid.then_some(()).ok_or_else(invalid_credentials)
}

fn invalid_totp() -> (StatusCode, String) {
    (
        StatusCode::UNAUTHORIZED,
        "Код 2FA неверен или уже использован. Дождитесь нового кода.".into(),
    )
}

async fn totp_step(
    state: &AppState,
    user_id: i64,
    secret: Option<&str>,
    code: &str,
) -> Result<i64, (StatusCode, String)> {
    let now = now_ts();
    {
        let mut attempts = state.totp_attempts.lock().await;
        let attempt = attempts.entry(user_id).or_insert((now, 0));
        if now >= attempt.0 + 60 {
            *attempt = (now, 0);
        }
        if attempt.1 >= 5 {
            return Err((
                StatusCode::TOO_MANY_REQUESTS,
                "Слишком много попыток 2FA. Подождите минуту.".into(),
            ));
        }
        attempt.1 += 1;
    }
    let secret = secret
        .and_then(|key| data_encoding::BASE32_NOPAD.decode(key.as_bytes()).ok())
        .ok_or((StatusCode::CONFLICT, "Сначала создайте ключ 2FA".into()))?;
    let totp = totp_rs::Builder::new()
        .with_secret(totp_rs::Secret::new(secret.into_boxed_slice()))
        .build()
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Ошибка настройки 2FA".into(),
            )
        })?;
    totp.check(code, now as u64)
        .map(|step| step as i64)
        .ok_or_else(invalid_totp)
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
enum TotpAction {
    Prepare,
    Enable { code: String },
    Disable { code: String },
}

#[derive(Deserialize)]
struct TotpRequest {
    login_secret: String,
    #[serde(flatten)]
    action: TotpAction,
}

async fn configure_totp(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<TotpRequest>,
) -> Result<(HeaderMap, Json<serde_json::Value>), (StatusCode, String)> {
    let (id, username, version) = authenticated_user(&headers, &state.pool).await?;
    let (hash, secret, enabled): (String, Option<String>, bool) =
        sqlx::query_as("SELECT password_hash, totp_secret, totp_enabled FROM users WHERE id = ?")
            .bind(id)
            .fetch_one(&state.pool)
            .await
            .map_err(db_err)?;
    verify_password(req.login_secret, hash).await?;
    let next_enabled = match req.action {
        TotpAction::Prepare if !enabled => {
            let mut bytes = [0; 20];
            OsRng.fill_bytes(&mut bytes);
            let secret = data_encoding::BASE32_NOPAD.encode(&bytes);
            let result = sqlx::query(
                "UPDATE users SET totp_secret = ? WHERE id = ? AND auth_version = ? AND NOT totp_enabled",
            )
            .bind(&secret)
            .bind(id)
            .bind(version)
            .execute(&state.pool)
            .await
            .map_err(db_err)?;
            if result.rows_affected() != 1 {
                return Err((StatusCode::CONFLICT, "Настройки 2FA уже изменились".into()));
            }
            return Ok((HeaderMap::new(), Json(serde_json::json!({ "secret": secret }))));
        }
        TotpAction::Enable { .. } if !enabled => true,
        TotpAction::Disable { .. } if enabled => false,
        _ => return Err((StatusCode::CONFLICT, "Настройки 2FA уже изменились".into())),
    };
    let code = match req.action {
        TotpAction::Enable { code } | TotpAction::Disable { code } => code,
        TotpAction::Prepare => unreachable!(),
    };
    let step = totp_step(&state, id, secret.as_deref(), &code).await?;
    let changed = sqlx::query(
        "UPDATE users SET totp_enabled = ?1, totp_secret = CASE WHEN ?1 THEN totp_secret END,
                          totp_last_step = CASE WHEN ?1 THEN ?2 ELSE -1 END, auth_version = auth_version + 1
         WHERE id = ?3 AND auth_version = ?4 AND totp_secret = ?5 AND totp_last_step < ?2",
    )
    .bind(next_enabled)
    .bind(step)
    .bind(id)
    .bind(version)
    .bind(secret)
    .execute(&state.pool)
    .await
    .map_err(db_err)?
    .rows_affected();
    if changed == 0 {
        return Err(invalid_totp());
    }
    broadcast(
        &state.tx,
        vec![id],
        serde_json::json!({ "type": "sessions_changed", "data": { "version": version + 1 } }),
    );
    let token = make_token(id, &username, version + 1);
    Ok((session_cookie(&token), Json(serde_json::json!({
        "totp_enabled": next_enabled,
    }))))
}

// ============================================================
// Гостевой вход (только имя, без пароля)
// ============================================================

async fn join() -> (StatusCode, &'static str) {
    (
        StatusCode::GONE,
        "Гостевой вход отключён: для Belka нужны ник и пароль.",
    )
}

// ============================================================
// "Кто я"
// ============================================================

async fn me(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<UserResponse>, (StatusCode, String)> {
    let (id, _) = current_user(&headers, &state.pool).await?;
    let (
        username,
        display_name,
        avatar_emoji,
        crypto_public_key,
        bio,
        badge,
        badge_url,
        dm_policy,
        is_admin,
        totp_enabled,
        presence_status,
    ): (String, String, String, String, String, Option<String>, String, String, i64, i64, String) = sqlx::query_as(
        "SELECT username, COALESCE(NULLIF(display_name, ''), username), avatar_emoji, crypto_public_key, bio, badge, badge_url,
                dm_policy, is_admin, totp_enabled, presence_status
         FROM users WHERE id = ?",
    )
    .bind(id)
    .fetch_one(&state.pool)
    .await
    .map_err(db_err)?;
    let account_no = account_number(&state.pool, id).await.map_err(db_err)?;
    Ok(Json(UserResponse {
        id,
        account_no,
        username,
        display_name,
        avatar_emoji,
        crypto_public_key,
        bio,
        badge,
        badge_url,
        dm_policy,
        is_admin: is_admin != 0,
        totp_enabled: totp_enabled != 0,
        presence_status,
    }))
}

#[derive(Deserialize)]
struct PresenceStatusInput { status: String }

async fn set_presence_status(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<PresenceStatusInput>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let (user_id, _) = current_user(&headers, &state.pool).await?;
    if !matches!(input.status.as_str(), "online" | "dnd" | "invisible") {
        return Err(bad_request("Неизвестный статус присутствия"));
    }
    let updated = sqlx::query(
        "UPDATE users SET presence_status = ? WHERE id = ? AND presence_status != ?",
    )
        .bind(&input.status)
        .bind(user_id)
        .bind(&input.status)
        .execute(&state.pool)
        .await
        .map_err(db_err)?;
    if updated.rows_affected() > 0 {
        publish_presence(&state, user_id).await;
    }
    Ok(Json(serde_json::json!({ "status": input.status })))
}

// ------------------------------------------------------------
// Выход
// ------------------------------------------------------------

async fn logout(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<(StatusCode, HeaderMap), (StatusCode, String)> {
    let Some(token) = session_token(&headers) else {
        return Ok((StatusCode::OK, cleared_cookie()));
    };
    if let Ok(claims) = decode_token(&token) {
        let digest = Sha256::digest(token.as_bytes());
        let _ = sqlx::query("INSERT OR REPLACE INTO revoked_sessions (digest, expires_at) VALUES (?, ?)")
            .bind(digest.as_slice()).bind(claims.exp as i64)
            .execute(&state.pool).await.map_err(db_err)?;
        broadcast(&state.tx, vec![user_id_from_claims(&claims)], serde_json::json!({
            "type": "session_revoked", "data": {}
        }));
    }

    // Куку гасим тем же ответом, иначе следующий /me снова узнает человека.
    Ok((StatusCode::OK, cleared_cookie()))
}

// ============================================================
// Права, роли и каналы
// ============================================================

/// Полномочия роли лежат JSON-объектом в `server_roles.permissions`.
/// `#[serde(default)]` здесь принципиален: сервер, созданный прошлой версией,
/// имеет в базе только `send_messages` и `join_voice`. Без default такой
/// разбор падал бы, и старые серверы перестали бы открываться вовсе.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Perms {
    manage_server: bool,
    manage_roles: bool,
    manage_channels: bool,
    invite: bool,
    kick: bool,
    ban: bool,
    send_messages: bool,
    join_voice: bool,
}

/// Полный набор прав. Владельцу сервера — всегда, независимо от роли:
/// иначе он мог бы создать роль без `manage_roles`, назначить её себе и
/// потерять собственный сервер.
const ELEVATED_DEFAULT: &str = r#"{"manage_server":true,"manage_roles":true,"manage_channels":true,"invite":true,"kick":true,"ban":true,"send_messages":true,"join_voice":true}"#;
/// Что получает обычный участник сервера.
const MEMBER_DEFAULT: &str = r#"{"send_messages":true,"join_voice":true}"#;

/// Сколько каналов допускает сервер. Ограничение осознанное: слабый роутер и
/// небольшая компания, а не публичный сервис с сотнями каналов.
const MAX_TEXT_CHANNELS: i64 = 4;
const MAX_VOICE_CHANNELS: i64 = 2;
const VOICE_ROOM_CAPACITY: usize = 20;

impl Perms {
    fn all() -> Self {
        Self {
            manage_server: true,
            manage_roles: true,
            manage_channels: true,
            invite: true,
            kick: true,
            ban: true,
            send_messages: true,
            join_voice: true,
        }
    }

    /// Беседа без сервера (личка или группа): ролей там нет, но писать,
    /// звонить и включать трансляцию должно быть можно.
    fn direct_member() -> Self {
        Self {
            send_messages: true,
            join_voice: true,
            ..Self::default()
        }
    }

    /// Битая запись прав не должна давать прав: `default` — это всё `false`.
    fn parse(raw: &str) -> Self {
        serde_json::from_str(raw).unwrap_or_default()
    }

    fn can_grant(&self, desired: &Self) -> bool {
        let common = (!desired.manage_server || self.manage_server)
            && (!desired.manage_roles || self.manage_roles)
            && (!desired.manage_channels || self.manage_channels)
            && (!desired.invite || self.invite)
            && (!desired.kick || self.kick)
            && (!desired.ban || self.ban)
            && (!desired.send_messages || self.send_messages)
            && (!desired.join_voice || self.join_voice);
        common
    }
}

fn valid_color(color: &str) -> bool {
    let bytes = color.as_bytes();
    bytes.len() == 7 && bytes[0] == b'#' && bytes[1..].iter().all(u8::is_ascii_hexdigit)
}

/// Права пользователя на сервере. `None` — он не участник сервера.
async fn server_perms(
    pool: &SqlitePool,
    server_id: i64,
    user_id: i64,
) -> Result<Option<Perms>, (StatusCode, String)> {
    let owner: Option<(i64,)> = sqlx::query_as("SELECT owner_id FROM servers WHERE id = ?")
        .bind(server_id)
        .fetch_optional(pool)
        .await
        .map_err(db_err)?;
    let Some((owner_id,)) = owner else {
        return Ok(None);
    };

    // Администратор Belka может управлять каналами и настройками любого сервера,
    // даже если на нём у него нет роли с manage_channels/manage_server.
    if is_admin(pool, user_id).await? {
        return Ok(Some(Perms::all()));
    }

    let member: Option<(String, Option<i64>)> = sqlx::query_as(
        "SELECT role, role_id FROM server_members WHERE server_id = ? AND user_id = ?",
    )
    .bind(server_id)
    .bind(user_id)
    .fetch_optional(pool)
    .await
    .map_err(db_err)?;
    let Some((role, role_id)) = member else {
        return Ok(None);
    };

    if user_id == owner_id {
        return Ok(Some(Perms::all()));
    }

    if let Some(role_id) = role_id {
        let raw: Option<(String,)> =
            sqlx::query_as("SELECT permissions FROM server_roles WHERE id = ? AND server_id = ?")
                .bind(role_id)
                .bind(server_id)
                .fetch_optional(pool)
                .await
                .map_err(db_err)?;
        if let Some((raw,)) = raw {
            return Ok(Some(Perms::parse(&raw)));
        }
    }

    // Роль не назначена (запись из старой версии) — решаем по текстовому полю.
    Ok(Some(if role == "admin" {
        Perms::parse(ELEVATED_DEFAULT)
    } else {
        Perms::parse(MEMBER_DEFAULT)
    }))
}

/// Права в контексте беседы: для канала сервера — права сервера, для лички и
/// группы — базовый набор участника.
async fn conversation_perms(
    pool: &SqlitePool,
    conversation_id: i64,
    user_id: i64,
) -> Result<Option<Perms>, (StatusCode, String)> {
    let member: Option<(i64,)> = sqlx::query_as(
        "SELECT user_id FROM conversation_members WHERE conversation_id = ? AND user_id = ?",
    )
    .bind(conversation_id)
    .bind(user_id)
    .fetch_optional(pool)
    .await
    .map_err(db_err)?;
    if member.is_none() {
        return Ok(None);
    }

    let conversation: Option<(Option<i64>,)> =
        sqlx::query_as("SELECT server_id FROM conversations WHERE id = ?")
            .bind(conversation_id)
            .fetch_optional(pool)
            .await
            .map_err(db_err)?;

    match conversation {
        Some((Some(server_id),)) => server_perms(pool, server_id, user_id).await,
        Some((None,)) => Ok(Some(Perms::direct_member())),
        None => Ok(None),
    }
}

/// Уровень участника: владелец — выше всех, дальше по `rank` роли. Нужен,
/// чтобы нельзя было выгнать того, кто стоит выше тебя по роли.
async fn member_level(pool: &SqlitePool, server_id: i64, user_id: i64) -> i64 {
    let owner: Option<(i64,)> = sqlx::query_as("SELECT owner_id FROM servers WHERE id = ?")
        .bind(server_id)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten();
    if matches!(owner, Some((owner_id,)) if owner_id == user_id) {
        return 1000;
    }
    if sqlx::query_scalar::<_, i64>("SELECT is_admin FROM users WHERE id = ?")
        .bind(user_id)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
        .is_some_and(|flag| flag != 0)
    {
        return 1000;
    }
    let role: Option<(Option<i64>,)> =
        sqlx::query_as("SELECT role_id FROM server_members WHERE server_id = ? AND user_id = ?")
            .bind(server_id)
            .bind(user_id)
            .fetch_optional(pool)
            .await
            .ok()
            .flatten();
    let Some((Some(role_id),)) = role else {
        return 0;
    };
    sqlx::query_scalar("SELECT rank FROM server_roles WHERE id = ? AND server_id = ?")
        .bind(role_id)
        .bind(server_id)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
        .unwrap_or(0)
}

/// Роль владельца трогать нельзя: она — то, что делает его владельцем.
async fn owner_role_id(pool: &SqlitePool, server_id: i64) -> Option<i64> {
    sqlx::query_scalar(
        "SELECT m.role_id FROM server_members m
         JOIN servers s ON s.id = m.server_id
         WHERE m.server_id = ? AND m.user_id = s.owner_id",
    )
    .bind(server_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
    .flatten()
}

fn forbidden(message: &str) -> (StatusCode, String) {
    (StatusCode::FORBIDDEN, message.to_owned())
}

fn bad_request(message: &str) -> (StatusCode, String) {
    (StatusCode::BAD_REQUEST, message.to_owned())
}

async fn conversation_members(pool: &SqlitePool, conversation_id: i64) -> Vec<i64> {
    sqlx::query_scalar("SELECT user_id FROM conversation_members WHERE conversation_id = ?")
        .bind(conversation_id)
        .fetch_all(pool)
        .await
        .unwrap_or_default()
}

#[derive(Serialize)]
struct RoleSummary {
    id: i64,
    name: String,
    color: String,
    rank: i64,
    permissions: Perms,
}

async fn list_roles(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(server_id): Path<i64>,
) -> Result<Json<Vec<RoleSummary>>, (StatusCode, String)> {
    let (user_id, _) = current_user(&headers, &state.pool).await?;
    if server_perms(&state.pool, server_id, user_id).await?.is_none() {
        return Err(forbidden("Нет доступа к серверу"));
    }
    let owner_role = owner_role_id(&state.pool, server_id).await;
    let rows: Vec<(i64, String, String, String, i64)> = sqlx::query_as(
        "SELECT id, name, color, permissions, rank FROM server_roles
         WHERE server_id = ? ORDER BY rank DESC, id",
    )
    .bind(server_id)
    .fetch_all(&state.pool)
    .await
    .map_err(db_err)?;

    Ok(Json(
        rows.into_iter()
            .map(|(id, name, color, permissions, rank)| RoleSummary {
                id,
                name,
                color,
                rank: if Some(id) == owner_role { 1000 } else { rank },
                permissions: Perms::parse(&permissions),
            })
            .collect(),
    ))
}

#[derive(Deserialize)]
struct CreateRoleRequest {
    name: String,
    #[serde(default)]
    color: String,
    #[serde(default)]
    permissions: Perms,
    #[serde(default)]
    rank: i64,
}

fn valid_role_name(name: &str) -> bool {
    (1..=32).contains(&name.chars().count()) && !name.chars().any(char::is_control)
}

async fn create_role(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(server_id): Path<i64>,
    Json(req): Json<CreateRoleRequest>,
) -> Result<(StatusCode, Json<RoleSummary>), (StatusCode, String)> {
    let (user_id, _) = current_user(&headers, &state.pool).await?;
    let perms = server_perms(&state.pool, server_id, user_id)
        .await?
        .ok_or_else(|| forbidden("Нет доступа к серверу"))?;
    if !perms.manage_roles {
        return Err(forbidden("Нет права управлять ролями"));
    }

    let name = req.name.trim();
    if !valid_role_name(name) {
        return Err(bad_request("Название роли: 1–32 символа"));
    }
    if !req.color.is_empty() && !valid_color(&req.color) {
        return Err(bad_request("Цвет роли — в формате #rrggbb"));
    }
    // Роль выше или равна собственной может обойти иерархию: создавать такие
    // разрешено только владельцу.
    let my_level = member_level(&state.pool, server_id, user_id).await;
    let rank = req.rank.clamp(0, 99);
    if rank >= my_level {
        return Err(forbidden("Ранг роли должен быть ниже вашего"));
    }
    if !perms.can_grant(&req.permissions) {
        return Err(forbidden("Нельзя выдать права, которых у вас нет"));
    }

    let result = sqlx::query(
        "INSERT INTO server_roles (server_id, name, permissions, rank, color)
         VALUES (?, ?, ?, ?, ?)",
    )
    .bind(server_id)
    .bind(name)
    .bind(serde_json::to_string(&req.permissions).unwrap_or_else(|_| "{}".into()))
    .bind(rank)
    .bind(&req.color)
    .execute(&state.pool)
    .await;

    let id = match result {
        Ok(done) => done.last_insert_rowid(),
        Err(error) if error.to_string().contains("UNIQUE") => {
            return Err((StatusCode::CONFLICT, "Роль с таким названием уже есть".into()));
        }
        Err(error) => return Err(db_err(error)),
    };

    Ok((
        StatusCode::CREATED,
        Json(RoleSummary {
            id,
            name: name.to_owned(),
            color: req.color,
            rank,
            permissions: req.permissions,
        }),
    ))
}

#[derive(Deserialize)]
struct UpdateRoleRequest {
    name: Option<String>,
    color: Option<String>,
    permissions: Option<Perms>,
    rank: Option<i64>,
}

async fn update_role(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((server_id, role_id)): Path<(i64, i64)>,
    Json(req): Json<UpdateRoleRequest>,
) -> Result<Json<RoleSummary>, (StatusCode, String)> {
    let (user_id, _) = current_user(&headers, &state.pool).await?;
    let perms = server_perms(&state.pool, server_id, user_id)
        .await?
        .ok_or_else(|| forbidden("Нет доступа к серверу"))?;
    if !perms.manage_roles {
        return Err(forbidden("Нет права управлять ролями"));
    }
    if owner_role_id(&state.pool, server_id).await == Some(role_id) {
        return Err(forbidden("Роль владельца изменить нельзя"));
    }

    let current: Option<(String, String, String, i64)> = sqlx::query_as(
        "SELECT name, color, permissions, rank FROM server_roles WHERE id = ? AND server_id = ?",
    )
    .bind(role_id)
    .bind(server_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(db_err)?;
    let Some((old_name, old_color, old_permissions, old_rank)) = current else {
        return Err((StatusCode::NOT_FOUND, "Роль не найдена".into()));
    };

    let name = req.name.as_deref().map(str::trim).unwrap_or(&old_name);
    if !valid_role_name(name) {
        return Err(bad_request("Название роли: 1–32 символа"));
    }
    let color = req.color.as_deref().unwrap_or(&old_color);
    if !color.is_empty() && !valid_color(color) {
        return Err(bad_request("Цвет роли — в формате #rrggbb"));
    }
    let rank = req.rank.unwrap_or(old_rank).clamp(0, 99);
    let my_level = member_level(&state.pool, server_id, user_id).await;
    if old_rank >= my_level || rank >= my_level {
        return Err(forbidden("Ранг роли должен быть ниже вашего"));
    }
    if req.permissions.as_ref().is_some_and(|desired| !perms.can_grant(desired)) {
        return Err(forbidden("Нельзя выдать права, которых у вас нет"));
    }
    let permissions = req
        .permissions
        .clone()
        .map(|perms| serde_json::to_string(&perms).unwrap_or_else(|_| "{}".into()))
        .unwrap_or(old_permissions);

    sqlx::query(
        "UPDATE server_roles SET name = ?, color = ?, permissions = ?, rank = ?
         WHERE id = ? AND server_id = ?",
    )
    .bind(name)
    .bind(color)
    .bind(&permissions)
    .bind(rank)
    .bind(role_id)
    .bind(server_id)
    .execute(&state.pool)
    .await
    .map_err(|error| {
        if error.to_string().contains("UNIQUE") {
            (StatusCode::CONFLICT, "Роль с таким названием уже есть".to_string())
        } else {
            db_err(error)
        }
    })?;

    Ok(Json(RoleSummary {
        id: role_id,
        name: name.to_owned(),
        color: color.to_owned(),
        rank,
        permissions: Perms::parse(&permissions),
    }))
}

async fn delete_role(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((server_id, role_id)): Path<(i64, i64)>,
) -> Result<StatusCode, (StatusCode, String)> {
    let (user_id, _) = current_user(&headers, &state.pool).await?;
    let perms = server_perms(&state.pool, server_id, user_id)
        .await?
        .ok_or_else(|| forbidden("Нет доступа к серверу"))?;
    if !perms.manage_roles {
        return Err(forbidden("Нет права управлять ролями"));
    }
    if owner_role_id(&state.pool, server_id).await == Some(role_id) {
        return Err(forbidden("Роль владельца удалить нельзя"));
    }
    let rank: Option<i64> = sqlx::query_scalar("SELECT rank FROM server_roles WHERE id = ? AND server_id = ?")
        .bind(role_id)
        .bind(server_id)
        .fetch_optional(&state.pool)
        .await
        .map_err(db_err)?;
    if rank.unwrap_or(-1) >= member_level(&state.pool, server_id, user_id).await {
        return Err(forbidden("Нельзя удалить роль вашего ранга или выше"));
    }

    let mut tx = state.pool.begin().await.map_err(db_err)?;
    // Сначала снимаем роль с людей, иначе они остались бы с висящим role_id
    // и потеряли доступ к каналам.
    let member_role: Option<i64> = sqlx::query_scalar(
        "SELECT id FROM server_roles WHERE server_id = ? AND name = 'Участник' AND id != ?",
    )
    .bind(server_id)
    .bind(role_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(db_err)?;
    sqlx::query(
        "UPDATE server_members SET role_id = ?, role = 'member'
         WHERE server_id = ? AND role_id = ? AND role != 'owner'",
    )
    .bind(member_role)
    .bind(server_id)
    .bind(role_id)
    .execute(&mut *tx)
    .await
    .map_err(db_err)?;
    let removed = sqlx::query("DELETE FROM server_roles WHERE id = ? AND server_id = ?")
        .bind(role_id)
        .bind(server_id)
        .execute(&mut *tx)
        .await
        .map_err(db_err)?;
    if removed.rows_affected() == 0 {
        return Err((StatusCode::NOT_FOUND, "Роль не найдена".into()));
    }
    tx.commit().await.map_err(db_err)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct AssignRoleRequest {
    role_id: Option<i64>,
}

async fn assign_role(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((server_id, target_id)): Path<(i64, i64)>,
    Json(req): Json<AssignRoleRequest>,
) -> Result<StatusCode, (StatusCode, String)> {
    let (user_id, _) = current_user(&headers, &state.pool).await?;
    let perms = server_perms(&state.pool, server_id, user_id)
        .await?
        .ok_or_else(|| forbidden("Нет доступа к серверу"))?;
    if !perms.manage_roles {
        return Err(forbidden("Нет права управлять ролями"));
    }
    if target_id == user_id {
        return Err(forbidden("Свою роль менять нельзя"));
    }

    let owner_id: i64 = sqlx::query_scalar("SELECT owner_id FROM servers WHERE id = ?")
        .bind(server_id)
        .fetch_optional(&state.pool)
        .await
        .map_err(db_err)?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Сервер не найден".to_string()))?;
    if target_id == owner_id {
        return Err(forbidden("Роль владельца менять нельзя"));
    }

    // Нельзя поднять человека выше себя: иерархия должна оставаться иерархией.
    let my_level = member_level(&state.pool, server_id, user_id).await;
    let target_level = member_level(&state.pool, server_id, target_id).await;
    if my_level <= target_level && my_level != 1000 {
        return Err(forbidden("Этот участник не ниже вас по роли"));
    }

    let (role_id, role_name): (Option<i64>, String) = match req.role_id {
        Some(role_id) => {
            let role: Option<(String, i64, String)> =
                sqlx::query_as("SELECT name, rank, permissions FROM server_roles WHERE id = ? AND server_id = ?")
                    .bind(role_id)
                    .bind(server_id)
                    .fetch_optional(&state.pool)
                    .await
                    .map_err(db_err)?;
            let Some((name, rank, desired)) = role else {
                return Err((StatusCode::NOT_FOUND, "Роль не найдена".into()));
            };
            if rank >= my_level {
                return Err(forbidden("Эта роль не ниже вашей"));
            }
            if !perms.can_grant(&Perms::parse(&desired)) {
                return Err(forbidden("Нельзя выдать права, которых у вас нет"));
            }
            if owner_role_id(&state.pool, server_id).await == Some(role_id) {
                return Err(forbidden("Второго владельца быть не может"));
            }
            (Some(role_id), name)
        }
        None => (None, "Участник".to_string()),
    };

    let member_role: Option<i64> = sqlx::query_scalar(
        "SELECT id FROM server_roles WHERE server_id = ? AND name = 'Участник' LIMIT 1",
    )
    .bind(server_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(db_err)?;

    let changed = sqlx::query(
        "UPDATE server_members SET role_id = COALESCE(?, ?), role = ?
         WHERE server_id = ? AND user_id = ?",
    )
    .bind(role_id)
    .bind(member_role)
    .bind(if role_name == "Администратор" { "admin" } else { "member" })
    .bind(server_id)
    .bind(target_id)
    .execute(&state.pool)
    .await
    .map_err(db_err)?;

    if changed.rows_affected() == 0 {
        return Err((StatusCode::NOT_FOUND, "Участник не найден".into()));
    }

    let recipients = conversation_members_of_server(&state.pool, server_id).await;
    broadcast(
        &state.tx,
        recipients,
        serde_json::json!({
            "type": "member_role_changed",
            "data": { "server_id": server_id, "user_id": target_id, "role": role_name }
        }),
    );

    Ok(StatusCode::NO_CONTENT)
}

/// Все участники сервера: нужны для рассылки событий об изменениях.
async fn conversation_members_of_server(pool: &SqlitePool, server_id: i64) -> Vec<i64> {
    sqlx::query_scalar("SELECT user_id FROM server_members WHERE server_id = ?")
        .bind(server_id)
        .fetch_all(pool)
        .await
        .unwrap_or_default()
}

#[derive(Serialize)]
struct ChannelSummary {
    id: i64,
    name: String,
    kind: String,
    voice_members: Vec<VoiceMember>,
}

#[derive(Serialize, sqlx::FromRow)]
struct VoiceMember {
    user_id: i64,
    username: String,
    display_name: String,
    avatar_emoji: String,
    badge: Option<String>,
    admin_muted: bool,
    #[sqlx(default)]
    self_muted: bool,
    #[sqlx(default)]
    deafened: bool,
    #[sqlx(default)]
    speaking: bool,
    #[sqlx(default)]
    reconnecting: bool,
}

async fn voice_members(state: &AppState, id: i64) -> Result<Vec<VoiceMember>, (StatusCode, String)> {
    let seats = state.voice_users.lock().await.get(&id).cloned().unwrap_or_default();
    if seats.is_empty() { return Ok(Vec::new()); }
    let ids = serde_json::json!(seats.keys().copied().collect::<Vec<_>>()).to_string();
    let mut members = sqlx::query_as::<_, VoiceMember>(
        "SELECT id AS user_id, username,
                COALESCE(NULLIF(display_name, ''), username) AS display_name, avatar_emoji, badge,
                EXISTS(SELECT 1 FROM voice_mutes WHERE conversation_id = ? AND user_id = users.id) AS admin_muted
         FROM users WHERE id IN (SELECT value FROM json_each(?)) ORDER BY id",
    ).bind(id).bind(ids).fetch_all(&state.pool).await.map_err(db_err)?;
    for member in &mut members {
        if let Some(seat) = seats.get(&member.user_id) {
            member.reconnecting = seat.reconnecting;
            member.self_muted = seat.self_muted;
            member.deafened = seat.deafened;
            member.speaking = !member.admin_muted && !seat.self_muted && !seat.deafened
                && !seat.reconnecting && seat.speaking;
        }
    }
    Ok(members)
}

async fn voice_audience(state: &AppState, id: i64) -> Vec<i64> {
    match sqlx::query_scalar::<_, Option<i64>>("SELECT server_id FROM conversations WHERE id = ?")
        .bind(id).fetch_optional(&state.pool).await.ok().flatten().flatten() {
        Some(server) => conversation_members_of_server(&state.pool, server).await,
        None => conversation_members(&state.pool, id).await,
    }
}

async fn publish_voice(state: &AppState, id: i64) {
    if let Ok(members) = voice_members(state, id).await {
        broadcast(&state.tx, voice_audience(state, id).await, serde_json::json!({
            "type": "voice_presence", "data": { "conversation_id": id, "members": members }
        }));
    }
}

#[derive(Deserialize)]
struct VoiceMute { muted: bool }

async fn admin_voice_mute(
    State(state): State<AppState>, headers: HeaderMap,
    Path((conversation, target)): Path<(i64, i64)>, Json(req): Json<VoiceMute>,
) -> Result<StatusCode, (StatusCode, String)> {
    let (actor, _) = current_user(&headers, &state.pool).await?;
    let server = sqlx::query_scalar::<_, Option<i64>>(
        "SELECT server_id FROM conversations WHERE id = ? AND channel_type = 'voice'",
    ).bind(conversation).fetch_optional(&state.pool).await.map_err(db_err)?.flatten()
        .ok_or_else(|| forbidden("Такого голосового канала нет"))?;
    let moderator = server_perms(&state.pool, server, actor).await?.is_some_and(|p| p.kick);
    if actor == target || !moderator || server_perms(&state.pool, server, target).await?.is_none()
        || member_level(&state.pool, server, target).await >= member_level(&state.pool, server, actor).await {
        return Err(forbidden("Нет права выключать микрофон этого участника"));
    }
    let query = if req.muted {
        "INSERT OR IGNORE INTO voice_mutes (conversation_id, user_id) VALUES (?, ?)"
    } else {
        "DELETE FROM voice_mutes WHERE conversation_id = ? AND user_id = ?"
    };
    sqlx::query(query).bind(conversation).bind(target).execute(&state.pool).await.map_err(db_err)?;
    if let Some(seat) = state.voice_users.lock().await.get_mut(&conversation).and_then(|room| room.get_mut(&target)) {
        seat.admin_muted = req.muted;
    }
    publish_voice(&state, conversation).await;
    Ok(StatusCode::NO_CONTENT)
}

async fn list_channels(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(server_id): Path<i64>,
) -> Result<Json<Vec<ChannelSummary>>, (StatusCode, String)> {
    let (user_id, _) = current_user(&headers, &state.pool).await?;
    if server_perms(&state.pool, server_id, user_id).await?.is_none() {
        return Err(forbidden("Нет доступа к серверу"));
    }
    let rows: Vec<(i64, Option<String>, String)> = sqlx::query_as(
        "SELECT id, name, channel_type FROM conversations
         WHERE server_id = ? ORDER BY channel_type, id",
    )
    .bind(server_id)
    .fetch_all(&state.pool)
    .await
    .map_err(db_err)?;

    let mut channels = Vec::with_capacity(rows.len());
    for (id, name, kind) in rows {
        let members = if kind == "voice" { voice_members(&state, id).await? } else { Vec::new() };
        channels.push(ChannelSummary { id, name: name.unwrap_or_default(), kind, voice_members: members });
    }
    Ok(Json(channels))
}

#[derive(Deserialize)]
struct CreateChannelRequest {
    name: String,
    #[serde(default = "text_channel")]
    kind: String,
}

fn text_channel() -> String {
    "text".to_owned()
}

async fn create_channel(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(server_id): Path<i64>,
    Json(req): Json<CreateChannelRequest>,
) -> Result<(StatusCode, Json<ChannelSummary>), (StatusCode, String)> {
    let (user_id, _) = current_user(&headers, &state.pool).await?;
    let perms = server_perms(&state.pool, server_id, user_id)
        .await?
        .ok_or_else(|| forbidden("Нет доступа к серверу"))?;
    if !perms.manage_channels {
        return Err(forbidden("Нет права управлять каналами"));
    }

    let name = req.name.trim();
    if !(1..=32).contains(&name.chars().count()) || name.chars().any(char::is_control) {
        return Err(bad_request("Название канала: 1–32 символа"));
    }
    let kind = req.kind.as_str();
    if !matches!(kind, "text" | "voice") {
        return Err(bad_request("Тип канала: text или voice"));
    }

    let mut tx = state.pool.begin().await.map_err(db_err)?;
    // Считаем внутри транзакции: иначе два одновременных запроса оба увидят
    // «3 из 4» и создадут пятый канал.
    let existing: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM conversations WHERE server_id = ? AND channel_type = ?",
    )
    .bind(server_id)
    .bind(kind)
    .fetch_one(&mut *tx)
    .await
    .map_err(db_err)?;

    let limits_now = state.limits.read().await.clone();
    let limit = if kind == "voice" {
        limits_now.voice_channels_limit
    } else {
        limits_now.text_channels_limit
    };
    if existing >= limit {
        return Err((
            StatusCode::CONFLICT,
            match kind {
                "voice" => format!("На сервере уже {limit} голосовых канала"),
                _ => format!("На сервере уже {limit} текстовых канала"),
            },
        ));
    }

    let channel_id = sqlx::query(
        "INSERT INTO conversations (name, kind, server_id, channel_type, created_at)
         VALUES (?, 'group', ?, ?, ?)",
    )
    .bind(name)
    .bind(server_id)
    .bind(kind)
    .bind(now_ts())
    .execute(&mut *tx)
    .await
    .map_err(db_err)?
    .last_insert_rowid();

    // Доступ к новому каналу сразу у всех участников сервера: иначе о нём
    // знал бы только создатель, а voice_join отказывал бы остальным.
    sqlx::query(
        "INSERT OR IGNORE INTO conversation_members (conversation_id, user_id)
         SELECT ?1, user_id FROM server_members WHERE server_id = ?2",
    )
    .bind(channel_id)
    .bind(server_id)
    .execute(&mut *tx)
    .await
    .map_err(db_err)?;
    tx.commit().await.map_err(db_err)?;

    let recipients = conversation_members_of_server(&state.pool, server_id).await;
    broadcast(
        &state.tx,
        recipients,
        serde_json::json!({
            "type": "channel_created",
            "data": { "server_id": server_id, "id": channel_id, "name": name, "kind": kind }
        }),
    );

    Ok((
        StatusCode::CREATED,
        Json(ChannelSummary {
            id: channel_id,
            name: name.to_owned(),
            kind: kind.to_owned(),
            voice_members: Vec::new(),
        }),
    ))
}

async fn delete_channel(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((server_id, channel_id)): Path<(i64, i64)>,
) -> Result<StatusCode, (StatusCode, String)> {
    let (user_id, _) = current_user(&headers, &state.pool).await?;
    let perms = server_perms(&state.pool, server_id, user_id)
        .await?
        .ok_or_else(|| forbidden("Нет доступа к серверу"))?;
    if !perms.manage_channels {
        return Err(forbidden("Нет права управлять каналами"));
    }

    let channel: Option<(String,)> = sqlx::query_as(
        "SELECT channel_type FROM conversations WHERE id = ? AND server_id = ?",
    )
    .bind(channel_id)
    .bind(server_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(db_err)?;
    let Some((kind,)) = channel else {
        return Err((StatusCode::NOT_FOUND, "Канал не найден".into()));
    };

    if kind == "text" {
        let text_left: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM conversations WHERE server_id = ? AND channel_type = 'text'",
        )
        .bind(server_id)
        .fetch_one(&state.pool)
        .await
        .map_err(db_err)?;
        // Сервер без единого текстового канала — это сервер, где негде писать.
        if text_left <= 1 {
            return Err((
                StatusCode::CONFLICT,
                "Последний текстовый канал удалить нельзя".into(),
            ));
        }
    }

    purge_voice_for_conversations(&state, &[channel_id]).await;
    let mut tx = state.pool.begin().await.map_err(db_err)?;
    sqlx::query("DELETE FROM conversation_members WHERE conversation_id = ?")
        .bind(channel_id)
        .execute(&mut *tx)
        .await
        .map_err(db_err)?;
    sqlx::query("DELETE FROM messages WHERE conversation_id = ?")
        .bind(channel_id)
        .execute(&mut *tx)
        .await
        .map_err(db_err)?;
    sqlx::query("DELETE FROM voice_mutes WHERE conversation_id = ?")
        .bind(channel_id)
        .execute(&mut *tx)
        .await
        .map_err(db_err)?;
    sqlx::query("DELETE FROM conversations WHERE id = ?")
        .bind(channel_id)
        .execute(&mut *tx)
        .await
        .map_err(db_err)?;
    tx.commit().await.map_err(db_err)?;

    // Голосовую комнату закрываем вместе с каналом: иначе участники остались
    // бы в комнате, которой больше нет, и не смогли бы выйти через интерфейс.
    let participants: Vec<i64> = {
        let mut rooms = state.voice_users.lock().await;
        rooms
            .remove(&channel_id)
            .map(|users| users.into_keys().collect())
            .unwrap_or_default()
    };
    for participant in participants {
        broadcast(
            &state.tx,
            vec![participant],
            serde_json::json!({
                "type": "voice_error",
                "data": { "conversation_id": channel_id, "message": "Канал удалён" }
            }),
        );
    }

    let recipients = conversation_members_of_server(&state.pool, server_id).await;
    broadcast(
        &state.tx,
        recipients,
        serde_json::json!({
            "type": "channel_deleted",
            "data": { "server_id": server_id, "id": channel_id }
        }),
    );

    Ok(StatusCode::NO_CONTENT)
}

/// Удаление диалога целиком (личка/группа) или канала сервера — со всеми
/// сообщениями на сервере. Каналы может удалять владелец сервера, владелец
/// с manage_server/manage_channels; диалоги без сервера — любой участник.
async fn delete_conversation(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(conversation_id): Path<i64>,
) -> Result<StatusCode, (StatusCode, String)> {
    let (user_id, _) = current_user(&headers, &state.pool).await?;
    let conversation: Option<(Option<i64>, String, String)> = sqlx::query_as(
        "SELECT server_id, kind, channel_type FROM conversations WHERE id = ?",
    )
    .bind(conversation_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(db_err)?;
    let Some((server_id, _kind, channel_type)) = conversation else {
        return Err((StatusCode::NOT_FOUND, "Диалог не найден".into()));
    };

    if let Some(server_id) = server_id {
        let perms = server_perms(&state.pool, server_id, user_id)
            .await?
            .ok_or_else(|| forbidden("Нет доступа к серверу"))?;
        let owner: Option<(i64,)> = sqlx::query_as("SELECT owner_id FROM servers WHERE id = ?")
            .bind(server_id)
            .fetch_optional(&state.pool)
            .await
            .map_err(db_err)?;
        let is_owner = owner.is_some_and(|(owner_id,)| owner_id == user_id);
        if !is_owner && !perms.manage_server && !perms.manage_channels {
            return Err(forbidden("Каналы может удалять владелец сервера или администратор"));
        }
        if channel_type == "text" {
            let text_left: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM conversations WHERE server_id = ? AND channel_type = 'text'",
            )
            .bind(server_id)
            .fetch_one(&state.pool)
            .await
            .map_err(db_err)?;
            if text_left <= 1 {
                return Err((StatusCode::CONFLICT, "Последний текстовый канал удалить нельзя".into()));
            }
        }
    } else {
        let member: Option<(i64,)> = sqlx::query_as(
            "SELECT user_id FROM conversation_members WHERE conversation_id = ? AND user_id = ?",
        )
        .bind(conversation_id)
        .bind(user_id)
        .fetch_optional(&state.pool)
        .await
        .map_err(db_err)?;
        if member.is_none() {
            return Err(forbidden("Нет доступа к диалогу"));
        }
    }

    let recipients: Vec<i64> = sqlx::query_scalar(
        "SELECT user_id FROM conversation_members WHERE conversation_id = ?",
    )
    .bind(conversation_id)
    .fetch_all(&state.pool)
    .await
    .map_err(db_err)?;

    purge_voice_for_conversations(&state, &[conversation_id]).await;
    let mut tx = state.pool.begin_with("BEGIN IMMEDIATE").await.map_err(db_err)?;
    for query in [
        "DELETE FROM message_reactions WHERE message_id IN (SELECT id FROM messages WHERE conversation_id = ?)",
        "DELETE FROM conversation_invites WHERE conversation_id = ?",
        "DELETE FROM messages WHERE conversation_id = ?",
        "DELETE FROM voice_mutes WHERE conversation_id = ?",
        "DELETE FROM conversation_members WHERE conversation_id = ?",
        "DELETE FROM conversations WHERE id = ?",
    ] {
        sqlx::query(query).bind(conversation_id).execute(&mut *tx).await.map_err(db_err)?;
    }
    tx.commit().await.map_err(db_err)?;

    // Живые звонки и голосовую комнату этого диалога закрываем штатно.
    for member in &recipients {
        calls::leave(&state, conversation_id, *member, None).await;
    }
    let voice_members: Vec<i64> = {
        let rooms = state.voice_users.lock().await;
        rooms.get(&conversation_id)
            .map(|users| users.keys().copied().collect())
            .unwrap_or_default()
    };
    for member in voice_members {
        leave_voice_room(&state, member, conversation_id).await;
        broadcast(
            &state.tx,
            vec![member],
            serde_json::json!({
                "type": "voice_error",
                "data": { "conversation_id": conversation_id, "message": "Диалог удалён" }
            }),
        );
    }

    broadcast(
        &state.tx,
        recipients.clone(),
        serde_json::json!({
            "type": "conversation_deleted",
            "data": { "conversation_id": conversation_id, "server_id": server_id }
        }),
    );
    if let Some(server_id) = server_id {
        broadcast(
            &state.tx,
            recipients,
            serde_json::json!({
                "type": "channel_deleted",
                "data": { "server_id": server_id, "id": conversation_id }
            }),
        );
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct GrantAdminRequest {
    #[serde(default)]
    confirm: String,
}

/// Выдача платформенной админки: только существующий администратор, только
/// с точным текстом подтверждения от клиента.
async fn grant_admin(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(target): Path<i64>,
    Json(req): Json<GrantAdminRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let (actor, _) = current_user(&headers, &state.pool).await?;
    if !is_admin(&state.pool, actor).await? {
        return Err(forbidden("Только администратор Belka"));
    }
    const CONFIRMATIONS: &[&str] = &[
        "ДА_СДЕЛАТЬ_АДМИНИСТРАТОРОМ", "YES_MAKE_ADMINISTRATOR",
        "是的_设为管理员", "हाँ_प्रशासक_बनाएँ",
    ];
    if !CONFIRMATIONS.contains(&req.confirm.trim()) {
        return Err(bad_request("Неверный текст подтверждения"));
    }
    let row: Option<(String, i64)> = sqlx::query_as("SELECT username, is_admin FROM users WHERE id = ?")
        .bind(target)
        .fetch_optional(&state.pool)
        .await
        .map_err(db_err)?;
    let Some((username, already)) = row else {
        return Err((StatusCode::NOT_FOUND, "Пользователь не найден".into()));
    };
    if already != 0 {
        return Ok(Json(serde_json::json!({ "username": username, "is_admin": true, "already": true })));
    }
    sqlx::query("UPDATE users SET is_admin = 1 WHERE id = ?")
    .bind(target)
    .execute(&state.pool)
    .await
    .map_err(db_err)?;
    broadcast(
        &state.tx,
        vec![target],
        serde_json::json!({
            "type": "admin_granted",
            "data": { "user_id": target, "username": username }
        }),
    );
    Ok(Json(serde_json::json!({ "username": username, "is_admin": true })))
}

// ============================================================
// Пользователи
// ============================================================

#[derive(Serialize)]
struct UserSummary {
    id: i64,
    account_no: i64,
    username: String,
    display_name: String,
    avatar_emoji: String,
    badge: Option<String>,
}

#[derive(Deserialize)]
struct ProfileContext { server: Option<i64> }

#[derive(Serialize, sqlx::FromRow)]
struct SharedServer { id: i64, name: String }

#[derive(Serialize, sqlx::FromRow)]
struct ProfileRole { name: String, color: Option<String> }

async fn user_profile(
    State(state): State<AppState>, headers: HeaderMap, Path(target): Path<i64>,
    Query(context): Query<ProfileContext>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let (viewer, _) = current_user(&headers, &state.pool).await?;
    let viewer_is_admin = is_admin(&state.pool, viewer).await?;
    let (username, display_name, avatar, bio, badge, badge_url, created_at, target_is_admin): (String, String, String, String, Option<String>, String, i64, i64) =
        sqlx::query_as("SELECT username, COALESCE(NULLIF(display_name, ''), username), avatar_emoji, bio, badge, badge_url, created_at, is_admin FROM users WHERE id = ?")
            .bind(target).fetch_optional(&state.pool).await.map_err(db_err)?
            .ok_or((StatusCode::NOT_FOUND, "Пользователь не найден".into()))?;
    let shared = sqlx::query_as::<_, SharedServer>(
        "SELECT s.id, s.name FROM server_members mine JOIN servers s ON s.id = mine.server_id
         JOIN server_members theirs ON theirs.server_id = s.id
         WHERE mine.user_id = ? AND theirs.user_id = ? ORDER BY s.name, s.id",
    ).bind(viewer).bind(target).fetch_all(&state.pool).await.map_err(db_err)?;
    let blocked_by_me: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM user_blocks WHERE blocker_id = ? AND blocked_id = ?)",
    ).bind(viewer).bind(target).fetch_one(&state.pool).await.map_err(db_err)?;
    let role = if let Some(server) = context.server.filter(|id| shared.iter().any(|entry| entry.id == *id)) {
        sqlx::query_as::<_, ProfileRole>(
            "SELECT COALESCE(r.name, CASE m.role WHEN 'owner' THEN 'Владелец'
             WHEN 'admin' THEN 'Администратор' ELSE 'Участник' END) AS name,
             NULLIF(r.color, '') AS color FROM server_members m
             LEFT JOIN server_roles r ON r.id=m.role_id AND r.server_id=m.server_id
             WHERE m.server_id=? AND m.user_id=?",
        ).bind(server).bind(target).fetch_optional(&state.pool).await.map_err(db_err)?
    } else { None };
    let account_no = account_number(&state.pool, target).await.map_err(db_err)?;
    Ok(Json(serde_json::json!({
        "id": target, "account_no": account_no,
        "username": username, "display_name": display_name, "avatar_emoji": avatar, "bio": bio,
        "badge": badge, "badge_url": badge_url, "created_at": created_at,
        "is_admin": target_is_admin != 0,
        "viewer_is_admin": viewer_is_admin,
        "blocked_by_me": blocked_by_me,
        "role": role, "shared_servers": shared,
    })))
}

#[derive(Serialize)]
struct ServerSummary {
    id: i64,
    name: String,
    owner_id: i64,
    role: String,
    channel_id: i64,
    member_count: i64,
    // Права текущего человека на этом сервере. Интерфейс рисует по ним
    // кнопки, а не угадывает по текстовой роли: роль «Администратор» может
    // быть отредактирована владельцем, и тогда manage_roles у неё не будет.
    permissions: Perms,
}

#[derive(Deserialize)]
struct CreateServerRequest {
    name: String,
}

fn server_name(name: &str) -> Result<&str, (StatusCode, String)> {
    let name = name.trim();
    if !(2..=48).contains(&name.chars().count()) || name.chars().any(char::is_control) {
        return Err(bad_request("Название сервера: 2–48 символов"));
    }
    Ok(name)
}

async fn update_server(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(server_id): Path<i64>,
    Json(req): Json<CreateServerRequest>,
) -> Result<StatusCode, (StatusCode, String)> {
    let (user_id, _) = current_user(&headers, &state.pool).await?;
    if !server_perms(&state.pool, server_id, user_id).await?.is_some_and(|perms| perms.manage_server) {
        return Err(forbidden("Нет права управлять сервером"));
    }
    sqlx::query("UPDATE servers SET name = ? WHERE id = ?")
        .bind(server_name(&req.name)?)
        .bind(server_id)
        .execute(&state.pool)
        .await
        .map_err(db_err)?;
    broadcast(
        &state.tx,
        conversation_members_of_server(&state.pool, server_id).await,
        serde_json::json!({ "type": "server_roster_changed", "data": { "server_id": server_id } }),
    );
    Ok(StatusCode::NO_CONTENT)
}

async fn leave_server(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(server_id): Path<i64>,
) -> Result<StatusCode, (StatusCode, String)> {
    let (user_id, _) = current_user(&headers, &state.pool).await?;
    let mut tx = state
        .pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(db_err)?;
    let owner: Option<i64> = sqlx::query_scalar("SELECT owner_id FROM servers WHERE id = ?")
        .bind(server_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db_err)?;
    let Some(owner_id) = owner else {
        return Err((StatusCode::NOT_FOUND, "Сервер не найден".into()));
    };
    if owner_id == user_id {
        return Err(forbidden(
            "Владелец не может покинуть сервер. Удалите сервер, если он больше не нужен",
        ));
    }
    let member: Option<i64> = sqlx::query_scalar(
        "SELECT user_id FROM server_members WHERE server_id = ? AND user_id = ?",
    )
    .bind(server_id)
    .bind(user_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(db_err)?;
    if member.is_none() {
        return Err(forbidden("Вы не состоите на этом сервере"));
    }
    let removed_channels: Vec<i64> = sqlx::query_scalar(
        "DELETE FROM conversation_members WHERE user_id = ?
         AND conversation_id IN (SELECT id FROM conversations WHERE server_id = ?)
         RETURNING conversation_id",
    )
    .bind(user_id)
    .bind(server_id)
    .fetch_all(&mut *tx)
    .await
    .map_err(db_err)?;
    sqlx::query("DELETE FROM server_members WHERE server_id = ? AND user_id = ?")
        .bind(server_id)
        .bind(user_id)
        .execute(&mut *tx)
        .await
        .map_err(db_err)?;
    tx.commit().await.map_err(db_err)?;
    for channel in &removed_channels {
        leave_voice_room(&state, user_id, *channel).await;
    }
    broadcast(
        &state.tx,
        vec![user_id],
        serde_json::json!({
            "type": "server_membership_changed",
            "data": { "server_id": server_id, "removed_channels": removed_channels }
        }),
    );
    let remaining = conversation_members_of_server(&state.pool, server_id).await;
    broadcast(
        &state.tx,
        remaining,
        serde_json::json!({
            "type": "server_roster_changed",
            "data": { "server_id": server_id }
        }),
    );
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_server(
    State(state): State<AppState>, headers: HeaderMap, Path(server_id): Path<i64>,
) -> Result<StatusCode, (StatusCode, String)> {
    let (user, _) = current_user(&headers, &state.pool).await?;
    let mut tx = state.pool.begin_with("BEGIN IMMEDIATE").await.map_err(db_err)?;
    let owner: Option<i64> = sqlx::query_scalar("SELECT owner_id FROM servers WHERE id = ?")
        .bind(server_id).fetch_optional(&mut *tx).await.map_err(db_err)?;
    if owner != Some(user) && !is_admin(&state.pool, user).await? {
        return Err(forbidden("Удалить сервер может только его владелец или администратор Belka"));
    }
    let recipients = sqlx::query_scalar("SELECT user_id FROM server_members WHERE server_id = ?")
        .bind(server_id).fetch_all(&mut *tx).await.map_err(db_err)?;
    let channels: Vec<i64> = sqlx::query_scalar("SELECT id FROM conversations WHERE server_id = ?")
        .bind(server_id).fetch_all(&mut *tx).await.map_err(db_err)?;
    drop(tx);
    purge_voice_for_conversations(&state, &channels).await;
    let mut tx = state.pool.begin_with("BEGIN IMMEDIATE").await.map_err(db_err)?;
    for query in [
        "DELETE FROM message_reactions WHERE message_id IN (SELECT id FROM messages WHERE conversation_id IN (SELECT id FROM conversations WHERE server_id = ?))",
        "DELETE FROM conversation_invites WHERE conversation_id IN (SELECT id FROM conversations WHERE server_id = ?)",
        "DELETE FROM messages WHERE conversation_id IN (SELECT id FROM conversations WHERE server_id = ?)",
        "DELETE FROM voice_mutes WHERE conversation_id IN (SELECT id FROM conversations WHERE server_id = ?)",
        "DELETE FROM conversation_members WHERE conversation_id IN (SELECT id FROM conversations WHERE server_id = ?)",
        "DELETE FROM conversations WHERE server_id = ?",
        "DELETE FROM server_invites WHERE server_id = ?",
        "DELETE FROM server_roles WHERE server_id = ?",
        "DELETE FROM server_bans WHERE server_id = ?",
        "DELETE FROM server_members WHERE server_id = ?",
        "DELETE FROM servers WHERE id = ?",
    ] {
        sqlx::query(query).bind(server_id).execute(&mut *tx).await.map_err(db_err)?;
    }
    tx.commit().await.map_err(db_err)?;
    {
        let mut rooms = state.voice_users.lock().await;
        for id in &channels { rooms.remove(id); }
    }
    broadcast(&state.tx, recipients, serde_json::json!({
        "type": "server_membership_changed", "data": { "server_id": server_id, "removed_channels": channels }
    }));
    Ok(StatusCode::NO_CONTENT)
}

async fn create_server(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<CreateServerRequest>,
) -> Result<(StatusCode, Json<ServerSummary>), (StatusCode, String)> {
    let (owner_id, _) = current_user(&headers, &state.pool).await?;
    let name = server_name(&req.name)?;

    let mut tx = state.pool.begin_with("BEGIN IMMEDIATE").await.map_err(db_err)?;
    let limited: bool = sqlx::query_scalar(
        "SELECT NOT is_admin AND (SELECT COUNT(*) FROM servers WHERE owner_id = users.id) >= 2
         FROM users WHERE id = ?",
    ).bind(owner_id).fetch_one(&mut *tx).await.map_err(db_err)?;
    if limited {
        return Err((StatusCode::CONFLICT, "Лимит — два сервера. Удалите один из своих серверов или пользуйтесь существующими.".into()));
    }
    let server_id =
        sqlx::query("INSERT INTO servers (name, owner_id, created_at) VALUES (?, ?, ?)")
            .bind(name)
            .bind(owner_id)
            .bind(now_ts())
            .execute(&mut *tx)
            .await
            .map_err(db_err)?
            .last_insert_rowid();
    let owner_role = sqlx::query(
        "INSERT INTO server_roles (server_id, name, permissions, rank, color)
         VALUES (?, 'Владелец', ?, 100, '#f0b232')",
    )
    .bind(server_id)
    .bind(ELEVATED_DEFAULT)
    .execute(&mut *tx)
    .await
    .map_err(db_err)?
    .last_insert_rowid();
    sqlx::query(
        "INSERT INTO server_roles (server_id, name, permissions, rank, color)
         VALUES (?, 'Участник', ?, 0, '#99aab5')",
    )
    .bind(server_id)
    .bind(MEMBER_DEFAULT)
    .execute(&mut *tx)
    .await
    .map_err(db_err)?;
    sqlx::query(
        "INSERT INTO server_members (server_id, user_id, role, role_id, joined_at)
         VALUES (?, ?, 'owner', ?, ?)",
    )
    .bind(server_id)
    .bind(owner_id)
    .bind(owner_role)
    .bind(now_ts())
    .execute(&mut *tx)
    .await
    .map_err(db_err)?;
    let channel_id = sqlx::query(
        "INSERT INTO conversations (name, kind, server_id, created_at)
         VALUES ('general', 'group', ?, ?)",
    )
    .bind(server_id)
    .bind(now_ts())
    .execute(&mut *tx)
    .await
    .map_err(db_err)?
    .last_insert_rowid();
    sqlx::query("INSERT INTO conversation_members (conversation_id, user_id) VALUES (?, ?)")
        .bind(channel_id)
        .bind(owner_id)
        .execute(&mut *tx)
        .await
        .map_err(db_err)?;
    tx.commit().await.map_err(db_err)?;

    Ok((
        StatusCode::CREATED,
        Json(ServerSummary {
            id: server_id,
            name: name.to_owned(),
            owner_id,
            role: "owner".into(),
            channel_id,
            member_count: 1,
            permissions: Perms::all(),
        }),
    ))
}

async fn list_servers(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<ServerSummary>>, (StatusCode, String)> {
    let (user_id, _) = current_user(&headers, &state.pool).await?;
    let rows: Vec<(i64, String, i64, String, i64, i64)> = sqlx::query_as(
        "SELECT s.id, s.name, s.owner_id, m.role, COALESCE(c.id, 0),
                (SELECT COUNT(*) FROM server_members sm2 WHERE sm2.server_id = s.id)
         FROM servers s
         JOIN server_members m ON m.server_id = s.id AND m.user_id = ?
         LEFT JOIN conversations c ON c.id = (
             SELECT id FROM conversations WHERE server_id = s.id AND channel_type = 'text'
             ORDER BY id LIMIT 1
         )
         ORDER BY s.id DESC",
    )
    .bind(user_id)
    .fetch_all(&state.pool)
    .await
    .map_err(db_err)?;
    // Права считаем по каждому серверу отдельно: они лежат в роли, а роль
    // у человека на каждом сервере своя. Серверов у одного человека единицы,
    // поэтому N небольших запросов дешевле, чем одна хитрая JOIN-конструкция,
    // которую потом никто не прочитает.
    let mut list = Vec::with_capacity(rows.len());
    for (id, name, owner_id, role, channel_id, member_count) in rows {
        let permissions = server_perms(&state.pool, id, user_id)
            .await?
            .unwrap_or_default();
        list.push(ServerSummary {
            id,
            name,
            owner_id,
            role,
            channel_id,
            member_count,
            permissions,
        });
    }
    Ok(Json(list))
}

#[derive(Serialize, sqlx::FromRow)]
struct ServerMember {
    user_id: i64,
    username: String,
    display_name: String,
    avatar_emoji: String,
    role: String,
    // Роль как запись, а не как текстовый ярлык. Интерфейсу нужно ровно это:
    // какой пункт подсветить в списке ролей, каким цветом писать ник и можно
    // ли вообще поднять/опустить человека (это решает `rank`, а не текст).
    // У забаненных роли нет — там всё `None`.
    role_id: Option<i64>,
    role_name: Option<String>,
    role_color: Option<String>,
    rank: i64,
    badge: Option<String>,
    #[sqlx(default)]
    online: bool,
    #[sqlx(default)]
    presence_status: String,
}

async fn list_server_members(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(server_id): Path<i64>,
) -> Result<Json<Vec<ServerMember>>, (StatusCode, String)> {
    let (user_id, _) = current_user(&headers, &state.pool).await?;
    let perms = server_perms(&state.pool, server_id, user_id)
        .await?
        .ok_or_else(|| forbidden("Нет доступа к серверу"))?;
    let mut members = sqlx::query_as::<_, ServerMember>(
        "SELECT u.id AS user_id, u.username,
                COALESCE(NULLIF(u.display_name, ''), u.username) AS display_name, u.avatar_emoji, m.role,
                m.role_id, r.name AS role_name, NULLIF(r.color, '') AS role_color,
                CASE WHEN u.id = s.owner_id THEN 1000 ELSE COALESCE(r.rank, 0) END AS rank, u.badge,
                CASE WHEN u.presence_status = 'invisible' THEN 'offline'
                     ELSE u.presence_status END AS presence_status
         FROM server_members m
         JOIN users u ON u.id = m.user_id
         JOIN servers s ON s.id = m.server_id
         LEFT JOIN server_roles r ON r.id = m.role_id AND r.server_id = m.server_id
         WHERE m.server_id = ?1
         UNION ALL
          SELECT u.id, u.username,
                 COALESCE(NULLIF(u.display_name, ''), u.username) AS display_name, u.avatar_emoji, 'banned', NULL, NULL, NULL, 0, u.badge,
                 CASE WHEN u.presence_status = 'invisible' THEN 'offline'
                      ELSE u.presence_status END
         FROM server_bans b JOIN users u ON u.id = b.user_id
         WHERE b.server_id = ?1 AND ?2
         ORDER BY username",
    )
    .bind(server_id)
    .bind(perms.ban)
    .fetch_all(&state.pool)
    .await
    .map_err(db_err)?;
    if members.is_empty() {
        return Err((StatusCode::FORBIDDEN, "Нет доступа к серверу".into()));
    }
    let online = state.online.lock().await;
    for member in &mut members {
        member.online = member.role != "banned"
            && member.presence_status != "offline"
            && online.contains_key(&member.user_id);
    }
    Ok(Json(members))
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum ModerationAction {
    Promote,
    Demote,
    Kick,
    Ban,
    Unban,
}

#[derive(Deserialize)]
struct ModerationRequest {
    action: ModerationAction,
}

async fn moderate_server_member(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((server_id, target_id)): Path<(i64, i64)>,
    Json(req): Json<ModerationRequest>,
) -> Result<StatusCode, (StatusCode, String)> {
    use ModerationAction::*;
    let (user_id, _) = current_user(&headers, &state.pool).await?;
    let perms = server_perms(&state.pool, server_id, user_id)
        .await?
        .ok_or_else(|| forbidden("Нет доступа к серверу"))?;
    let allowed = match req.action {
        Promote | Demote => perms.manage_roles,
        Kick => perms.kick,
        Ban | Unban => perms.ban,
    };
    if !allowed {
        return Err(forbidden("Действие недоступно для вашей роли"));
    }
    if user_id == target_id {
        return Err(forbidden("Нельзя применить действие к себе"));
    }
    // Иерархия по рангу, а не по текстовому полю роли: владелец (уровень
    // 1000) правит всеми, остальные — только теми, кто ниже по рангу.
    let my_level = member_level(&state.pool, server_id, user_id).await;
    let target_level = member_level(&state.pool, server_id, target_id).await;
    if target_level >= my_level && my_level != 1000 {
        return Err(forbidden("Этот участник не ниже вас по роли"));
    }

    // Проверки — до BEGIN IMMEDIATE: в режиме rollback-journal открытая
    // пишущая транзакция заблокировала бы чтение прав через другой коннект.
    let mut tx = state
        .pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(db_err)?;
    let mut removed_channels: Vec<i64> = Vec::new();
    match req.action {
        Promote | Demote => {
            let (role, name) = if matches!(req.action, Promote) {
                sqlx::query(
                    "INSERT OR IGNORE INTO server_roles (server_id, name, permissions, rank, color)
                     VALUES (?, 'Администратор', ?, 50, '#e67e22')",
                )
                .bind(server_id)
                .bind(ELEVATED_DEFAULT)
                .execute(&mut *tx)
                .await
                .map_err(db_err)?;
                ("admin", "Администратор")
            } else {
                ("member", "Участник")
            };
            sqlx::query(
                "UPDATE server_members
                 SET role = ?1, role_id = (SELECT id FROM server_roles WHERE server_id = ?2 AND name = ?3)
                 WHERE server_id = ?2 AND user_id = ?4",
            )
            .bind(role)
            .bind(server_id)
            .bind(name)
            .bind(target_id)
            .execute(&mut *tx)
            .await
            .map_err(db_err)?;
        }
        Unban => {
            sqlx::query("DELETE FROM server_bans WHERE server_id = ? AND user_id = ?")
                .bind(server_id)
                .bind(target_id)
                .execute(&mut *tx)
                .await
                .map_err(db_err)?;
        }
        Kick | Ban => {
            if matches!(req.action, Ban) {
                sqlx::query(
                    "INSERT INTO server_bans (server_id, user_id, banned_by, created_at) VALUES (?, ?, ?, ?)",
                )
                .bind(server_id)
                .bind(target_id)
                .bind(user_id)
                .bind(now_ts())
                .execute(&mut *tx)
                .await
                .map_err(db_err)?;
            }
            sqlx::query("DELETE FROM server_members WHERE server_id = ? AND user_id = ?")
                .bind(server_id)
                .bind(target_id)
                .execute(&mut *tx)
                .await
                .map_err(db_err)?;
            removed_channels = sqlx::query_scalar(
                "DELETE FROM conversation_members WHERE user_id = ?
                 AND conversation_id IN (SELECT id FROM conversations WHERE server_id = ?)
                 RETURNING conversation_id",
            )
            .bind(target_id)
            .bind(server_id)
            .fetch_all(&mut *tx)
            .await
            .map_err(db_err)?;
        }
    }
    tx.commit().await.map_err(db_err)?;
    for channel in &removed_channels {
        leave_voice_room(&state, target_id, *channel).await;
    }
    broadcast(
        &state.tx,
        vec![target_id],
        serde_json::json!({
            "type": "server_membership_changed",
            "data": {"server_id": server_id, "removed_channels": removed_channels}
        }),
    );
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct CreateInviteRequest {
    expires_hours: Option<i64>,
    max_uses: Option<i64>,
}

#[derive(Serialize)]
struct InvitePreview {
    code: String,
    server_id: i64,
    server_name: String,
    member_count: i64,
    expires_at: Option<i64>,
    uses_left: Option<i64>,
}

async fn create_server_invite(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(server_id): Path<i64>,
    Json(req): Json<CreateInviteRequest>,
) -> Result<(StatusCode, Json<InvitePreview>), (StatusCode, String)> {
    let (user_id, _) = current_user(&headers, &state.pool).await?;
    // Право invite, а не текстовое поле роли: роль может называться как угодно,
    // а приглашать должен тот, кому это разрешено. Проверка до транзакции.
    let perms = server_perms(&state.pool, server_id, user_id)
        .await?
        .ok_or_else(|| forbidden("Нет доступа к серверу"))?;
    if !perms.invite {
        return Err(forbidden("Нет права приглашать"));
    }
    let mut tx = state
        .pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(db_err)?;
    let server: Option<(String, i64)> = sqlx::query_as(
        "SELECT s.name, (SELECT COUNT(*) FROM server_members WHERE server_id = s.id)
         FROM servers s
         JOIN server_members m ON m.server_id = s.id AND m.user_id = ?
         WHERE s.id = ?",
    )
    .bind(user_id)
    .bind(server_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(db_err)?;
    let Some((server_name, member_count)) = server else {
        return Err((StatusCode::FORBIDDEN, "Нет доступа к серверу".into()));
    };
    let code = random_invite_code();
    let expires_at = req
        .expires_hours
        .filter(|hours| *hours > 0)
        .map(|hours| now_ts() + hours.min(24 * 30) * 3600);
    let max_uses = req
        .max_uses
        .filter(|uses| *uses > 0)
        .map(|uses| uses.min(1000));
    sqlx::query(
        "INSERT INTO server_invites (code, server_id, created_by, expires_at, max_uses, uses, created_at)
         VALUES (?, ?, ?, ?, ?, 0, ?)",
    )
    .bind(&code)
    .bind(server_id)
    .bind(user_id)
    .bind(expires_at)
    .bind(max_uses)
    .bind(now_ts())
    .execute(&mut *tx)
    .await
    .map_err(db_err)?;
    tx.commit().await.map_err(db_err)?;
    Ok((
        StatusCode::CREATED,
        Json(InvitePreview {
            code,
            server_id,
            server_name,
            member_count,
            expires_at,
            uses_left: max_uses,
        }),
    ))
}

async fn preview_server_invite(
    State(state): State<AppState>,
    Path(code): Path<String>,
) -> Result<Json<InvitePreview>, (StatusCode, String)> {
    let row: Option<(i64, String, i64, Option<i64>, Option<i64>, i64)> = sqlx::query_as(
        "SELECT s.id, s.name,
                (SELECT COUNT(*) FROM server_members m WHERE m.server_id = s.id),
                i.expires_at, i.max_uses, i.uses
         FROM server_invites i JOIN servers s ON s.id = i.server_id
         WHERE i.code = ?",
    )
    .bind(&code)
    .fetch_optional(&state.pool)
    .await
    .map_err(db_err)?;
    let Some((server_id, server_name, member_count, expires_at, max_uses, uses)) = row else {
        return Err((StatusCode::NOT_FOUND, "Инвайт не найден".into()));
    };
    if expires_at.is_some_and(|expires| expires <= now_ts())
        || max_uses.is_some_and(|limit| uses >= limit)
    {
        return Err((
            StatusCode::GONE,
            "Инвайт истёк или больше не действует".into(),
        ));
    }
    Ok(Json(InvitePreview {
        code,
        server_id,
        server_name,
        member_count,
        expires_at,
        uses_left: max_uses.map(|limit| (limit - uses).max(0)),
    }))
}

async fn join_server_invite(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(code): Path<String>,
) -> Result<Json<ServerSummary>, (StatusCode, String)> {
    let (user_id, _) = current_user(&headers, &state.pool).await?;
    let mut tx = state
        .pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(db_err)?;
    let invite: Option<(i64, Option<i64>, Option<i64>, i64)> = sqlx::query_as(
        "SELECT server_id, expires_at, max_uses, uses FROM server_invites WHERE code = ?",
    )
    .bind(&code)
    .fetch_optional(&mut *tx)
    .await
    .map_err(db_err)?;
    let Some((server_id, expires_at, max_uses, uses)) = invite else {
        return Err((StatusCode::NOT_FOUND, "Инвайт не найден".into()));
    };
    let banned: Option<(i64,)> =
        sqlx::query_as("SELECT user_id FROM server_bans WHERE server_id = ? AND user_id = ?")
            .bind(server_id)
            .bind(user_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(db_err)?;
    if banned.is_some() {
        return Err((StatusCode::FORBIDDEN, "Вход на этот сервер запрещён".into()));
    }
    let server: Option<(String, i64)> =
        sqlx::query_as("SELECT name, owner_id FROM servers WHERE id = ?")
            .bind(server_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(db_err)?;
    let Some((name, owner_id)) = server else {
        return Err((StatusCode::NOT_FOUND, "Сервер не найден".into()));
    };
    let channel_id: Option<i64> = sqlx::query_scalar(
        "SELECT id FROM conversations WHERE server_id = ? AND channel_type = 'text' ORDER BY id LIMIT 1",
    )
    .bind(server_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(db_err)?;
    let member_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM server_members WHERE server_id = ?")
            .bind(server_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(db_err)?;
    let existing_role: Option<String> =
        sqlx::query_scalar("SELECT role FROM server_members WHERE server_id = ? AND user_id = ?")
            .bind(server_id)
            .bind(user_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(db_err)?;
    let joined = existing_role.is_none();
    let (role, member_count) = if let Some(role) = existing_role {
        (role, member_count)
    } else {
        if expires_at.is_some_and(|expires| expires <= now_ts())
            || max_uses.is_some_and(|limit| uses >= limit)
        {
            return Err((
                StatusCode::GONE,
                "Инвайт истёк или больше не действует".into(),
            ));
        }
        if member_count >= 64 {
            return Err((StatusCode::CONFLICT, "На сервере уже 64 участника".into()));
        }
        sqlx::query("UPDATE server_invites SET uses = uses + 1 WHERE code = ?")
            .bind(&code)
            .execute(&mut *tx)
            .await
            .map_err(db_err)?;
        ("member".into(), member_count + 1)
    };
    add_server_member(&mut tx, server_id, user_id).await?;
    tx.commit().await.map_err(db_err)?;
    if joined {
        let members: Vec<i64> = sqlx::query_scalar(
            "SELECT user_id FROM server_members WHERE server_id = ? AND user_id != ?",
        )
        .bind(server_id)
        .bind(user_id)
        .fetch_all(&state.pool)
        .await
        .unwrap_or_default();
        broadcast(
            &state.tx,
            members,
            serde_json::json!({ "type": "server_roster_changed", "data": { "server_id": server_id } }),
        );
    }
    let permissions = server_perms(&state.pool, server_id, user_id)
        .await?
        .unwrap_or_default();
    Ok(Json(ServerSummary {
        id: server_id,
        name,
        owner_id,
        role,
        channel_id: channel_id.unwrap_or_default(),
        member_count,
        permissions,
    }))
}

// Параметры запроса для поиска пользователей: /users?query=alice
#[derive(Deserialize)]
struct UsersQuery {
    query: Option<String>,
}

const EMOJI_AVATAR_NAMES: &[(&str, &[&str])] = &[
    ("🐻", &["медведь", "мишка", "bear"]),
    ("🐼", &["панда", "panda"]),
    ("🦊", &["лиса", "лисичка", "fox"]),
    ("🐸", &["жаба", "лягушка", "frog"]),
    ("🐵", &["обезьяна", "мартышка", "monkey"]),
    ("🐧", &["пингвин", "penguin"]),
    ("🦉", &["сова", "owl"]),
    ("🐺", &["волк", "wolf"]),
    ("🐱", &["кот", "кошка", "котик", "cat"]),
    ("🐶", &["собака", "пёс", "пес", "dog"]),
    ("🦄", &["единорог", "unicorn"]),
    ("🐙", &["осьминог", "спрут", "octopus"]),
    ("🦋", &["бабочка", "butterfly"]),
    ("🐝", &["пчела", "bee"]),
    ("🐢", &["черепаха", "turtle"]),
    ("🦖", &["динозавр", "dino", "dinosaur"]),
    ("🐬", &["дельфин", "dolphin"]),
    ("🦈", &["акула", "shark"]),
    ("🦩", &["фламинго", "flamingo"]),
    ("🦔", &["ёж", "еж", "hedgehog"]),
    ("🐰", &["кролик", "заяц", "rabbit"]),
    ("🦝", &["енот", "raccoon"]),
    ("🦦", &["выдра", "otter"]),
    ("🦭", &["тюлень", "seal"]),
    ("🐨", &["коала", "koala"]),
    ("🐯", &["тигр", "tiger"]),
    ("🦁", &["лев", "lion"]),
    ("🐮", &["корова", "cow"]),
    ("🐷", &["свинья", "поросёнок", "pig"]),
    ("🐹", &["хомяк", "hamster"]),
    ("🐭", &["мышь", "мышка", "mouse"]),
    ("🐤", &["цыплёнок", "птенец", "chick"]),
    ("🦆", &["утка", "duck"]),
    ("🦚", &["павлин", "peacock"]),
    ("🦜", &["попугай", "parrot"]),
    ("🦇", &["летучая мышь", "bat"]),
    ("🐲", &["дракон", "dragon"]),
    ("🐳", &["кит", "whale"]),
    ("🦕", &["динозавр", "dino", "dinosaur"]),
    ("🐞", &["божья коровка", "ladybug"]),
    ("🪲", &["жук", "beetle"]),
    ("🕷️", &["паук", "spider"]),
    ("🐌", &["улитка", "snail"]),
    ("🦀", &["краб", "crab"]),
    ("🦐", &["креветка", "shrimp"]),
    ("🦑", &["кальмар", "squid"]),
    ("🐠", &["рыба", "рыбка", "fish"]),
    ("🐡", &["рыба", "fish"]),
    ("🌻", &["подсолнух", "sunflower"]),
    ("🌙", &["луна", "месяц", "moon"]),
    ("⭐", &["звезда", "star"]),
    ("🔥", &["огонь", "пламя", "fire"]),
    ("💎", &["алмаз", "бриллиант", "diamond"]),
    ("🍀", &["клевер", "clover"]),
    ("🍄", &["гриб", "mushroom"]),
    ("🍓", &["клубника", "земляника", "strawberry"]),
    ("🍉", &["арбуз", "watermelon"]),
    ("🥝", &["киви", "kiwi"]),
    ("🍋", &["лимон", "lemon"]),
    ("🥑", &["авокадо", "avocado"]),
    ("🎧", &["наушники", "headphones"]),
    ("🎨", &["палитра", "palette"]),
    ("🎲", &["кубик", "dice"]),
    ("🪁", &["воздушный змей", "kite"]),
    ("🚀", &["ракета", "rocket"]),
    ("🛸", &["нло", "ufo"]),
    ("🎸", &["гитара", "guitar"]),
    ("🎹", &["пианино", "piano"]),
    ("⚡", &["молния", "lightning"]),
    ("🌈", &["радуга", "rainbow"]),
    ("🧩", &["пазл", "puzzle"]),
    ("🪐", &["планета", "planet"]),
];

fn normalize_emoji(value: &str) -> String {
    value
        .chars()
        .filter(|ch| !matches!(*ch, '\u{fe0f}' | '\u{200d}'))
        .collect()
}

fn emoji_avatar_matches(avatar: &str, query_lower: &str) -> bool {
    let avatar_clean = normalize_emoji(avatar);
    let query_clean = normalize_emoji(query_lower);
    if avatar_clean.is_empty() || query_clean.is_empty() {
        return false;
    }
    if avatar_clean.contains(&query_clean) {
        return true;
    }
    if query_clean.chars().count() < 2 {
        return false;
    }
    EMOJI_AVATAR_NAMES.iter().any(|(emoji, aliases)| {
        normalize_emoji(emoji) == avatar_clean
            && aliases.iter().any(|alias| alias.contains(&query_clean))
    })
}

fn user_matches_search(query: &str, username: &str, display_name: &str, avatar: &str, account_no: i64) -> bool {
    let query = query.trim();
    if query.is_empty() {
        return true;
    }
    if let Some(number) = query
        .strip_prefix('#')
        .and_then(|rest| rest.trim().parse::<i64>().ok())
    {
        return number > 0 && account_no == number;
    }
    let lower = query.to_lowercase();
    username.to_lowercase().contains(&lower)
        || display_name.to_lowercase().contains(&lower)
        || emoji_avatar_matches(avatar, &lower)
}

async fn list_users(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<UsersQuery>,
) -> Result<Json<Vec<UserSummary>>, (StatusCode, String)> {
    let (me_id, _) = current_user(&headers, &state.pool).await?;
    let query = q
        .query
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    // Fetch users ordered by registration id: account_no is the 1-based rank
    // among existing users, so #1 is the first registered account. Filtering in
    // Rust gives Unicode-aware case folding plus emoji-alias search (e.g.
    // "панда" or "panda" finds 🐼) without loading any emoji tables in clients.
    let rows: Vec<(i64, String, String, String, Option<String>)> = sqlx::query_as(
        "SELECT id, username, COALESCE(NULLIF(display_name, ''), username), avatar_emoji, badge
         FROM users ORDER BY id",
    )
    .fetch_all(&state.pool)
    .await
    .map_err(db_err)?;
    let mut users: Vec<UserSummary> = rows
        .into_iter()
        .enumerate()
        .filter_map(|(index, (id, username, display_name, avatar_emoji, badge))| {
            if id == me_id {
                return None;
            }
            let account_no = (index + 1) as i64;
            if let Some(query) = query {
                if !user_matches_search(query, &username, &display_name, &avatar_emoji, account_no) {
                    return None;
                }
            }
            Some(UserSummary {
                id,
                account_no,
                username,
                display_name,
                avatar_emoji,
                badge,
            })
        })
        .collect();
    users.sort_by(|a, b| a.username.cmp(&b.username));
    Ok(Json(users))
}

// ============================================================
// Друзья
// ============================================================

#[derive(Serialize)]
struct FriendSummary {
    id: i64,
    username: String,
    display_name: String,
    avatar_emoji: String,
    badge: Option<String>,
    online: bool,
    presence_status: String,
}

#[derive(Serialize)]
struct FriendRequestSummary {
    id: i64,
    from_user: i64,
    username: String,
    display_name: String,
    avatar_emoji: String,
}

#[derive(Deserialize)]
struct SendFriendRequest {
    username: String,
}

// Список друзей текущего пользователя.
async fn list_friends(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<FriendSummary>>, (StatusCode, String)> {
    let (me_id, _) = current_user(&headers, &state.pool).await?;

    // Друзья — это accepted-заявки, где я участвую в любом направлении.
    let rows: Vec<(i64, String, String, String, Option<String>, String)> = sqlx::query_as(
        "SELECT u.id, u.username, COALESCE(NULLIF(u.display_name, ''), u.username), u.avatar_emoji, u.badge,
                CASE WHEN u.presence_status = 'invisible' THEN 'offline' ELSE u.presence_status END
         FROM friend_requests r
         JOIN users u ON u.id = r.to_user
         WHERE r.from_user = ? AND r.status = 'accepted'
         UNION
          SELECT u.id, u.username, COALESCE(NULLIF(u.display_name, ''), u.username), u.avatar_emoji, u.badge,
                 CASE WHEN u.presence_status = 'invisible' THEN 'offline' ELSE u.presence_status END
          FROM friend_requests r
         JOIN users u ON u.id = r.from_user
         WHERE r.to_user = ? AND r.status = 'accepted'
         ORDER BY username",
    )
    .bind(me_id)
    .bind(me_id)
    .fetch_all(&state.pool)
    .await
    .map_err(db_err)?;

    let online = state.online.lock().await;
    let friends = rows
        .into_iter()
        .map(|(id, username, display_name, avatar_emoji, badge, presence_status)| FriendSummary {
            id,
            username,
            display_name,
            avatar_emoji,
            badge,
            online: presence_status != "offline" && online.contains_key(&id),
            presence_status,
        })
        .collect();

    Ok(Json(friends))
}

// Входящие заявки (которые ждут моего решения).
async fn list_friend_requests(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<FriendRequestSummary>>, (StatusCode, String)> {
    let (me_id, _) = current_user(&headers, &state.pool).await?;

    let rows: Vec<(i64, i64, String, String, String)> = sqlx::query_as(
        "SELECT r.id, r.from_user, u.username, COALESCE(NULLIF(u.display_name, ''), u.username), u.avatar_emoji
         FROM friend_requests r
         JOIN users u ON u.id = r.from_user
         WHERE r.to_user = ? AND r.status = 'pending'
         ORDER BY r.id DESC",
    )
    .bind(me_id)
    .fetch_all(&state.pool)
    .await
    .map_err(db_err)?;

    let requests = rows
        .into_iter()
        .map(
            |(id, from_user, username, display_name, avatar_emoji)| FriendRequestSummary {
                id,
                from_user,
                username,
                display_name,
                avatar_emoji,
            },
        )
        .collect();

    Ok(Json(requests))
}

// Отправить заявку в друзья.
async fn send_friend_request(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<SendFriendRequest>,
) -> Result<StatusCode, (StatusCode, String)> {
    let (me_id, _) = current_user(&headers, &state.pool).await?;

    let other: Option<(i64,)> = sqlx::query_as("SELECT id FROM users WHERE username = ?")
        .bind(&req.username)
        .fetch_optional(&state.pool)
        .await
        .map_err(db_err)?;

    let (to_id,) = match other {
        Some(x) => x,
        None => return Err((StatusCode::NOT_FOUND, "Пользователь не найден".to_string())),
    };

    if to_id == me_id {
        return Err((StatusCode::BAD_REQUEST, "Нельзя добавить себя".to_string()));
    }
    if users_blocked(&state.pool, me_id, to_id).await? {
        return Err(forbidden("Нельзя отправить заявку этому пользователю"));
    }

    // Уже друзья?
    let friends: Option<(i64,)> = sqlx::query_as(
        "SELECT id FROM friend_requests
         WHERE status = 'accepted'
           AND ((from_user = ? AND to_user = ?) OR (from_user = ? AND to_user = ?))",
    )
    .bind(me_id)
    .bind(to_id)
    .bind(to_id)
    .bind(me_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(db_err)?;

    if friends.is_some() {
        return Err((StatusCode::CONFLICT, "Вы уже друзья".to_string()));
    }

    // Уже есть ожидающая заявка (в любом направлении)?
    let pending: Option<(i64,)> = sqlx::query_as(
        "SELECT id FROM friend_requests
         WHERE status = 'pending'
           AND ((from_user = ? AND to_user = ?) OR (from_user = ? AND to_user = ?))",
    )
    .bind(me_id)
    .bind(to_id)
    .bind(to_id)
    .bind(me_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(db_err)?;

    if pending.is_some() {
        return Err((StatusCode::CONFLICT, "Заявка уже отправлена".to_string()));
    }

    sqlx::query(
        "INSERT INTO friend_requests (from_user, to_user, status, created_at)
         VALUES (?, ?, 'pending', ?)",
    )
    .bind(me_id)
    .bind(to_id)
    .bind(now_ts())
    .execute(&state.pool)
    .await
    .map_err(db_err)?;

    // Уведомляем только получателя о новой заявке.
    broadcast(
        &state.tx,
        vec![to_id],
        serde_json::json!({
            "type": "friend_request",
            "data": { "from_user": me_id, "to_user": to_id }
        }),
    );

    Ok(StatusCode::CREATED)
}

// Принять заявку в друзья.
async fn accept_friend_request(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<StatusCode, (StatusCode, String)> {
    let (me_id, _) = current_user(&headers, &state.pool).await?;

    // Находим заявку и проверяем, что она адресована нам.
    let row: Option<(i64, i64)> = sqlx::query_as(
        "SELECT from_user, to_user FROM friend_requests WHERE id = ? AND status = 'pending'",
    )
    .bind(id)
    .fetch_optional(&state.pool)
    .await
    .map_err(db_err)?;

    let (from_user, to_user) = match row {
        Some(x) => x,
        None => return Err((StatusCode::NOT_FOUND, "Заявка не найдена".to_string())),
    };

    if to_user != me_id {
        return Err((StatusCode::FORBIDDEN, "Это не ваша заявка".to_string()));
    }
    if users_blocked(&state.pool, from_user, to_user).await? {
        return Err(forbidden("Нельзя принять заявку от заблокированного пользователя"));
    }

    sqlx::query("UPDATE friend_requests SET status = 'accepted' WHERE id = ?")
        .bind(id)
        .execute(&state.pool)
        .await
        .map_err(db_err)?;

    // Уведомляем отправителя заявки, что её приняли.
    broadcast(
        &state.tx,
        vec![from_user, to_user],
        serde_json::json!({
            "type": "friend_accepted",
            "data": { "from_user": from_user, "to_user": to_user }
        }),
    );

    Ok(StatusCode::OK)
}

// Отклонить заявку в друзья.
async fn decline_friend_request(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<StatusCode, (StatusCode, String)> {
    let (me_id, _) = current_user(&headers, &state.pool).await?;

    // Находим заявку и проверяем, что она адресована нам.
    let row: Option<(i64, i64)> = sqlx::query_as(
        "SELECT from_user, to_user FROM friend_requests WHERE id = ? AND status = 'pending'",
    )
    .bind(id)
    .fetch_optional(&state.pool)
    .await
    .map_err(db_err)?;

    let (from_user, to_user) = match row {
        Some(x) => x,
        None => return Err((StatusCode::NOT_FOUND, "Заявка не найдена".to_string())),
    };

    if to_user != me_id {
        return Err((StatusCode::FORBIDDEN, "Это не ваша заявка".to_string()));
    }

    sqlx::query("DELETE FROM friend_requests WHERE id = ?")
        .bind(id)
        .execute(&state.pool)
        .await
        .map_err(db_err)?;

    // Уведомляем отправителя заявки, что её отклонили.
    broadcast(
        &state.tx,
        vec![from_user, to_user],
        serde_json::json!({
            "type": "friend_declined",
            "data": { "from_user": from_user, "to_user": to_user }
        }),
    );

    Ok(StatusCode::OK)
}

// Удалить пользователя из друзей.
async fn remove_friend(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(friend_id): Path<i64>,
) -> Result<StatusCode, (StatusCode, String)> {
    let (me_id, _) = current_user(&headers, &state.pool).await?;

    let result = sqlx::query(
        "DELETE FROM friend_requests
         WHERE status = 'accepted'
           AND ((from_user = ? AND to_user = ?) OR (from_user = ? AND to_user = ?))",
    )
    .bind(me_id)
    .bind(friend_id)
    .bind(friend_id)
    .bind(me_id)
    .execute(&state.pool)
    .await
    .map_err(db_err)?;

    if result.rows_affected() == 0 {
        return Err((StatusCode::NOT_FOUND, "Друг не найден".to_string()));
    }

    // Уведомляем другого пользователя, что его удалили из друзей.
    broadcast(
        &state.tx,
        vec![me_id, friend_id],
        serde_json::json!({
            "type": "friend_removed",
            "data": { "from_user": me_id, "to_user": friend_id }
        }),
    );

    Ok(StatusCode::OK)
}

async fn users_blocked(pool: &SqlitePool, first: i64, second: i64) -> Result<bool, (StatusCode, String)> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM user_blocks
         WHERE (blocker_id = ? AND blocked_id = ?) OR (blocker_id = ? AND blocked_id = ?))",
    )
    .bind(first)
    .bind(second)
    .bind(second)
    .bind(first)
    .fetch_one(pool)
    .await
    .map_err(db_err)
}

async fn block_user(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(target): Path<i64>,
) -> Result<StatusCode, (StatusCode, String)> {
    let (me, _) = current_user(&headers, &state.pool).await?;
    if target == me {
        return Err(bad_request("Нельзя заблокировать себя"));
    }
    let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM users WHERE id = ?)")
        .bind(target)
        .fetch_one(&state.pool)
        .await
        .map_err(db_err)?;
    if !exists {
        return Err((StatusCode::NOT_FOUND, "Пользователь не найден".into()));
    }
    sqlx::query("INSERT OR IGNORE INTO user_blocks (blocker_id, blocked_id, created_at) VALUES (?, ?, ?)")
        .bind(me)
        .bind(target)
        .bind(now_ts())
        .execute(&state.pool)
        .await
        .map_err(db_err)?;
    sqlx::query(
        "DELETE FROM friend_requests WHERE
         ((from_user = ? AND to_user = ?) OR (from_user = ? AND to_user = ?))
         AND status IN ('pending', 'accepted')",
    )
    .bind(me)
    .bind(target)
    .bind(target)
    .bind(me)
    .execute(&state.pool)
    .await
    .map_err(db_err)?;
    sqlx::query(
        "DELETE FROM conversation_invites WHERE status = 'pending'
         AND ((inviter_id = ? AND invitee_id = ?) OR (inviter_id = ? AND invitee_id = ?))",
    )
    .bind(me).bind(target).bind(target).bind(me)
    .execute(&state.pool).await.map_err(db_err)?;
    broadcast(&state.tx, vec![me, target], serde_json::json!({
        "type": "friend_removed", "data": { "from_user": me, "to_user": target }
    }));
    Ok(StatusCode::OK)
}

async fn unblock_user(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(target): Path<i64>,
) -> Result<StatusCode, (StatusCode, String)> {
    let (me, _) = current_user(&headers, &state.pool).await?;
    sqlx::query("DELETE FROM user_blocks WHERE blocker_id = ? AND blocked_id = ?")
        .bind(me)
        .bind(target)
        .execute(&state.pool)
        .await
        .map_err(db_err)?;
    Ok(StatusCode::OK)
}

// ============================================================
// Комнаты
// ============================================================

#[derive(Deserialize)]
struct CreateRoomRequest {
    name: String,
}

#[derive(Serialize)]
struct Conversation {
    id: i64,
    name: Option<String>,
    kind: String,
}

async fn create_room(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<CreateRoomRequest>,
) -> Result<(StatusCode, Json<Conversation>), (StatusCode, String)> {
    let (user_id, _) = current_user(&headers, &state.pool).await?;
    let name = req.name.trim();
    if !(1..=48).contains(&name.chars().count()) || name.chars().any(char::is_control) {
        return Err((
            StatusCode::BAD_REQUEST,
            "Название комнаты: 1–48 символов".to_string(),
        ));
    }

    let mut tx = state.pool.begin().await.map_err(db_err)?;
    let result =
        sqlx::query("INSERT INTO conversations (name, kind, created_at) VALUES (?, 'group', ?)")
            .bind(name)
            .bind(now_ts())
            .execute(&mut *tx)
            .await
            .map_err(db_err)?;

    let id = result.last_insert_rowid();

    sqlx::query("INSERT INTO conversation_members (conversation_id, user_id) VALUES (?, ?)")
        .bind(id)
        .bind(user_id)
        .execute(&mut *tx)
        .await
        .map_err(db_err)?;
    tx.commit().await.map_err(db_err)?;

    Ok((
        StatusCode::CREATED,
        Json(Conversation {
            id,
            name: Some(name.into()),
            kind: "group".to_string(),
        }),
    ))
}

#[derive(Deserialize)]
struct AddRoomMemberRequest {
    username: String,
}

async fn add_room_member(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(conversation_id): Path<i64>,
    Json(req): Json<AddRoomMemberRequest>,
) -> Result<StatusCode, (StatusCode, String)> {
    let (inviter_id, _) = current_user(&headers, &state.pool).await?;

    let room: Option<(String,)> =
        sqlx::query_as("SELECT kind FROM conversations WHERE id = ? AND server_id IS NULL")
            .bind(conversation_id)
            .fetch_optional(&state.pool)
            .await
            .map_err(db_err)?;

    if !matches!(room, Some((ref kind,)) if kind == "group") {
        return Err((StatusCode::NOT_FOUND, "Комната не найдена".to_string()));
    }

    let inviter_is_member: Option<(i64,)> = sqlx::query_as(
        "SELECT user_id FROM conversation_members WHERE conversation_id = ? AND user_id = ?",
    )
    .bind(conversation_id)
    .bind(inviter_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(db_err)?;

    if inviter_is_member.is_none() {
        return Err((
            StatusCode::FORBIDDEN,
            "Вы не участник этой комнаты".to_string(),
        ));
    }

    let invited: Option<(i64,)> = sqlx::query_as("SELECT id FROM users WHERE username = ?")
        .bind(req.username.trim())
        .fetch_optional(&state.pool)
        .await
        .map_err(db_err)?;
    let Some((invited_id,)) = invited else {
        return Err((StatusCode::NOT_FOUND, "Пользователь не найден".to_string()));
    };

    if invited_id == inviter_id {
        return Err((StatusCode::BAD_REQUEST, "Нельзя пригласить себя".into()));
    }
    if users_blocked(&state.pool, inviter_id, invited_id).await? {
        return Err(forbidden("Приглашение этому пользователю недоступно"));
    }
    let group_limit = state.limits.read().await.group_limit;
    let mut tx = state.pool.begin_with("BEGIN IMMEDIATE").await.map_err(db_err)?;
    let already_member: Option<(i64,)> = sqlx::query_as(
        "SELECT user_id FROM conversation_members WHERE conversation_id = ? AND user_id = ?",
    )
    .bind(conversation_id)
    .bind(invited_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(db_err)?;
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM conversation_members WHERE conversation_id = ?",
    )
    .bind(conversation_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(db_err)?;
    let pending: Option<(i64,)> = sqlx::query_as(
        "SELECT id FROM conversation_invites WHERE conversation_id = ? AND invitee_id = ? AND status = 'pending'",
    )
    .bind(conversation_id)
    .bind(invited_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(db_err)?;
    if already_member.is_some() || pending.is_some() || count >= group_limit {
        return Err((
            StatusCode::CONFLICT,
            format!("Пользователь уже в группе/приглашён или достигнут лимит в {group_limit} человек"),
        ));
    }
    let invite = sqlx::query(
        "INSERT INTO conversation_invites (conversation_id, inviter_id, invitee_id, created_at)
         VALUES (?, ?, ?, ?)",
    )
    .bind(conversation_id)
    .bind(inviter_id)
    .bind(invited_id)
    .bind(now_ts())
    .execute(&mut *tx)
    .await
    .map_err(db_err)?;
    tx.commit().await.map_err(db_err)?;
    broadcast(
        &state.tx,
        vec![invited_id],
        serde_json::json!({
            "type": "room_invite",
            "data": { "id": invite.last_insert_rowid(), "conversation_id": conversation_id }
        }),
    );

    Ok(StatusCode::ACCEPTED)
}

#[derive(Serialize)]
struct RoomInvite {
    id: i64,
    conversation_id: i64,
    conversation_name: String,
    inviter_name: String,
    created_at: i64,
}

async fn list_room_invites(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<RoomInvite>>, (StatusCode, String)> {
    let (user_id, _) = current_user(&headers, &state.pool).await?;
    let rows = sqlx::query_as::<_, (i64, i64, String, String, i64)>(
        "SELECT i.id, i.conversation_id, c.name, COALESCE(NULLIF(u.display_name, ''), u.username), i.created_at
         FROM conversation_invites i
         JOIN conversations c ON c.id = i.conversation_id
         JOIN users u ON u.id = i.inviter_id
         WHERE i.invitee_id = ? AND i.status = 'pending'
         ORDER BY i.id DESC",
    )
    .bind(user_id)
    .fetch_all(&state.pool)
    .await
    .map_err(db_err)?;
    Ok(Json(rows.into_iter().map(|(id, conversation_id, conversation_name, inviter_name, created_at)| {
        RoomInvite { id, conversation_id, conversation_name, inviter_name, created_at }
    }).collect()))
}

async fn accept_room_invite(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(invite_id): Path<i64>,
) -> Result<StatusCode, (StatusCode, String)> {
    let (user_id, _) = current_user(&headers, &state.pool).await?;
    let mut tx = state.pool.begin_with("BEGIN IMMEDIATE").await.map_err(db_err)?;
    let invite: Option<(i64, i64)> = sqlx::query_as(
        "SELECT conversation_id, inviter_id FROM conversation_invites
         WHERE id = ? AND invitee_id = ? AND status = 'pending'",
    ).bind(invite_id).bind(user_id).fetch_optional(&mut *tx).await.map_err(db_err)?;
    let Some((conversation_id, inviter_id)) = invite else {
        return Err((StatusCode::NOT_FOUND, "Приглашение не найдено".into()));
    };
    let blocked: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM user_blocks WHERE
         (blocker_id = ? AND blocked_id = ?) OR (blocker_id = ? AND blocked_id = ?))",
    ).bind(user_id).bind(inviter_id).bind(inviter_id).bind(user_id)
        .fetch_one(&mut *tx).await.map_err(db_err)?;
    if blocked { return Err(forbidden("Приглашение от заблокированного пользователя нельзя принять")); }
    let limit = state.limits.read().await.group_limit;
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM conversation_members WHERE conversation_id = ?",
    ).bind(conversation_id).fetch_one(&mut *tx).await.map_err(db_err)?;
    if count >= limit {
        return Err((StatusCode::CONFLICT, format!("Достигнут лимит в {limit} участников")));
    }
    sqlx::query("INSERT OR IGNORE INTO conversation_members (conversation_id, user_id) VALUES (?, ?)")
        .bind(conversation_id).bind(user_id).execute(&mut *tx).await.map_err(db_err)?;
    sqlx::query("UPDATE conversation_invites SET status = 'accepted' WHERE id = ?")
        .bind(invite_id).execute(&mut *tx).await.map_err(db_err)?;
    tx.commit().await.map_err(db_err)?;
    calls::membership_added(&state, conversation_id, user_id).await;
    broadcast(&state.tx, vec![user_id], serde_json::json!({
        "type": "conversation_created", "data": { "id": conversation_id, "kind": "group" }
    }));
    Ok(StatusCode::OK)
}

async fn decline_room_invite(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(invite_id): Path<i64>,
) -> Result<StatusCode, (StatusCode, String)> {
    let (user_id, _) = current_user(&headers, &state.pool).await?;
    let result = sqlx::query(
        "UPDATE conversation_invites SET status = 'declined'
         WHERE id = ? AND invitee_id = ? AND status = 'pending'",
    ).bind(invite_id).bind(user_id).execute(&state.pool).await.map_err(db_err)?;
    if result.rows_affected() == 0 {
        return Err((StatusCode::NOT_FOUND, "Приглашение не найдено".into()));
    }
    Ok(StatusCode::OK)
}


// ============================================================
// Приглашения в голосовой канал сервера
// ============================================================

#[derive(Serialize)]
struct CallInvite {
    id: i64,
    server_id: i64,
    voice_conversation_id: i64,
    server_name: String,
    channel_name: String,
    inviter_name: String,
    created_at: i64,
}

#[derive(Deserialize)]
struct CallInviteRequest {
    voice_conversation_id: i64,
    to_user: i64,
}

async fn list_call_invites(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<CallInvite>>, (StatusCode, String)> {
    let (user_id, _) = current_user(&headers, &state.pool).await?;
    let rows = sqlx::query_as::<_, (i64, i64, i64, String, String, String, i64)>(
        "SELECT i.id, i.server_id, i.voice_conversation_id, s.name, c.name,
                COALESCE(NULLIF(u.display_name, ''), u.username), i.created_at
         FROM call_invites i
         JOIN servers s ON s.id = i.server_id
         JOIN conversations c ON c.id = i.voice_conversation_id
         JOIN users u ON u.id = i.from_user
         WHERE i.to_user = ? AND i.status = 'pending'
         ORDER BY i.id DESC",
    )
    .bind(user_id)
    .fetch_all(&state.pool)
    .await
    .map_err(db_err)?;
    Ok(Json(rows.into_iter().map(
        |(id, server_id, voice_conversation_id, server_name, channel_name, inviter_name, created_at)| {
            CallInvite { id, server_id, voice_conversation_id, server_name, channel_name, inviter_name, created_at }
        },
    ).collect()))
}

async fn create_call_invite(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<CallInviteRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let (from, _) = current_user(&headers, &state.pool).await?;
    let channel: Option<(i64, String)> = sqlx::query_as(
        "SELECT server_id, name FROM conversations
         WHERE id = ? AND server_id IS NOT NULL AND channel_type = 'voice'",
    )
    .bind(req.voice_conversation_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(db_err)?;
    let Some((server_id, channel_name)) = channel else {
        return Err(bad_request("Канал для звонка не найден"));
    };
    let is_member: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM server_members WHERE server_id = ? AND user_id = ?)",
    )
    .bind(server_id).bind(from)
    .fetch_one(&state.pool).await.map_err(db_err)?;
    if !is_member {
        return Err(forbidden("Только участник сервера может звать в его голосовой канал"));
    }
    if req.to_user == from {
        return Err(bad_request("Нельзя звать самого себя"));
    }
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM users WHERE id = ?)",
    ).bind(req.to_user).fetch_one(&state.pool).await.map_err(db_err)?;
    if !exists {
        return Err(bad_request("Пользователь не найден"));
    }
    let pending: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM call_invites WHERE server_id = ? AND voice_conversation_id = ?
         AND from_user = ? AND to_user = ? AND status = 'pending')",
    )
    .bind(server_id).bind(req.voice_conversation_id).bind(from).bind(req.to_user)
    .fetch_one(&state.pool).await.map_err(db_err)?;
    let id: i64 = if pending {
        sqlx::query_scalar(
            "SELECT id FROM call_invites WHERE server_id = ? AND voice_conversation_id = ?
             AND from_user = ? AND to_user = ? AND status = 'pending' ORDER BY id DESC LIMIT 1",
        )
        .bind(server_id).bind(req.voice_conversation_id).bind(from).bind(req.to_user)
        .fetch_one(&state.pool).await.map_err(db_err)?
    } else {
        sqlx::query(
            "INSERT INTO call_invites (server_id, voice_conversation_id, from_user, to_user, status, created_at)
             VALUES (?, ?, ?, ?, 'pending', ?)",
        )
        .bind(server_id).bind(req.voice_conversation_id).bind(from).bind(req.to_user)
        .bind(now_ts()).execute(&state.pool).await.map_err(db_err)?;
        sqlx::query_scalar("SELECT last_insert_rowid()")
            .fetch_one(&state.pool).await.map_err(db_err)?
    };
    let inviter_name: String = sqlx::query_scalar(
        "SELECT COALESCE(NULLIF(display_name, ''), username) FROM users WHERE id = ?",
    ).bind(from).fetch_one(&state.pool).await.unwrap_or_default();
    broadcast(&state.tx, vec![req.to_user], serde_json::json!({
        "type": "call_invite",
        "data": {
            "invite_id": id, "server_id": server_id,
            "voice_conversation_id": req.voice_conversation_id,
            "from_user": from, "channel_name": channel_name,
            "inviter_name": inviter_name
        }
    }));
    Ok(Json(serde_json::json!({ "ok": true, "id": id })))
}

async fn accept_call_invite(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(invite_id): Path<i64>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let (user_id, _) = current_user(&headers, &state.pool).await?;
    let mut tx = state.pool.begin_with("BEGIN IMMEDIATE").await.map_err(db_err)?;
    let invite: Option<(i64, i64, i64)> = sqlx::query_as(
        "SELECT server_id, voice_conversation_id, from_user FROM call_invites
         WHERE id = ? AND to_user = ? AND status = 'pending'",
    )
    .bind(invite_id).bind(user_id).fetch_optional(&mut *tx).await.map_err(db_err)?;
    let Some((server_id, voice_conversation_id, from_user)) = invite else {
        return Err((StatusCode::NOT_FOUND, "Приглашение не найдено".into()));
    };
    add_server_member(&mut tx, server_id, user_id).await?;
    sqlx::query("UPDATE call_invites SET status = 'accepted' WHERE id = ?")
        .bind(invite_id).execute(&mut *tx).await.map_err(db_err)?;
    let server_name: String = sqlx::query_scalar("SELECT name FROM servers WHERE id = ?")
        .bind(server_id).fetch_one(&mut *tx).await.map_err(db_err)?;
    let channel_name: String = sqlx::query_scalar("SELECT name FROM conversations WHERE id = ?")
        .bind(voice_conversation_id).fetch_one(&mut *tx).await.map_err(db_err)?;
    tx.commit().await.map_err(db_err)?;

    let audience: Vec<i64> = sqlx::query_scalar("SELECT user_id FROM server_members WHERE server_id = ?")
        .bind(server_id).fetch_all(&state.pool).await.unwrap_or_default();
    broadcast(&state.tx, audience, serde_json::json!({
        "type": "server_roster_changed", "data": { "server_id": server_id }
    }));
    broadcast(&state.tx, vec![from_user], serde_json::json!({
        "type": "call_invite_accepted",
        "data": { "invite_id": invite_id, "user_id": user_id, "server_id": server_id,
                  "voice_conversation_id": voice_conversation_id }
    }));
    publish_presence(&state, user_id).await;
    Ok(Json(serde_json::json!({
        "ok": true, "server_id": server_id, "voice_conversation_id": voice_conversation_id,
        "server_name": server_name, "channel_name": channel_name
    })))
}

async fn decline_call_invite(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(invite_id): Path<i64>,
) -> Result<StatusCode, (StatusCode, String)> {
    let (user_id, _) = current_user(&headers, &state.pool).await?;
    let from_user: Option<i64> = sqlx::query_scalar(
        "SELECT from_user FROM call_invites WHERE id = ? AND to_user = ? AND status = 'pending'",
    )
    .bind(invite_id).bind(user_id).fetch_optional(&state.pool).await.map_err(db_err)?;
    let Some(from_user) = from_user else {
        return Err((StatusCode::NOT_FOUND, "Приглашение не найдено".into()));
    };
    sqlx::query("UPDATE call_invites SET status = 'declined' WHERE id = ?")
        .bind(invite_id).execute(&state.pool).await.map_err(db_err)?;
    broadcast(&state.tx, vec![from_user], serde_json::json!({
        "type": "call_declined", "data": { "invite_id": invite_id, "user_id": user_id }
    }));
    Ok(StatusCode::OK)
}

// ============================================================
// Личные сообщения (DM)
// ============================================================

#[derive(Deserialize)]
struct DmRequest {
    username: String,
}

async fn start_dm(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<DmRequest>,
) -> Result<Json<Conversation>, (StatusCode, String)> {
    let (me_id, _) = current_user(&headers, &state.pool).await?;

    let other: Option<(i64, String)> =
        sqlx::query_as("SELECT id, username FROM users WHERE username = ?")
            .bind(&req.username)
            .fetch_optional(&state.pool)
            .await
            .map_err(db_err)?;

    let (other_id, other_name) = match other {
        Some(x) => x,
        None => return Err((StatusCode::NOT_FOUND, "Пользователь не найден".to_string())),
    };

    if other_id == me_id {
        return Err((
            StatusCode::BAD_REQUEST,
            "Нельзя писать самому себе".to_string(),
        ));
    }
    if users_blocked(&state.pool, me_id, other_id).await? {
        return Err(forbidden("Личные сообщения между этими пользователями отключены"));
    }

    // Настройка приватности: «только друзья» реально проверяется здесь, а не
    // только прячет кнопку в интерфейсе.
    let policy: Option<(String,)> = sqlx::query_as("SELECT dm_policy FROM users WHERE id = ?")
        .bind(other_id)
        .fetch_optional(&state.pool)
        .await
        .map_err(db_err)?;
    if policy.is_some_and(|(policy,)| policy == "friends") {
        let friends: Option<(i64,)> = sqlx::query_as(
            "SELECT 1 FROM friend_requests
             WHERE status = 'accepted'
               AND ((from_user = ? AND to_user = ?) OR (from_user = ? AND to_user = ?))
             LIMIT 1",
        )
        .bind(me_id)
        .bind(other_id)
        .bind(other_id)
        .bind(me_id)
        .fetch_optional(&state.pool)
        .await
        .map_err(db_err)?;
        if friends.is_none() {
            return Err((
                StatusCode::FORBIDDEN,
                "Этот пользователь принимает сообщения только от друзей".to_string(),
            ));
        }
    }

    let mut tx = state
        .pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(db_err)?;
    let existing: Option<(i64,)> = sqlx::query_as(
        "SELECT c.id
         FROM conversations c
         JOIN conversation_members a ON a.conversation_id = c.id AND a.user_id = ?
         JOIN conversation_members b ON b.conversation_id = c.id AND b.user_id = ?
         WHERE c.kind = 'dm'
         LIMIT 1",
    )
    .bind(me_id)
    .bind(other_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(db_err)?;

    if let Some((id,)) = existing {
        tx.commit().await.map_err(db_err)?;
        return Ok(Json(Conversation {
            id,
            name: Some(other_name),
            kind: "dm".to_string(),
        }));
    }

    let result =
        sqlx::query("INSERT INTO conversations (name, kind, created_at) VALUES (NULL, 'dm', ?)")
            .bind(now_ts())
            .execute(&mut *tx)
            .await
            .map_err(db_err)?;

    let id = result.last_insert_rowid();

    sqlx::query(
        "INSERT INTO conversation_members (conversation_id, user_id) VALUES (?, ?), (?, ?)",
    )
    .bind(id)
    .bind(me_id)
    .bind(id)
    .bind(other_id)
    .execute(&mut *tx)
    .await
    .map_err(db_err)?;
    tx.commit().await.map_err(db_err)?;

    // Собеседник тоже сразу увидит новую личную переписку в списке.
    broadcast(
        &state.tx,
        vec![me_id, other_id],
        serde_json::json!({
            "type": "conversation_created",
            "data": { "id": id, "kind": "dm" }
        }),
    );

    Ok(Json(Conversation {
        id,
        name: Some(other_name),
        kind: "dm".to_string(),
    }))
}

// ============================================================
// Список бесед текущего пользователя
// ============================================================

async fn list_conversations(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<serde_json::Value>>, (StatusCode, String)> {
    let (user_id, _) = current_user(&headers, &state.pool).await?;

    // Correlated MAX uses messages_conversation_created; global member fetch
    // replaces the old 1 + 2*N queries for the conversation list.
    let rows: Vec<(i64, Option<String>, String, i64, i64)> = sqlx::query_as(
        "SELECT c.id, c.name, c.kind,
                COALESCE((SELECT MAX(msg.created_at) FROM messages msg WHERE msg.conversation_id = c.id), 0),
                COALESCE(un.count, 0)
         FROM conversations c
         JOIN conversation_members me ON me.conversation_id = c.id AND me.user_id = ?
         LEFT JOIN conversation_unreads un ON un.conversation_id = c.id AND un.user_id = ?
         WHERE c.server_id IS NULL
         ORDER BY 4 DESC, c.id DESC",
    )
    .bind(user_id).bind(user_id)
    .fetch_all(&state.pool)
    .await
    .map_err(db_err)?;

    let member_rows: Vec<(i64, i64, String, String)> = sqlx::query_as(
        "SELECT m.conversation_id, u.id, COALESCE(NULLIF(u.display_name, ''), u.username), u.avatar_emoji
         FROM conversation_members m
         JOIN users u ON u.id = m.user_id
         WHERE m.conversation_id IN (SELECT conversation_id FROM conversation_members WHERE user_id = ?)
         ORDER BY u.username",
    )
    .bind(user_id)
    .fetch_all(&state.pool)
    .await
    .map_err(db_err)?;
    let mut by_conversation: HashMap<i64, Vec<(i64, String, String)>> = HashMap::new();
    for (cid, uid, name, avatar) in member_rows {
        by_conversation.entry(cid).or_default().push((uid, name, avatar));
    }

    let mut conversations = Vec::with_capacity(rows.len());
    for (id, name, kind, updated_at, unread) in rows {
        let members = by_conversation.remove(&id).unwrap_or_default();
        let (display_name, avatar_emoji) = if kind == "dm" {
            members
                .iter()
                .find(|(uid, _, _)| *uid != user_id)
                .map(|(_, name, avatar)| (name.clone(), avatar.clone()))
                .unwrap_or_else(|| (name.clone().unwrap_or_default(), String::new()))
        } else {
            (name.clone().unwrap_or_default(), String::new())
        };
        let participants: Vec<String> = if kind == "group" {
            members.into_iter().map(|(_, name, _)| name).collect()
        } else {
            Vec::new()
        };
        conversations.push(serde_json::json!({
            "id": id, "name": display_name, "kind": kind, "participants": participants,
            "avatar_emoji": avatar_emoji, "updated_at": updated_at, "unread": unread
        }));
    }

    Ok(Json(conversations))
}

async fn mark_conversation_read(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(conversation_id): Path<i64>,
) -> Result<StatusCode, (StatusCode, String)> {
    let (user_id, _) = current_user(&headers, &state.pool).await?;
    let member: Option<(i64,)> = sqlx::query_as(
        "SELECT user_id FROM conversation_members WHERE conversation_id = ? AND user_id = ?",
    ).bind(conversation_id).bind(user_id).fetch_optional(&state.pool).await.map_err(db_err)?;
    if member.is_none() { return Err(forbidden("Вы не участник этой беседы")); }
    sqlx::query("UPDATE conversation_unreads SET count = 0 WHERE user_id = ? AND conversation_id = ?")
        .bind(user_id).bind(conversation_id).execute(&state.pool).await.map_err(db_err)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn list_conversation_members(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(conversation_id): Path<i64>,
) -> Result<Json<Vec<serde_json::Value>>, (StatusCode, String)> {
    let (user_id, _) = current_user(&headers, &state.pool).await?;
    let member: Option<(i64,)> = sqlx::query_as(
        "SELECT user_id FROM conversation_members WHERE conversation_id = ? AND user_id = ?",
    )
    .bind(conversation_id)
    .bind(user_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(db_err)?;
    if member.is_none() {
        return Err((StatusCode::FORBIDDEN, "Вы не участник этой беседы".into()));
    }
    let rows: Vec<(i64, String, String, String)> = sqlx::query_as(
        "SELECT u.id, u.username, COALESCE(NULLIF(u.display_name, ''), u.username), u.avatar_emoji
         FROM conversation_members m JOIN users u ON u.id = m.user_id
         WHERE m.conversation_id = ? ORDER BY u.username",
    )
    .bind(conversation_id)
    .fetch_all(&state.pool)
    .await
    .map_err(db_err)?;
    Ok(Json(rows.into_iter().map(|(id, username, display_name, avatar_emoji)| serde_json::json!({
        "user_id": id, "username": username, "display_name": display_name, "avatar_emoji": avatar_emoji
    })).collect()))
}


// ============================================================
// Сообщения
// ============================================================

#[derive(Deserialize)]
struct SendMessageRequest {
    payload: EncryptedPayload,
    #[serde(default)]
    request_id: Option<String>,
    // Голосовое сообщение: id файла на сервере, чтобы сервер знал, какое
    // сообщение чата удалить после прослушивания (сам payload зашифрован).
    #[serde(default)]
    voice_id: Option<i64>,
}

#[derive(Serialize, Deserialize, Clone)]
struct EncryptedPayload {
    version: u8,
    iv: String,
    ciphertext: String,
    envelopes: Vec<KeyEnvelope>,
}

#[derive(Serialize, Deserialize, Clone)]
struct KeyEnvelope {
    user_id: i64,
    iv: String,
    wrapped_key: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub(crate) struct SystemMessage {
    pub kind: String,
    pub status: String,
    #[serde(default)]
    pub duration: i64,
    #[serde(default)]
    pub caller_id: i64,
    #[serde(default)]
    pub caller_name: String,
    #[serde(default)]
    pub group: bool,
}

#[derive(Serialize, Clone)]
struct Message {
    id: i64,
    conversation_id: i64,
    user_id: i64,
    username: String,
    display_name: String,
    avatar_emoji: String,
    // Значок артиста едет вместе с автором: он должен быть виден в любом
    // чате и на любом сервере, а не только в профиле.
    badge: Option<String>,
    // Цвет роли автора на сервере, к которому относится канал. В личках и
    // группах роли нет, поэтому поле пустое — интерфейс в этом случае красит
    // имя как обычно. Пустая строка превращается в None до сериализации,
    // чтобы клиенту не приходилось проверять два разных «пусто».
    role_color: Option<String>,
    crypto_public_key: String,
    payload: EncryptedPayload,
    created_at: i64,
    #[serde(default)]
    reactions: Vec<serde_json::Value>,
    /// Системное embedded-сообщение (например, пропущенный/завершённый звонок).
    /// Оно не зашифровано и не принадлежит участнику; payload остаётся
    /// безопасной пустой заглушкой для старых клиентов.
    #[serde(skip_serializing_if = "Option::is_none")]
    system: Option<SystemMessage>,
}

fn dummy_system_payload() -> EncryptedPayload {
    EncryptedPayload {
        version: 1,
        iv: "AAAAAAAAAAAAAAAA".to_string(),
        ciphertext: "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=".to_string(),
        envelopes: Vec::new(),
    }
}

#[derive(Serialize)]
struct ConversationKey {
    user_id: i64,
    username: String,
    avatar_emoji: String,
    crypto_public_key: String,
}

fn valid_payload(payload: &EncryptedPayload, max_ciphertext: usize) -> bool {
    payload.version == 1
        && valid_base64(&payload.iv, 12..=12)
        && valid_base64(&payload.ciphertext, 17..=max_ciphertext)
        && (1..=64).contains(&payload.envelopes.len())
        && payload.envelopes.iter().all(|envelope| {
            valid_base64(&envelope.iv, 12..=12) && valid_base64(&envelope.wrapped_key, 48..=48)
        })
}

fn covers_members(payload: &EncryptedPayload, members: &[(i64,)]) -> bool {
    let mut envelope_ids: Vec<i64> = payload
        .envelopes
        .iter()
        .map(|envelope| envelope.user_id)
        .collect();
    envelope_ids.sort_unstable();
    envelope_ids.into_iter().eq(members.iter().map(|(id,)| *id))
}

/// Каталог файлов голосовых сообщений внутри data_dir.
fn voice_dir(state: &AppState) -> PathBuf {
    state.data_dir.join("voice")
}

fn voice_file_path(state: &AppState, id: i64) -> PathBuf {
    voice_dir(state).join(format!("{id}.bin"))
}

/// Полное удаление голосового: файл, строки голосового/прослушиваний И само
/// сообщение чата с маркером; всем участникам уходит `message_deleted`,
/// чтобы пузырёк исчез из открытых чатов сразу, а не после перезагрузки.
/// Удаляет голосовые вместе с файлами и сообщениями для набора бесед.
/// Используется при удалении каналов, серверов, личек и аккаунтов — иначе
/// файлы и строки voice_messages оставались бы сиротами до еженедельной уборки.
async fn purge_voice_for_conversations(state: &AppState, ids: &[i64]) {
    for conversation_id in ids {
        let voices: Vec<i64> = sqlx::query_scalar(
            "SELECT id FROM voice_messages WHERE conversation_id = ?",
        )
        .bind(*conversation_id)
        .fetch_all(&state.pool)
        .await
        .unwrap_or_default();
        for id in voices {
            delete_voice_row(state, id).await;
        }
    }
}

async fn delete_voice_row(state: &AppState, id: i64) {
    let link: Option<(i64, Option<i64>)> = sqlx::query_as(
        "SELECT conversation_id, message_id FROM voice_messages WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(&state.pool)
    .await
    .ok()
    .flatten();
    let _ = tokio::fs::remove_file(voice_file_path(state, id)).await;
    let _ = sqlx::query("DELETE FROM voice_message_listens WHERE voice_id = ?")
        .bind(id)
        .execute(&state.pool)
        .await;
    let _ = sqlx::query("DELETE FROM voice_messages WHERE id = ?")
        .bind(id)
        .execute(&state.pool)
        .await;
    if let Some((conversation_id, Some(message_id))) = link {
        let _ = sqlx::query("DELETE FROM message_reactions WHERE message_id = ?")
            .bind(message_id).execute(&state.pool).await;
        let _ = sqlx::query("DELETE FROM messages WHERE id = ? AND conversation_id = ?")
            .bind(message_id)
            .bind(conversation_id)
            .execute(&state.pool)
            .await;
        let members: Vec<i64> = sqlx::query_scalar(
            "SELECT user_id FROM conversation_members WHERE conversation_id = ?",
        )
        .bind(conversation_id)
        .fetch_all(&state.pool)
        .await
        .unwrap_or_default();
        broadcast(
            &state.tx,
            members,
            serde_json::json!({
                "type": "message_deleted",
                "data": { "conversation_id": conversation_id, "message_id": message_id, "voice_id": id }
            }),
        );
    }
}

/// Чистка просроченных голосовых (старше 7 дней) — и на старте, и при загрузке.
/// Самим сообщением чата (если привязано) тоже сносим, иначе осталась бы
/// карточка с кнопкой, ведущей в 404. Без рассылки: стартовый sweep идёт до
/// поднятия сервера, загрузочный — редкий путь, клиенты догрузят при reload.
/// На старте убираем файлы голосовых, чьи строки уже удалены (например,
/// если unlink при удалении не прошёл):иначе диск засорён мёртвыми .bin.
async fn sweep_orphan_voice_files(pool: &SqlitePool, data_dir: &std::path::Path) {
    let dir = data_dir.join("voice");
    let Ok(mut entries) = tokio::fs::read_dir(&dir).await else { return };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("bin") { continue; }
        let Some(id) = path.file_stem().and_then(|stem| stem.to_str())
            .and_then(|stem| stem.parse::<i64>().ok()) else { continue };
        let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM voice_messages WHERE id = ?)")
            .bind(id).fetch_one(pool).await.unwrap_or(false);
        if !exists {
            let _ = tokio::fs::remove_file(&path).await;
        }
    }
}

async fn sweep_expired_voice(pool: &SqlitePool, data_dir: &std::path::Path) {
    let cutoff = now_ts() - 7 * 24 * 3600;
    let Ok(rows) = sqlx::query_as::<_, (i64, i64, Option<i64>)>(
        "SELECT id, conversation_id, message_id FROM voice_messages WHERE created_at < ?",
    )
    .bind(cutoff)
    .fetch_all(pool)
    .await else {
        return;
    };
    for (id, conversation_id, message_id) in rows {
        let _ = tokio::fs::remove_file(data_dir.join("voice").join(format!("{id}.bin"))).await;
        let _ = sqlx::query("DELETE FROM voice_message_listens WHERE voice_id = ?")
            .bind(id)
            .execute(pool)
            .await;
        let _ = sqlx::query("DELETE FROM voice_messages WHERE id = ?")
            .bind(id)
            .execute(pool)
            .await;
        if let Some(message_id) = message_id {
            let _ = sqlx::query("DELETE FROM messages WHERE id = ? AND conversation_id = ?")
                .bind(message_id)
                .bind(conversation_id)
                .execute(pool)
                .await;
        }
    }
}

/// Загрузка голосового сообщения: тело — аудиофайл (Opus/WebM или AAC), метаданные в заголовках.
async fn upload_voice_message(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    rate_guard("voice", &headers, peer, 20).await?;
    let (user_id, _) = current_user(&headers, &state.pool).await?;
    let conversation_id: i64 = headers
        .get("x-conversation-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| bad_request("Не указан диалог голосового сообщения"))?;
    if !(29..=1_000_028).contains(&body.len()) {
        return Err((StatusCode::PAYLOAD_TOO_LARGE, "Голосовое сообщение: до 1 МБ".into()));
    }
    let duration_secs: i64 = headers
        .get("x-duration-secs")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
        .clamp(0, 30);
    let raw_mime = headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("audio/webm");
    if raw_mime != "application/vnd.belka.encrypted" {
        return Err((StatusCode::UNSUPPORTED_MEDIA_TYPE, "Обновите клиент для отправки зашифрованного голосового".into()));
    }
    let mime = raw_mime;
    // Голосовые — только личка: в группах и серверах они не предусмотрены
    // (и засоряли бы каналы), сервер это enforce'ит, а не только интерфейс.
    let room_kind: Option<(Option<i64>, String)> = sqlx::query_as(
        "SELECT server_id, kind FROM conversations WHERE id = ?",
    )
    .bind(conversation_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(db_err)?;
    match room_kind {
        Some((None, kind)) if kind == "dm" => {}
        _ => return Err(forbidden("Голосовые сообщения доступны только в личных сообщениях")),
    }
    let perms = conversation_perms(&state.pool, conversation_id, user_id)
        .await?
        .ok_or_else(|| forbidden("Нет доступа к беседе"))?;
    if !perms.send_messages {
        return Err(forbidden("Роль запрещает отправку сообщений"));
    }
    let dm_peer: Option<i64> = sqlx::query_scalar(
        "SELECT other.user_id FROM conversation_members other
         JOIN conversations c ON c.id = other.conversation_id
         WHERE other.conversation_id = ? AND other.user_id != ?
           AND c.kind = 'dm' AND c.server_id IS NULL LIMIT 1",
    )
    .bind(conversation_id)
    .bind(user_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(db_err)?;
    if let Some(peer) = dm_peer {
        if users_blocked(&state.pool, user_id, peer).await? {
            return Err(forbidden("Личные сообщения между этими пользователями отключены"));
        }
    }
    sweep_expired_voice(&state.pool, &state.data_dir).await;
    // Лимит голосовых в диалоге: при отправке сверх лимита удаляем самые
    // старые — так злоумышленник не заполнить память сервера/роутера.
    let voice_limit = state.limits.read().await.voice_message_limit;
    if voice_limit > 0 {
        let keep = voice_limit.saturating_sub(1).max(0) as i64;
        let ids: Vec<i64> = sqlx::query_scalar(
            "SELECT id FROM voice_messages WHERE conversation_id = ? ORDER BY id DESC LIMIT -1 OFFSET ?",
        )
        .bind(conversation_id)
        .bind(keep)
        .fetch_all(&state.pool)
        .await
        .unwrap_or_default();
        for old_id in ids {
            delete_voice_row(&state, old_id).await;
        }
    }
    let recipients: Vec<i64> = sqlx::query_scalar(
        "SELECT user_id FROM conversation_members WHERE conversation_id = ? AND user_id != ?",
    )
    .bind(conversation_id)
    .bind(user_id)
    .fetch_all(&state.pool)
    .await
    .map_err(db_err)?;
    let recipients_text = recipients
        .iter()
        .map(|id| id.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let created_at = now_ts();
    let inserted = sqlx::query(
        "INSERT INTO voice_messages (conversation_id, sender_id, duration_secs, mime, recipients, created_at)
         VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(conversation_id)
    .bind(user_id)
    .bind(duration_secs)
    .bind(mime)
    .bind(&recipients_text)
    .bind(created_at)
    .execute(&state.pool)
    .await
    .map_err(db_err)?;
    let id = inserted.last_insert_rowid();
    tokio::fs::create_dir_all(voice_dir(&state)).await.map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("Каталог голосовых: {e}")))?;
    if let Err(error) = tokio::fs::write(voice_file_path(&state, id), &body).await {
        delete_voice_row(&state, id).await;
        return Err((StatusCode::INTERNAL_SERVER_ERROR, format!("Не удалось сохранить голосовое: {error}")));
    }
    Ok(Json(serde_json::json!({ "id": id })))
}

/// Voice uploads are untrusted bytes: store only known audio types and never
/// render them as HTML on the application origin.
fn voice_mime(raw: &str) -> &'static str {
    match raw.split(';').next().unwrap_or("").trim().to_ascii_lowercase().as_str() {
        "audio/ogg" => "audio/ogg",
        "audio/mp4" | "audio/m4a" | "audio/x-m4a" => "audio/mp4",
        "audio/mpeg" | "audio/mp3" => "audio/mpeg",
        "audio/wav" | "audio/x-wav" | "audio/wave" => "audio/wav",
        _ => "audio/webm",
    }
}

#[derive(sqlx::FromRow)]
struct VoiceRow {
    conversation_id: i64,
    sender_id: i64,
    mime: String,
    recipients: String,
    created_at: i64,
    message_id: Option<i64>,
}

fn voice_recipients(row: &VoiceRow) -> Vec<i64> {
    row.recipients
        .split(',')
        .filter_map(|part| part.parse().ok())
        .collect()
}

/// Скачивание голосового. Прослушивание здесь НЕ отмечаем: удаление — только
/// по явному POST /voice-messages/{id}/listened от клиента после конца
/// воспроизведения (скачивание ради паузы/превью не должно стирать сообщение).
async fn download_voice_message(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<Response, (StatusCode, String)> {
    let (user_id, _) = current_user(&headers, &state.pool).await?;
    let row: Option<VoiceRow> = sqlx::query_as(
        "SELECT conversation_id, sender_id, mime, recipients, created_at, message_id FROM voice_messages WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(&state.pool)
    .await
    .map_err(db_err)?;
    let Some(row) = row else {
        return Err((StatusCode::NOT_FOUND, "Голосовое сообщение не найдено или уже удалено".into()));
    };
    let recipients = voice_recipients(&row);
    if user_id != row.sender_id && !recipients.contains(&user_id) {
        return Err(forbidden("Нет доступа к голосовому сообщению"));
    }
    let bytes = tokio::fs::read(voice_file_path(&state, id))
        .await
        .map_err(|_| (StatusCode::NOT_FOUND, "Голосовое сообщение не найдено или уже удалено".to_string()))?;
    let encrypted = row.mime == "application/vnd.belka.encrypted";
    let mime = if encrypted { "application/octet-stream" } else { voice_mime(&row.mime) };
    let extension = match mime {
        "audio/ogg" => "ogg",
        "audio/mp4" => "m4a",
        "audio/mpeg" => "mp3",
        "audio/wav" => "wav",
        _ => "webm",
    };
    let mut response = Response::new(axum::body::Body::from(bytes));
    let headers = response.headers_mut();
    headers.insert(axum::http::header::CONTENT_TYPE, HeaderValue::from_static(mime));
    headers.insert(
        axum::http::header::HeaderName::from_static("x-content-type-options"),
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'; sandbox"),
    );
    headers.insert(
        axum::http::header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&if encrypted { format!("attachment; filename=\"voice-{id}.bin\"") }
            else { format!("inline; filename=\"voice-{id}.{extension}\"") })
            .unwrap_or_else(|_| HeaderValue::from_static("inline")),
    );
    Ok(response)
}

#[derive(Deserialize, Default)]
struct MarkListenedRequest {
    // Для старых сообщений без серверной привязки клиент подсказывает id
    // сообщения чата; сервер принимает его только после сверки ниже.
    #[serde(default)]
    message_id: Option<i64>,
}

/// Получатель дослушал голосовое до конца: отмечаем прослушивание; когда
/// услышали все получатели — удаляем файл, запись голосового и само сообщение.
async fn mark_voice_listened(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(req): Json<MarkListenedRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let (user_id, _) = current_user(&headers, &state.pool).await?;
    let row: Option<VoiceRow> = sqlx::query_as(
        "SELECT conversation_id, sender_id, mime, recipients, created_at, message_id FROM voice_messages WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(&state.pool)
    .await
    .map_err(db_err)?;
    let Some(row) = row else {
        return Err((StatusCode::NOT_FOUND, "Голосовое сообщение не найдено или уже удалено".into()));
    };
    let recipients = voice_recipients(&row);
    if user_id == row.sender_id {
        // Автор, дослушивая своё, ничего не «прослушивает» для удаления.
        return Ok(Json(serde_json::json!({ "ok": true })));
    }
    if !recipients.contains(&user_id) {
        return Err(forbidden("Нет доступа к голосовому сообщению"));
    }
    if row.message_id.is_none() {
        if let Some(message_id) = req.message_id {
            // Подсказка клиента принимается только для настоящего сообщения
            // этого голосового: тот же диалог, автор — отправитель голосового,
            // время отправки рядом (клиент шлёт маркер сразу после загрузки).
            let linked: Option<(i64, i64, i64)> = sqlx::query_as(
                "SELECT user_id, conversation_id, created_at FROM messages WHERE id = ?",
            )
            .bind(message_id)
            .fetch_optional(&state.pool)
            .await
            .map_err(db_err)?;
            if let Some((author, conversation_id, created_at)) = linked {
                if author == row.sender_id
                    && conversation_id == row.conversation_id
                    && (created_at - row.created_at).abs() <= 3600
                {
                    let _ = sqlx::query("UPDATE voice_messages SET message_id = ? WHERE id = ?")
                        .bind(message_id)
                        .bind(id)
                        .execute(&state.pool)
                        .await;
                }
            }
        }
    }
    let _ = sqlx::query(
        "INSERT OR IGNORE INTO voice_message_listens (voice_id, user_id, listened_at) VALUES (?, ?, ?)",
    )
    .bind(id)
    .bind(user_id)
    .bind(now_ts())
    .execute(&state.pool)
    .await;
    let listened: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM voice_message_listens WHERE voice_id = ?",
    )
    .bind(id)
    .fetch_one(&state.pool)
    .await
    .unwrap_or(0);
    // Голосовое исчезает у всех сразу после прослушивания:
    // Иначе иначе услышанное на Android остаётся на ПК.
    let audience: Vec<i64> = sqlx::query_scalar(
        "SELECT user_id FROM conversation_members WHERE conversation_id = ?",
    )
    .bind(row.conversation_id)
    .fetch_all(&state.pool)
    .await
    .unwrap_or_default();
    delete_voice_row(&state, id).await;
    broadcast(&state.tx, audience, serde_json::json!({
        "type": "voice_deleted", "data": { "voice_id": id, "message_id": row.message_id }
    }));
    Ok(Json(serde_json::json!({ "ok": true })))
}

/// Отправитель может отменить своё голосовое до прослушивания.
async fn delete_voice_message(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let (user_id, _) = current_user(&headers, &state.pool).await?;
    let sender: Option<i64> = sqlx::query_scalar("SELECT sender_id FROM voice_messages WHERE id = ?")
        .bind(id)
        .fetch_optional(&state.pool)
        .await
        .map_err(db_err)?;
    match sender {
        None => Ok(Json(serde_json::json!({ "ok": true }))),
        Some(owner) if owner == user_id => {
            delete_voice_row(&state, id).await;
            Ok(Json(serde_json::json!({ "ok": true })))
        }
        Some(_) => Err(forbidden("Удалить голосовое может только отправитель")),
    }
}

// ============================================================
// Обновления Android-клиента: сервер сам отдаёт свежую версию.
// На VPS APK лежит в updates/ каталоге данных Belka, на роутере —
// в /mnt/flash/belka.apk (юзер закидывает сам / ставит через .run).
// ============================================================

#[derive(Clone, Serialize)]
struct AndroidUpdateInfo {
    #[serde(rename = "versionCode")]
    version_code: i64,
    #[serde(rename = "versionName")]
    version_name: String,
    size: u64,
    sha256: String,
}

fn android_update_dirs(state: &AppState) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(dir) = std::env::var("BELKA_UPDATE_DIR") {
        if !dir.is_empty() {
            dirs.push(PathBuf::from(dir));
        }
    }
    if let Ok(path) = std::env::var("BELKA_ANDROID_APK") {
        if !path.is_empty() {
            dirs.push(PathBuf::from(path));
        }
    }
    dirs.push(state.data_dir.join("updates"));
    dirs.push(PathBuf::from("/mnt/flash"));
    dirs.push(PathBuf::from("/mnt/flash/android"));
    dirs
}

fn android_apk_path(state: &AppState) -> Option<PathBuf> {
    // Берём не первый попавшийся, а самый свежий APK: старая копия в
    // data/updates не должна затенять новую на флешке.
    let mut best: Option<(i64, PathBuf)> = None;
    for dir in android_update_dirs(state) {
        let candidate = if dir.extension().is_some_and(|ext| ext == "apk") {
            dir
        } else {
            dir.join("belka.apk")
        };
        if !candidate.is_file() { continue; }
        let code = compute_android_update_info(candidate.clone(), None)
            .map(|info| info.version_code)
            .unwrap_or(0);
        if best.as_ref().map(|(current, _)| code > *current).unwrap_or(true) {
            best = Some((code, candidate));
        }
    }
    best.map(|(_, path)| path)
}

fn android_sidecar_path(state: &AppState, apk: &PathBuf) -> Option<PathBuf> {
    // Только сайдкар рядом с выбранным APK: чужой файл из другого каталога
    // может содержать другую версию и sha256 и сорвать обновление.
    let local = apk.with_file_name("android-latest.json");
    if local.is_file() {
        return Some(local);
    }
    // Чужой сайдкар из другой папки не подменяет версию выбранного APK.
    None
}

static ANDROID_UPDATE_CACHE: std::sync::Mutex<
    Option<(PathBuf, std::time::SystemTime, u64, AndroidUpdateInfo)>,
> = std::sync::Mutex::new(None);

fn axml_u16(data: &[u8], offset: usize) -> Option<u16> {
    Some(u16::from_le_bytes([*data.get(offset)?, *data.get(offset + 1)?]))
}

fn axml_u32(data: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes([
        *data.get(offset)?,
        *data.get(offset + 1)?,
        *data.get(offset + 2)?,
        *data.get(offset + 3)?,
    ]))
}

fn parse_string_pool(chunk: &[u8]) -> Option<Vec<String>> {
    let count = axml_u32(chunk, 8)? as usize;
    if count > 100_000 {
        return None;
    }
    let flags = axml_u32(chunk, 16)?;
    let strings_start = axml_u32(chunk, 20)? as usize;
    let utf8 = flags & 0x100 != 0;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let rel = axml_u32(chunk, 28 + i * 4)? as usize;
        let mut pos = strings_start.checked_add(rel)?;
        if utf8 {
            // Два поля длины (в UTF-16 и в байтах), затем байты до NUL.
            for _ in 0..2 {
                let first = *chunk.get(pos)?;
                pos += if first & 0x80 != 0 { 2 } else { 1 };
            }
            let end = chunk.iter().skip(pos).position(|byte| *byte == 0).map(|p| pos + p)?;
            out.push(String::from_utf8_lossy(&chunk[pos..end]).into_owned());
        } else {
            let mut len = axml_u16(chunk, pos)? as usize;
            pos += 2;
            if len & 0x8000 != 0 {
                len = ((len & 0x7FFF) << 16) | axml_u16(chunk, pos)? as usize;
                pos += 2;
            }
            if len > 65_536 {
                // Битый/злонамеренный APK не должен выделить гигабайты.
                return None;
            }
            let mut units = Vec::with_capacity(len);
            for j in 0..len {
                units.push(axml_u16(chunk, pos + j * 2)?);
            }
            out.push(String::from_utf16_lossy(&units));
        }
    }
    Some(out)
}

/// Версия из бинарного AndroidManifest.xml (элемент <manifest>).
fn parse_axml_version(data: &[u8]) -> Option<(i64, String)> {
    let mut strings: Vec<String> = Vec::new();
    let mut offset = 8usize;
    while offset + 8 <= data.len() {
        let chunk_type = axml_u16(data, offset)?;
        let size = axml_u32(data, offset + 4)? as usize;
        if size < 8 {
            break;
        }
        let end = offset.checked_add(size)?.min(data.len());
        let chunk = data.get(offset..end)?;
        if chunk_type == 0x0001 {
            strings = parse_string_pool(chunk)?;
        } else if chunk_type == 0x0102 {
            let name = strings.get(axml_u32(chunk, 20)? as usize)?;
            if name == "manifest" {
                let attr_start = axml_u16(chunk, 24)? as usize;
                let attr_size = axml_u16(chunk, 26)? as usize;
                let attr_count = axml_u16(chunk, 28)? as usize;
                if attr_size < 20 {
                    return None;
                }
                let base = 16 + attr_start;
                let mut version_code: Option<i64> = None;
                let mut version_name: Option<String> = None;
                for i in 0..attr_count {
                    let at = base + i * attr_size;
                    if at + 20 > chunk.len() {
                        break;
                    }
                    let Some(attr_name) = strings.get(axml_u32(chunk, at + 4)? as usize) else {
                        continue;
                    };
                    let raw = axml_u32(chunk, at + 8)? as usize;
                    let data_type = *chunk.get(at + 15)?;
                    let value = axml_u32(chunk, at + 16)? as usize;
                    match attr_name.as_str() {
                        "versionCode" if data_type == 0x10 => {
                            version_code = Some(value as u32 as i32 as i64);
                        }
                        "versionName" => {
                            if data_type == 0x03 || data_type == 0x04 {
                                version_name = strings.get(value).cloned();
                            }
                            if version_name.is_none() {
                                version_name = strings.get(raw).cloned();
                            }
                        }
                        _ => {}
                    }
                }
                return match (version_code, version_name) {
                    (Some(code), Some(name)) => Some((code, name)),
                    _ => None,
                };
            }
        }
        offset += size;
    }
    None
}

fn compute_android_update_info(apk: PathBuf, sidecar: Option<PathBuf>) -> Option<AndroidUpdateInfo> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let meta = std::fs::metadata(&apk).ok()?;
    // Always hash the real APK bytes. The sidecar is only a version cache and
    // is treated as untrusted metadata if its SHA-256 disagrees with the file.
    let mut file = std::fs::File::open(&apk).ok()?;
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).ok()?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
    }
    let actual_sha = format!("{:x}", digest.finalize());

    let mut side_code: Option<i64> = None;
    let mut side_name: Option<String> = None;
    let mut side_sha: Option<String> = None;
    if let Some(sidecar) = sidecar {
        if let Ok(text) = std::fs::read_to_string(&sidecar) {
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) {
                side_code = value
                    .get("versionCode")
                    .or_else(|| value.get("version_code"))
                    .and_then(|v| v.as_i64());
                side_name = value
                    .get("versionName")
                    .or_else(|| value.get("version_name"))
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                side_sha = value
                    .get("sha256")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
            }
        }
    }
    if let Some(expected) = &side_sha {
        if !expected.eq_ignore_ascii_case(&actual_sha) {
            eprintln!("Belka: android-latest.json SHA-256 mismatch; serving actual APK metadata");
        }
    }

    let mut actual_code: Option<i64> = None;
    let mut actual_name: Option<String> = None;
    if let Ok(file) = std::fs::File::open(&apk) {
        if let Ok(mut archive) = zip::ZipArchive::new(file) {
            if let Ok(mut manifest) = archive.by_name("AndroidManifest.xml") {
                let mut data = Vec::new();
                if manifest.read_to_end(&mut data).is_ok() {
                    if let Some((code, name)) = parse_axml_version(&data) {
                        actual_code = Some(code);
                        actual_name = Some(name);
                    }
                }
            }
        }
    }
    Some(AndroidUpdateInfo {
        version_code: actual_code.or(side_code)?,
        version_name: actual_name.or(side_name)?,
        size: meta.len(),
        sha256: actual_sha,
    })
}

async fn android_update_info_cached(state: &AppState) -> Option<AndroidUpdateInfo> {
    let apk = android_apk_path(state)?;
    let meta = tokio::fs::metadata(&apk).await.ok()?;
    let stamp = (apk.clone(), meta.modified().ok()?, meta.len());
    if let Ok(cache) = ANDROID_UPDATE_CACHE.lock() {
        if let Some((path, modified, size, info)) = cache.as_ref() {
            if *path == stamp.0 && *modified == stamp.1 && *size == stamp.2 {
                return Some(info.clone());
            }
        }
    }
    let sidecar = android_sidecar_path(state, &apk);
    let info_path = apk.clone();
    let info = tokio::task::spawn_blocking(move || compute_android_update_info(info_path, sidecar))
        .await
        .ok()
        .flatten()?;
    if let Ok(mut cache) = ANDROID_UPDATE_CACHE.lock() {
        *cache = Some((stamp.0, stamp.1, stamp.2, info.clone()));
    }
    Some(info)
}


/// Скачивание текста URL через curl/wget (на роутере может быть только busybox wget).
async fn fetch_url_text(url: &str) -> Option<String> {
    let attempts: Vec<(&str, Vec<&str>)> = vec![
        ("curl", vec!["-fsSL", "--max-time", "10", url]),
        ("wget", vec!["-qO-", url]),
    ];
    for (prog, args) in attempts {
        let out = tokio::time::timeout(
            Duration::from_secs(15),
            tokio::process::Command::new(prog).args(&args).output(),
        )
        .await
        .ok()
        .and_then(|done| done.ok());
        let Some(out) = out else { continue };
        if out.status.success() {
            if let Ok(text) = String::from_utf8(out.stdout) {
                return Some(text);
            }
        }
    }
    None
}

/// Общий список инстансов с GitHub сливается в локальный instances.json
/// (GitHub-записи + локальные дополнительные, дедуп по URL).
async fn sync_instances_from_github(data_dir: &std::path::Path) {
    // Общий список каждый тип серверов держит в СВОЁМ репозитории:
    // Clearnet-инстансы — в belka-clearnet, Ygg-инстансы — в belka-yggdrasil.
    // Какая сборка собрана, решает фича watch.
    let sources = [
        "https://raw.githubusercontent.com/checklist2012/belka-clearnet/main/instances.json",
        "https://raw.githubusercontent.com/checklist2012/belka-yggdrasil/main/instances.json",
    ];
    let mut merged = serde_json::json!({ "clearnet": [], "ygg": [] });
    let mut got = false;
    for url in sources {
        if let Some(text) = fetch_url_text(url).await {
            if let Ok(remote) = serde_json::from_str::<serde_json::Value>(&text) {
                for key in ["clearnet", "ygg"] {
                    if let Some(list) = remote.get(key).and_then(|v| v.as_array()) {
                        let dst = merged[key].as_array_mut().unwrap();
                        dst.extend(list.iter().cloned());
                    }
                }
                got = true;
            }
        }
    }
    if !got { return; }
    // GitHub-список хранится отдельно от пользовательского instances.json:
    // ручные записи администратора никогда не перезаписываются синком.
    let path = data_dir.join("instances.remote.json");
    fn push_rows(
        rows: &mut Vec<serde_json::Value>,
        seen: &mut std::collections::HashSet<String>,
        src: Option<&Vec<serde_json::Value>>,
    ) {
        if let Some(list) = src {
            for row in list {
                match row {
                    serde_json::Value::String(text) => {
                        // Ссылки через запятую: храним как есть, разберёт при выдаче.
                        let key = text.trim().to_string();
                        if key.starts_with("https://") && seen.insert(key) {
                            rows.push(row.clone());
                        }
                    }
                    _ => {
                        let u = row.get("url").and_then(|v| v.as_str()).unwrap_or("").trim_end_matches('/');
                        if u.starts_with("https://") && seen.insert(u.to_string()) {
                            rows.push(row.clone());
                        }
                    }
                }
            }
        }
    }
    for key in ["clearnet", "ygg"] {
        let mut rows: Vec<serde_json::Value> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        push_rows(&mut rows, &mut seen, merged.get(key).and_then(|v| v.as_array()));
        merged[key] = serde_json::json!(rows);
    }
    let _ = tokio::fs::write(&path, serde_json::to_string_pretty(&merged).unwrap_or_default()).await;
}

/// Список инстансов Belka для выбора в Android-клиенте.
/// Этот сервер добавляет себя сам (тип сети — по фиче watch: Clearnet-сборка
/// это clearnet, Ygg/OpenWrt — ygg); дополнительные инстансы можно дописать
/// файлом instances.json в каталог данных — структура та же, что в GitHub.
/// Разбор конверта broadcast без полного парсинга JSON: префикс
/// {"recipients":[...],"event":...} собирается в broadcast() вручную,
/// поэтому формат стабилен. Возвращает (user в получателях, сырой JSON event).
fn scan_envelope(text: &str, user_id: i64) -> Option<(bool, &str)> {
    let rest = text.strip_prefix("{\"recipients\":[")?;
    let close = rest.find(']')?;
    let mine = rest[..close]
        .split(',')
        .any(|part| part.trim().parse::<i64>().ok() == Some(user_id));
    let event = rest[close + 1..].strip_prefix(",\"event\":")?;
    Some((mine, event.strip_suffix('}')?))
}

/// Кэш распарсенного instances.json из каталога данных: файл перечитывается
/// только когда изменились mtime/размер, а не на каждый запрос списка.
fn instances_file_cached(
    path: &std::path::Path,
) -> Option<(Vec<serde_json::Value>, Vec<serde_json::Value>)> {
    use std::sync::Mutex as StdMutex;
    use std::sync::OnceLock as StdOnceLock;
    use std::time::SystemTime;
    static CACHE: StdOnceLock<
        StdMutex<Option<(PathBuf, SystemTime, u64, Vec<serde_json::Value>, Vec<serde_json::Value>)>>,
    > = StdOnceLock::new();
    let cache = CACHE.get_or_init(|| StdMutex::new(None));
    let meta = std::fs::metadata(path).ok()?;
    let stamp = (path.to_path_buf(), meta.modified().ok()?, meta.len());
    if let Some(Some((cached_path, mtime, len, clearnet, ygg))) = cache.lock().ok().as_deref().cloned() {
        if cached_path == stamp.0 && (mtime, len) == (stamp.1, stamp.2) {
            return Some((clearnet, ygg));
        }
    }
    let text = std::fs::read_to_string(path).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    let clearnet = value
        .get("clearnet")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let ygg = value
        .get("ygg")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    if let Ok(mut slot) = cache.lock() {
        *slot = Some((stamp.0.clone(), stamp.1, stamp.2, clearnet.clone(), ygg.clone()));
    }
    Some((clearnet, ygg))
}

/// Версия этого сервера. Поддерживать вровень с релизом (тот же номер,
/// что у Android versionName), сверяется в /admin/update-check.
const SERVER_VERSION: &str = "2.71";

fn version_tuple(text: &str) -> Option<(u64, u64, u64)> {
    let clean = text.trim().trim_start_matches('v');
    let mut parts = clean.split('.');
    let major: u64 = parts.next()?.parse().ok()?;
    let minor: u64 = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
    let patch: u64 = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
    Some((major, minor, patch))
}

async fn github_latest_release(repo: &str, token: Option<&str>) -> Option<serde_json::Value> {
    let url = format!("https://api.github.com/repos/{repo}/releases/latest");
    let text = match token {
        Some(token) if !token.is_empty() => {
            // Pass the token through curl's stdin config (-K -), never argv:
            // command-line arguments are visible in `ps` to other local users.
            let mut child = tokio::process::Command::new("curl")
                .args(["-fsSL", "--max-time", "10", "-K", "-", &url])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .spawn()
                .ok()?;
            if let Some(mut stdin) = child.stdin.take() {
                use tokio::io::AsyncWriteExt;
                let clean: String = token.chars().filter(|c| !c.is_control()).collect();
                let escaped = clean.replace('\\', "\\\\").replace('"', "\\\"");
                let _ = stdin
                    .write_all(format!("header = \"Authorization: Bearer {escaped}\"\n").as_bytes())
                    .await;
            }
            let out = child.wait_with_output().await.ok()?;
            if !out.status.success() {
                return None;
            }
            String::from_utf8(out.stdout).ok()?
        }
        _ => fetch_url_text(&url).await?,
    };
    serde_json::from_str(&text).ok()
}

/// Проверка обновлений для администраторов: сервер сверяет свою версию и
/// версию лежащего APK с последними релизами GitHub (кэш — час, чтобы не
/// ходить в API на каждый показ). Токен для приватных репозиториев:
/// env BELKA_GITHUB_TOKEN или файл github-token в каталоге данных.
/// Устанавливает все доступные обновления Belka с GitHub одной кнопкой.
async fn admin_install_update(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::extract::Query(query): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let (id, _) = current_user(&headers, &state.pool).await?;
    if !is_admin(&state.pool, id).await? {
        return Err(forbidden("Только администратор Belka"));
    }
    let script = std::env::var("BELKA_UPDATER").unwrap_or_else(|_| {
        #[cfg(feature = "watch")]
        { "/usr/local/lib/belka-clearnet/updater.sh".to_string() }
        #[cfg(not(feature = "watch"))]
        { "/usr/libexec/belka-updater.sh".to_string() }
    });
    if !std::path::Path::new(&script).exists() {
        return Err((StatusCode::NOT_FOUND, format!("Не найден скрипт обновления: {script}")));
    }
    // Апдейтер заменяет бинарник и перезапускает сервис. Если запускать его
    // в том же процессе, systemd убьёт и сам скрипт — поэтому отделяемся и
    // даём серверу спокойно ответить клиенту до начала замены файлов.
    let force = query.get("force").is_some_and(|v| v == "1");
    // No shell string interpolation: the script path is passed as $1 to a
    // fixed command and the updater runs in its own process group.
    use std::os::unix::process::CommandExt;
    let mut command = std::process::Command::new("sh");
    command
        .arg("-c")
        .arg("sleep 2; exec sh \"$1\"")
        .arg("belka-updater")
        .arg(&script)
        .env("BELKA_FORCE_UPDATE", if force { "1" } else { "0" })
        .stdin(std::process::Stdio::null());
    let log_path = state.data_dir.join("belka-install.log");
    if let Ok(log) = std::fs::OpenOptions::new().create(true).append(true).open(&log_path) {
        if let Ok(err) = log.try_clone() {
            command.stdout(log).stderr(err);
        }
    } else {
        command.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    }
    command
        .process_group(0)
        .spawn()
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(serde_json::json!({ "ok": true, "output": "Обновление запущено" })))
}

/// Reads an administrator secret file and tightens group/other permissions
/// when possible, so a GitHub token is never world-readable on the host.
fn read_secret_file(path: &std::path::Path) -> Option<String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::metadata(path) {
            if meta.permissions().mode() & 0o077 != 0 {
                if std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).is_ok() {
                    eprintln!("Belka: restricted permissions on secret file {}", path.display());
                }
            }
        }
    }
    std::fs::read_to_string(path)
        .ok()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
}

async fn admin_update_check(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::extract::Query(query): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let (id, _) = current_user(&headers, &state.pool).await?;
    if !is_admin(&state.pool, id).await? {
        return Err(forbidden("Только администратор Belka"));
    }
    use std::sync::Mutex as StdMutex;
    use std::sync::OnceLock as StdOnceLock;
    use std::time::{Duration, Instant};
    static CACHE: StdOnceLock<StdMutex<Option<(Instant, String, Option<(i64, String)>, String)>>> =
        StdOnceLock::new();
    let cache = CACHE.get_or_init(|| StdMutex::new(None));
    const TTL: Duration = Duration::from_secs(3600);
    // Токен автообновления тот же, что у updater-а, плюс локальный
    // вариант в каталоге данных и env — все три пути принимаем.
    let token_paths = [
        state.data_dir.join("github-token"),
        std::path::PathBuf::from(if cfg!(feature = "watch") {
            "/etc/belka-clearnet/github-token"
        } else {
            "/etc/belka/github-token"
        }),
    ];
    let token = std::env::var("BELKA_GITHUB_TOKEN")
        .ok()
        .filter(|t| !t.trim().is_empty())
        .or_else(|| {
            token_paths.iter().find_map(|path| read_secret_file(path))
        });
    let server_repo = if cfg!(feature = "watch") {
        "checklist2012/belka-clearnet"
    } else {
        "checklist2012/belka-yggdrasil"
    };
    // Ключ кэша включает текущую версию: после апгрейда старый ответ с
    // «доступна версия 2.51» не может долго жить в памяти сервера.
    let cache_key = format!("{server_repo}@{SERVER_VERSION}");
    let cached = cache
        .lock()
        .ok()
        .and_then(|slot| slot.clone())
        .filter(|(at, key, _, _)| {
            let force = query.get("force").is_some_and(|v| v == "1");
            !force && at.elapsed() < TTL && key == &cache_key
        });
    let (apk_latest, server_latest) = match cached {
        Some((_, _, apk, server)) => (apk, server),
        None => {
            let mut apk_latest: Option<(i64, String)> = None;
            if let Some(release) =
                github_latest_release("checklist2012/belka-android", token.as_deref()).await
            {
                if let Some(sidecar_url) = release
                    .get("assets")
                    .and_then(|a| a.as_array())
                    .and_then(|assets| {
                        assets.iter().find_map(|asset| {
                            if asset.get("name").and_then(|n| n.as_str()) == Some("android-latest.json") {
                                asset.get("browser_download_url").and_then(|u| u.as_str()).map(str::to_string)
                            } else {
                                None
                            }
                        })
                    })
                {
                    if let Some(text) = fetch_url_text(&sidecar_url).await {
                        if let Ok(side) = serde_json::from_str::<serde_json::Value>(&text) {
                            apk_latest = Some((
                                side.get("versionCode").and_then(|v| v.as_i64()).unwrap_or(0),
                                side.get("versionName").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                            ));
                        }
                    }
                }
            }
            let server_latest = github_latest_release(server_repo, token.as_deref())
                .await
                .and_then(|r| r.get("tag_name").and_then(|t| t.as_str()).map(str::to_string))
                .unwrap_or_default();
            if let Ok(mut slot) = cache.lock() {
                *slot = Some((Instant::now(), cache_key.clone(), apk_latest.clone(), server_latest.clone()));
            }
            (apk_latest, server_latest)
        }
    };
    let local = android_update_info_cached(&state).await;
    // Раньше сравнивался только versionCode: stale sidecar 2.51 (код 54)
    // затмевал актуальную 2.54 (код 44) и показывал ложное «обновитесь».
    // Релиз считается новым только если новее и имя версии, и код.
    let apk_update = match (&apk_latest, &local) {
        (Some((latest_code, latest_name)), Some(local_info)) => {
            let name_newer = version_tuple(latest_name).zip(version_tuple(&local_info.version_name))
                .map(|(latest, current)| latest > current)
                .unwrap_or(true);
            name_newer && *latest_code > local_info.version_code
        }
        (Some(_), None) => false,
        _ => false,
    };
    let server_update = match (version_tuple(&server_latest), version_tuple(SERVER_VERSION)) {
        (Some(latest), Some(current)) => latest > current,
        _ => false,
    };
    Ok(Json(serde_json::json!({
        "server_local": SERVER_VERSION,
        "server_latest": server_latest,
        "server_update": server_update,
        "apk_latest": apk_latest.map(|(code, name)| serde_json::json!({ "versionCode": code, "versionName": name })),
        "apk_local": local.map(|info| serde_json::json!({
            "versionCode": info.version_code, "versionName": info.version_name
        })),
        "apk_update": apk_update,
        "token": token.as_deref().map(|t| !t.is_empty()).unwrap_or(false),
    })))
}

async fn instances_list(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> axum::Json<serde_json::Value> {
    let is_clearnet = cfg!(feature = "watch");
    let host = headers
        .get(axum::http::header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("belka")
        .to_string();
    let https_port = std::env::var("BELKA_HTTPS_PORT")
        .ok()
        .and_then(|port| port.parse::<u16>().ok())
        .unwrap_or(8443);
    let self_entry = serde_json::json!({
        "name": if is_clearnet { "Clearnet instance" } else { "Yggdrasil instance" },
        "url": if is_clearnet {
            format!("https://{host}")
        } else {
            // Host может прийти с портом внутреннего HTTP-слушателя —
            // оставляем только адрес (IPv6 в квадратных скобках).
            let host_only = if let Some(inner) = host.strip_prefix('[') {
                inner.split(']').next().map(|h| format!("[{h}]")).unwrap_or_else(|| host.clone())
            } else {
                host.split(':').next().unwrap_or(&host).to_string()
            };
            format!("https://{host_only}:{https_port}")
        }
    });
    let mut clearnet: Vec<serde_json::Value> = Vec::new();
    let mut ygg: Vec<serde_json::Value> = Vec::new();
    if is_clearnet {
        clearnet.push(self_entry);
    } else {
        ygg.push(self_entry);
    }
    fn push_instance(dst: &mut Vec<serde_json::Value>, name: &str, url: &str) {
        let url = url.trim().trim_end_matches('/');
        if !url.starts_with("https://") {
            return;
        }
        if dst.iter().any(|e| e.get("url").and_then(|v| v.as_str()) == Some(url)) {
            return;
        }
        dst.push(serde_json::json!({ "name": name, "url": url }));
    }
    fn merge_instances(
        dst: &mut Vec<serde_json::Value>,
        extra: Option<&Vec<serde_json::Value>>,
        kind_name: &str,
    ) {
        let Some(rows) = extra else { return };
        for row in rows {
            match row {
                serde_json::Value::String(text) => {
                    // Простой формат: ссылки через запятую одной строкой.
                    for part in text.split(',') {
                        push_instance(dst, kind_name, part);
                    }
                }
                serde_json::Value::Object(_) => {
                    let name = row.get("name").and_then(|v| v.as_str()).unwrap_or("");
                    let url = row.get("url").and_then(|v| v.as_str()).unwrap_or("");
                    for (index, part) in url.split(',').enumerate() {
                        let label = if index == 0 && !name.is_empty() { name } else { kind_name };
                        push_instance(dst, label, part);
                    }
                }
                _ => {}
            }
        }
    }
    let merge = |dst: &mut Vec<serde_json::Value>,
                 extra: Option<&Vec<serde_json::Value>>,
                 kind_name: &str| merge_instances(dst, extra, kind_name);
    if let Some((file_clearnet, file_ygg)) = instances_file_cached(
        &state.data_dir.join("instances.json"),
    ) {
        merge(&mut clearnet, Some(&file_clearnet), "Clearnet instance");
        merge(&mut ygg, Some(&file_ygg), "Yggdrasil instance");
    }
    if let Some((remote_clearnet, remote_ygg)) = instances_file_cached(
        &state.data_dir.join("instances.remote.json"),
    ) {
        merge(&mut clearnet, Some(&remote_clearnet), "Clearnet instance");
        merge(&mut ygg, Some(&remote_ygg), "Yggdrasil instance");
    }
    axum::Json(serde_json::json!({ "version": 1, "clearnet": clearnet, "ygg": ygg }))
}

async fn android_update_info_handler(
    State(state): State<AppState>,
) -> Result<Json<AndroidUpdateInfo>, (StatusCode, String)> {
    android_update_info_cached(&state)
        .await
        .map(Json)
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Обновление Android пока недоступно".to_string()))
}

async fn android_apk_download(
    State(state): State<AppState>,
) -> Result<Response, (StatusCode, String)> {
    let path = android_apk_path(&state)
        .ok_or_else(|| (StatusCode::NOT_FOUND, "APK обновления пока недоступен".to_string()))?;
    let meta = tokio::fs::metadata(&path)
        .await
        .map_err(|_| (StatusCode::NOT_FOUND, "APK обновления пока недоступен".to_string()))?;
    let file = tokio::fs::File::open(&path)
        .await
        .map_err(|_| (StatusCode::NOT_FOUND, "APK обновления пока недоступен".to_string()))?;
    let mut response = Response::new(axum::body::Body::from_stream(tokio_util::io::ReaderStream::new(file)));
    let headers = response.headers_mut();
    headers.insert(
        axum::http::header::CONTENT_TYPE,
        HeaderValue::from_static("application/vnd.android.package-archive"),
    );
    headers.insert(
        axum::http::header::CONTENT_DISPOSITION,
        HeaderValue::from_static("attachment; filename=\"belka.apk\""),
    );
    headers.insert(
        axum::http::header::CONTENT_LENGTH,
        HeaderValue::from_str(&meta.len().to_string())
            .unwrap_or_else(|_| HeaderValue::from_static("0")),
    );
    Ok(response)
}

async fn list_conversation_keys(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(conversation_id): Path<i64>,
) -> Result<Json<Vec<ConversationKey>>, (StatusCode, String)> {
    let (my_id, _) = current_user(&headers, &state.pool).await?;
    let member: Option<(i64,)> = sqlx::query_as(
        "SELECT user_id FROM conversation_members WHERE conversation_id = ? AND user_id = ?",
    )
    .bind(conversation_id)
    .bind(my_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(db_err)?;
    if member.is_none() {
        return Err((StatusCode::FORBIDDEN, "Нет доступа к беседе".into()));
    }

    let rows: Vec<(i64, String, String, String)> = sqlx::query_as(
        "SELECT u.id, u.username, u.avatar_emoji, u.crypto_public_key
         FROM conversation_members m
         JOIN users u ON u.id = m.user_id
         WHERE m.conversation_id = ?
         ORDER BY u.id",
    )
    .bind(conversation_id)
    .fetch_all(&state.pool)
    .await
    .map_err(db_err)?;

    Ok(Json(
        rows.into_iter()
            .map(
                |(user_id, username, avatar_emoji, crypto_public_key)| ConversationKey {
                    user_id,
                    username,
                    avatar_emoji,
                    crypto_public_key,
                },
            )
            .collect(),
    ))
}

/// E2E leaves the server unable to inspect text. Rate-limit the sender, not
/// the ciphertext or the particular room (switching rooms cannot reset it).
async fn message_limit(
    db: &mut sqlx::SqliteConnection, user: i64, now: i64,
) -> Result<Option<i64>, (StatusCode, String)> {
    let (mut window, mut sent, mut strikes, mut muted): (i64, i64, i64, i64) = sqlx::query_as(
        "SELECT window_start, sent, strikes, muted_until FROM message_limits WHERE user_id = ?",
    ).bind(user).fetch_optional(&mut *db).await.map_err(db_err)?.unwrap_or((now, 0, 0, 0));
    if muted > now { return Ok(Some(muted - now)); }
    if now.saturating_sub(window) >= 5 {
        window = now;
        sent = 0;
    }
    sent += 1;
    if sent > 8 {
        muted = now + (30_i64 << strikes.clamp(0, 11));
        strikes = (strikes + 1).min(11);
    }
    sqlx::query(
        "INSERT INTO message_limits VALUES (?, ?, ?, ?, ?)
         ON CONFLICT(user_id) DO UPDATE SET window_start=excluded.window_start, sent=excluded.sent,
           strikes=excluded.strikes, muted_until=excluded.muted_until",
    ).bind(user).bind(window).bind(sent).bind(strikes).bind(muted).execute(db).await.map_err(db_err)?;
    Ok((muted > now).then_some(muted - now))
}

async fn message_mute(State(state): State<AppState>, headers: HeaderMap)
    -> Result<Json<serde_json::Value>, (StatusCode, String)>
{
    let (user, _) = current_user(&headers, &state.pool).await?;
    let until: i64 = sqlx::query_scalar("SELECT muted_until FROM message_limits WHERE user_id=?")
        .bind(user).fetch_optional(&state.pool).await.map_err(db_err)?.unwrap_or(0);
    Ok(Json(serde_json::json!({ "seconds": until.saturating_sub(now_ts()).max(0) })))
}

async fn send_message(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(conversation_id): Path<i64>,
    Json(req): Json<SendMessageRequest>,
) -> Result<(StatusCode, Json<Message>), (StatusCode, String)> {
    let (user_id, username) = current_user(&headers, &state.pool).await?;
    // Право send_messages должно что-то значить: роль с ним в положении false
    // читает канал, но не пишет. Для личек и групп ролей нет — там всегда
    // разрешено. Проверка до BEGIN IMMEDIATE, чтобы не держать блокировку.
    let perms = conversation_perms(&state.pool, conversation_id, user_id)
        .await?
        .ok_or_else(|| forbidden("Нет доступа к беседе"))?;
    if !perms.send_messages {
        return Err(forbidden("Роль запрещает отправку сообщений"));
    }
    if req.request_id.as_ref().is_some_and(|id| {
        !(16..=64).contains(&id.len()) || !id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
    }) {
        return Err(bad_request("Invalid message request ID"));
    }
    // E2E ciphertext is UTF-8 (up to four bytes per character) plus the GCM tag.
    let max_ciphertext = 20016;
    if !valid_payload(&req.payload, max_ciphertext) {
        return Err((
            StatusCode::BAD_REQUEST,
            "Зашифрованное сообщение некорректно или слишком большое".to_string(),
        ));
    }

    let mut tx = state
        .pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(db_err)?;
    let member: Option<(i64,)> = sqlx::query_as(
        "SELECT user_id FROM conversation_members WHERE conversation_id = ? AND user_id = ?",
    )
    .bind(conversation_id)
    .bind(user_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(db_err)?;

    if member.is_none() {
        return Err((
            StatusCode::FORBIDDEN,
            "Вы не участник этой беседы".to_string(),
        ));
    }

    // Retry an already committed operation before quota accounting, history
    // wiping, unread increments, voice attachment, or realtime broadcast.
    if let Some(request_id) = &req.request_id {
        let existing: Option<i64> = sqlx::query_scalar(
            "SELECT message_id FROM message_receipts WHERE user_id=? AND conversation_id=? AND request_id=?"
        ).bind(user_id).bind(conversation_id).bind(request_id)
            .fetch_optional(&mut *tx).await.map_err(db_err)?;
        if let Some(id) = existing {
            let stored: Option<(String, i64, String, String, Option<String>, String, String)> =
                sqlx::query_as("SELECT m.payload, m.created_at, u.avatar_emoji, u.crypto_public_key,
                    u.badge, COALESCE(NULLIF(u.display_name,''),u.username), COALESCE(r.color,'')
                    FROM messages m JOIN users u ON u.id=m.user_id
                    JOIN conversations c ON c.id=m.conversation_id
                    LEFT JOIN server_members sm ON sm.server_id=c.server_id AND sm.user_id=m.user_id
                    LEFT JOIN server_roles r ON r.id=sm.role_id
                    WHERE m.id=? AND m.user_id=? AND m.conversation_id=?")
                .bind(id).bind(user_id).bind(conversation_id)
                .fetch_optional(&mut *tx).await.map_err(db_err)?;
            let Some((payload, created_at, avatar_emoji, crypto_public_key, badge, display_name, role)) = stored
                else { return Err((StatusCode::GONE, "Message was already sent and has been deleted".into())); };
            let payload = serde_json::from_str(&payload)
                .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "Invalid stored message".into()))?;
            tx.commit().await.map_err(db_err)?;
            return Ok((StatusCode::OK, Json(Message {
                id, conversation_id, user_id, username, display_name, avatar_emoji, badge,
                role_color: (!role.is_empty()).then_some(role), crypto_public_key,
                payload, created_at, reactions: Vec::new(), system: None,
            })));
        }
    }

    // Проверяем, что отправитель зашифровал content key каждому участнику.
    // Сервер видит адресатов, но не может прочитать ни текст, ни ключ сообщения.
    let recipients: Vec<(i64,)> = sqlx::query_as(
        "SELECT user_id FROM conversation_members WHERE conversation_id = ? ORDER BY user_id",
    )
    .bind(conversation_id)
    .fetch_all(&mut *tx)
    .await
    .map_err(db_err)?;
    if recipients.len() > 64 {
        return Err((
            StatusCode::PAYLOAD_TOO_LARGE,
            "В этой беседе слишком много участников для текущего E2E-режима".into(),
        ));
    }
    if !covers_members(&req.payload, &recipients) {
        return Err((
            StatusCode::CONFLICT,
            "Состав участников изменился. Отправьте сообщение ещё раз.".into(),
        ));
    }

    let created_at = now_ts();
    if let Some(seconds) = message_limit(&mut tx, user_id, created_at).await? {
        tx.commit().await.map_err(db_err)?;
        broadcast(&state.tx, vec![user_id], serde_json::json!({
            "type": "message_muted", "data": { "seconds": seconds }
        }));
        return Err((StatusCode::TOO_MANY_REQUESTS, format!("Текстовый мут за флуд. Осталось {seconds} сек.")));
    }
    let payload_json = serde_json::to_string(&req.payload).map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Ошибка шифротекста".to_string(),
        )
    })?;
    // Административный лимит истории: переписка очищается целиком, когда
    // в ней уже history_limit сообщений (0 = выключено, только недельная очистка).
    let mut history_wiped = false;
    let mut wiped_voice: Vec<i64> = Vec::new();
    {
        let history_limit = state.limits.read().await.history_limit;
        if history_limit > 0 {
            let count: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM messages WHERE conversation_id = ?",
            )
            .bind(conversation_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(db_err)?;
            if count >= history_limit {
                history_wiped = true;
                let keep_voice = req.voice_id.unwrap_or(-1);
                wiped_voice = sqlx::query_scalar(
                    "SELECT id FROM voice_messages WHERE conversation_id = ? AND id <> ?",
                )
                .bind(conversation_id)
                .bind(keep_voice)
                .fetch_all(&mut *tx)
                .await
                .map_err(db_err)?;
                for vid in &wiped_voice {
                    sqlx::query("DELETE FROM voice_message_listens WHERE voice_id = ?")
                        .bind(vid)
                        .execute(&mut *tx)
                        .await
                        .map_err(db_err)?;
                }
                sqlx::query(
                    "DELETE FROM voice_messages WHERE conversation_id = ? AND id <> ?",
                )
                .bind(conversation_id)
                .bind(keep_voice)
                .execute(&mut *tx)
                .await
                .map_err(db_err)?;
                sqlx::query("DELETE FROM messages WHERE conversation_id = ?")
                    .bind(conversation_id)
                    .execute(&mut *tx)
                    .await
                    .map_err(db_err)?;
            }
        }
    }
    let result = sqlx::query(
        "INSERT INTO messages (conversation_id, user_id, payload, created_at) VALUES (?, ?, ?, ?)",
    )
    .bind(conversation_id)
    .bind(user_id)
    .bind(payload_json)
    .bind(created_at)
    .execute(&mut *tx)
    .await
    .map_err(db_err)?;
    let id = result.last_insert_rowid();
    if let Some(request_id) = &req.request_id {
        sqlx::query("INSERT INTO message_receipts (user_id, conversation_id, request_id, message_id, created_at)
            VALUES (?, ?, ?, ?, ?)")
            .bind(user_id).bind(conversation_id).bind(request_id).bind(id).bind(created_at)
            .execute(&mut *tx).await.map_err(db_err)?;
    }

    // Непрочитанные для всех остальных участников беседы.
    for (member_id,) in &recipients {
        if *member_id != user_id {
            sqlx::query(
                "INSERT INTO conversation_unreads (user_id, conversation_id, count) VALUES (?, ?, 1)
                 ON CONFLICT(user_id, conversation_id) DO UPDATE SET count = count + 1",
            )
            .bind(member_id).bind(conversation_id)
            .execute(&mut *tx).await.map_err(db_err)?;
        }
    }
    if let Some(voice_id) = req.voice_id {
        // Привязка голосового к этому сообщению — в той же транзакции.
        // Чужие/несуществующие id просто не обновятся (строк не тронем).
        let _ = sqlx::query(
            "UPDATE voice_messages SET message_id = ? WHERE id = ? AND sender_id = ? AND conversation_id = ?",
        )
        .bind(id)
        .bind(voice_id)
        .bind(user_id)
        .bind(conversation_id)
        .execute(&mut *tx)
        .await;
    }
    let (avatar_emoji, crypto_public_key, badge, sender_display): (String, String, Option<String>, String) =
        sqlx::query_as("SELECT avatar_emoji, crypto_public_key, badge, COALESCE(NULLIF(display_name, ''), username) FROM users WHERE id = ?")
            .bind(user_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(db_err)?;
    // Цвет роли отправителя — только если канал принадлежит серверу. Запрос
    // внутри той же транзакции: иначе между вставкой сообщения и чтением роли
    // роль могли бы переназначить, и сообщение показалось бы чужим цветом.
    let role_color: Option<String> = sqlx::query_scalar(
        "SELECT r.color FROM conversations c
         JOIN server_members sm ON sm.server_id = c.server_id AND sm.user_id = ?
         JOIN server_roles r ON r.id = sm.role_id
         WHERE c.id = ?",
    )
    .bind(user_id)
    .bind(conversation_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(db_err)?;
    tx.commit().await.map_err(db_err)?;

    let message = Message {
        id,
        conversation_id,
        user_id,
        display_name: sender_display,
        username,
        avatar_emoji,
        badge,
        role_color: role_color.filter(|color| !color.is_empty()),
        crypto_public_key,
        payload: req.payload,
        created_at,
        reactions: Vec::new(),
        system: None,
    };

    let recipients: Vec<i64> = recipients.into_iter().map(|(id,)| id).collect();
    if history_wiped {
        for vid in &wiped_voice {
            let _ = tokio::fs::remove_file(voice_file_path(&state, *vid)).await;
        }
        broadcast(
            &state.tx,
            recipients.clone(),
            serde_json::json!({ "type": "history_reset", "data": {
                "conversation_id": conversation_id, "first_id": id, "weekly": false
            }}),
        );
    }
    broadcast(
        &state.tx,
        recipients,
        serde_json::json!({ "type": "message", "data": message }),
    );

    Ok((StatusCode::CREATED, Json(message)))
}

/// Удаление сообщения из чата (ПКМ на вебе / долгое нажатие на Android):
/// удаляется и с сервера, всем участникам уходит `message_deleted`.
/// Своё сообщение может удалить автор, чужое — администратор Belka или
/// пользователь с manage_server на сервере этого канала. Если сообщение —
/// голосовое, заодно удаляются файл голосового и его строка.
async fn delete_chat_message(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((conversation_id, message_id)): Path<(i64, i64)>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let (user_id, _) = current_user(&headers, &state.pool).await?;
    let member: Option<(i64,)> = sqlx::query_as(
        "SELECT user_id FROM conversation_members WHERE conversation_id = ? AND user_id = ?",
    )
    .bind(conversation_id)
    .bind(user_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(db_err)?;
    if member.is_none() {
        return Err(forbidden("Нет доступа к беседе"));
    }
    let author: Option<i64> =
        sqlx::query_scalar("SELECT user_id FROM messages WHERE id = ? AND conversation_id = ?")
            .bind(message_id)
            .bind(conversation_id)
            .fetch_optional(&state.pool)
            .await
            .map_err(db_err)?;
    let Some(author) = author else {
        // Уже удалено (например, голосовое удалилось после прослушивания).
        return Ok(Json(serde_json::json!({ "ok": true })));
    };
    let mut allowed = author == user_id;
    if !allowed && is_admin(&state.pool, user_id).await? {
        allowed = true;
    }
    if !allowed {
        let server_id: Option<Option<i64>> =
            sqlx::query_scalar("SELECT server_id FROM conversations WHERE id = ?")
                .bind(conversation_id)
                .fetch_optional(&state.pool)
                .await
                .map_err(db_err)?;
        if let Some(Some(server_id)) = server_id {
            allowed = server_perms(&state.pool, server_id, user_id)
                .await?
                .is_some_and(|perms| perms.manage_server);
        }
    }
    if !allowed {
        return Err(forbidden("Удалить можно только своё сообщение"));
    }
    // Голосовое сообщение: полное удаление через delete_voice_row
    // (файл + строка голосового + само сообщение + рассылка).
    let voice_id: Option<i64> =
        sqlx::query_scalar("SELECT id FROM voice_messages WHERE message_id = ?")
            .bind(message_id)
            .fetch_optional(&state.pool)
            .await
            .map_err(db_err)?;
    if let Some(voice_id) = voice_id {
        delete_voice_row(&state, voice_id).await;
        return Ok(Json(serde_json::json!({ "ok": true })));
    }
    sqlx::query("DELETE FROM message_reactions WHERE message_id = ?")
        .bind(message_id)
        .execute(&state.pool)
        .await
        .map_err(db_err)?;
    sqlx::query("DELETE FROM messages WHERE id = ? AND conversation_id = ?")
        .bind(message_id)
        .bind(conversation_id)
        .execute(&state.pool)
        .await
        .map_err(db_err)?;
    let members: Vec<i64> = sqlx::query_scalar(
        "SELECT user_id FROM conversation_members WHERE conversation_id = ?",
    )
    .bind(conversation_id)
    .fetch_all(&state.pool)
    .await
    .map_err(db_err)?;
    broadcast(
        &state.tx,
        members,
        serde_json::json!({
            "type": "message_deleted",
            "data": { "conversation_id": conversation_id, "message_id": message_id, "voice_id": null }
        }),
    );
    Ok(Json(serde_json::json!({ "ok": true })))
}

#[derive(Deserialize)]
struct ReactionInput {
    emoji: String,
}

async fn list_message_reactions(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((conversation_id, message_id)): Path<(i64, i64)>,
) -> Result<Json<Vec<serde_json::Value>>, (StatusCode, String)> {
    let (user_id, _) = current_user(&headers, &state.pool).await?;
    let member: Option<(i64,)> = sqlx::query_as(
        "SELECT user_id FROM conversation_members WHERE conversation_id = ? AND user_id = ?",
    )
    .bind(conversation_id)
    .bind(user_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(db_err)?;
    if member.is_none() {
        return Err((StatusCode::FORBIDDEN, "Вы не участник этой беседы".into()));
    }
    let rows: Vec<(String, i64, i64)> = sqlx::query_as(
        "SELECT r.emoji, COUNT(*), SUM(CASE WHEN r.user_id = ? THEN 1 ELSE 0 END)
         FROM message_reactions r JOIN messages m ON m.id = r.message_id
         WHERE m.conversation_id = ? AND m.id = ? GROUP BY r.emoji ORDER BY r.emoji",
    )
    .bind(user_id)
    .bind(conversation_id)
    .bind(message_id)
    .fetch_all(&state.pool)
    .await
    .map_err(db_err)?;
    Ok(Json(rows.into_iter().map(|(emoji, count, mine)| serde_json::json!({
        "emoji": emoji, "count": count, "mine": mine > 0
    })).collect()))
}

async fn toggle_message_reaction(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((conversation_id, message_id)): Path<(i64, i64)>,
    Json(input): Json<ReactionInput>,
) -> Result<Json<Vec<serde_json::Value>>, (StatusCode, String)> {
    let (user_id, _) = current_user(&headers, &state.pool).await?;
    // Allow a small fixed set of safe Unicode grapheme reactions; arbitrary
    // strings and oversized payloads are rejected.
    const REACTIONS: &[&str] = &["👍", "👎", "❤️", "😂", "😮", "😢", "🙏", "🔥", "👏", "🤔"];
    if !REACTIONS.contains(&input.emoji.as_str()) {
        return Err((StatusCode::BAD_REQUEST, "Недопустимая реакция".into()));
    }
    let member: Option<(i64,)> = sqlx::query_as(
        "SELECT user_id FROM conversation_members WHERE conversation_id = ? AND user_id = ?",
    )
    .bind(conversation_id)
    .bind(user_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(db_err)?;
    if member.is_none() {
        return Err((StatusCode::FORBIDDEN, "Вы не участник этой беседы".into()));
    }
    let message: Option<(i64,)> =
        sqlx::query_as("SELECT id FROM messages WHERE id = ? AND conversation_id = ?")
            .bind(message_id)
            .bind(conversation_id)
            .fetch_optional(&state.pool)
            .await
            .map_err(db_err)?;
    if message.is_none() {
        return Err((StatusCode::NOT_FOUND, "Сообщение не найдено".into()));
    }
    let existed: Option<(i64,)> = sqlx::query_as(
        "SELECT 1 FROM message_reactions WHERE message_id = ? AND user_id = ? AND emoji = ?",
    )
    .bind(message_id)
    .bind(user_id)
    .bind(&input.emoji)
    .fetch_optional(&state.pool)
    .await
    .map_err(db_err)?;
    if existed.is_some() {
        sqlx::query("DELETE FROM message_reactions WHERE message_id = ? AND user_id = ? AND emoji = ?")
            .bind(message_id).bind(user_id).bind(&input.emoji)
            .execute(&state.pool).await.map_err(db_err)?;
    } else {
        // Один пользователь может навесить несколько разных реакций (до 10),
        // но одинаковую эмодзи нельзя поставить дважды — повтор снимает её.
        let mine: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM message_reactions WHERE message_id = ? AND user_id = ?",
        )
        .bind(message_id).bind(user_id).fetch_one(&state.pool).await.map_err(db_err)?;
        if mine >= 10 {
            return Err((StatusCode::CONFLICT, "Можно поставить не больше 10 реакций".into()));
        }
        sqlx::query("INSERT INTO message_reactions (message_id, user_id, emoji, created_at) VALUES (?, ?, ?, ?)")
            .bind(message_id).bind(user_id).bind(&input.emoji).bind(now_ts())
            .execute(&state.pool).await.map_err(db_err)?;
    }
    let rows: Vec<i64> = sqlx::query_scalar(
        "SELECT user_id FROM conversation_members WHERE conversation_id = ?",
    )
    .bind(conversation_id)
    .fetch_all(&state.pool)
    .await
    .map_err(db_err)?;
    let response = list_reaction_rows(&state.pool, user_id, message_id).await?;
    broadcast(&state.tx, rows, serde_json::json!({
        "type": "message_reactions",
        "data": { "conversation_id": conversation_id, "message_id": message_id }
    }));
    Ok(Json(response))
}

async fn list_reaction_rows(
    pool: &SqlitePool,
    user_id: i64,
    message_id: i64,
) -> Result<Vec<serde_json::Value>, (StatusCode, String)> {
    let rows: Vec<(String, i64, i64)> = sqlx::query_as(
        "SELECT emoji, COUNT(*), SUM(CASE WHEN user_id = ? THEN 1 ELSE 0 END)
         FROM message_reactions WHERE message_id = ? GROUP BY emoji ORDER BY emoji",
    )
    .bind(user_id)
    .bind(message_id)
    .fetch_all(pool)
    .await
    .map_err(db_err)?;
    Ok(rows.into_iter().map(|(emoji, count, mine)| serde_json::json!({
        "emoji": emoji, "count": count, "mine": mine > 0
    })).collect())
}

#[derive(Deserialize)]
struct MessagePage { before: Option<i64> }

async fn list_messages(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(conversation_id): Path<i64>,
    Query(page): Query<MessagePage>,
) -> Result<(HeaderMap, Json<Vec<Message>>), (StatusCode, String)> {
    let (user_id, _) = current_user(&headers, &state.pool).await?;

    let member: Option<(i64,)> = sqlx::query_as(
        "SELECT user_id FROM conversation_members WHERE conversation_id = ? AND user_id = ?",
    )
    .bind(conversation_id)
    .bind(user_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(db_err)?;

    if member.is_none() {
        return Err((
            StatusCode::FORBIDDEN,
            "Вы не участник этой беседы".to_string(),
        ));
    }

    let rows: Vec<(
        i64,
        i64,
        i64,
        String,
        String,
        String,
        Option<String>,
        String,
        String,
        i64,
        String,
    )> = sqlx::query_as(
        // Цвет роли берём из сервера, которому принадлежит канал. Каналы
        // сервера и личные переписки живут в одной таблице, поэтому сервер
        // ищем через LEFT JOIN: у личек его нет, и цвет просто остаётся пустым.
        "SELECT m.id, m.conversation_id, m.user_id,
                COALESCE(u.username, ''),
                COALESCE(NULLIF(u.display_name, ''), u.username, ''),
                COALESCE(u.avatar_emoji, ''), u.badge,
                COALESCE(u.crypto_public_key, ''), m.payload, m.created_at,
                COALESCE(r.color, '')
         FROM messages m
         LEFT JOIN users u ON u.id = m.user_id
         LEFT JOIN conversations c ON c.id = m.conversation_id
         LEFT JOIN server_members sm ON sm.server_id = c.server_id AND sm.user_id = m.user_id
         LEFT JOIN server_roles r ON r.id = sm.role_id
         WHERE m.conversation_id = ? AND m.id < ?
         ORDER BY m.id DESC
         LIMIT 100",
    )
    .bind(conversation_id)
    .bind(page.before.unwrap_or(i64::MAX))
    .fetch_all(&state.pool)
    .await
    .map_err(db_err)?;

    let mut messages: Vec<Message> = rows
        .into_iter()
        .map(
            |(
                id,
                conversation_id,
                user_id,
                username,
                display_name,
                avatar_emoji,
                badge,
                crypto_public_key,
                payload,
                created_at,
                role_color,
            )| {
                let stored = serde_json::from_str::<serde_json::Value>(&payload).ok();
                let system = stored
                    .as_ref()
                    .filter(|value| value.get("belka_system").and_then(|v| v.as_u64()) == Some(1))
                    .and_then(|value| serde_json::from_value::<SystemMessage>(value.clone()).ok());
                if let Some(system) = system {
                    return Message {
                        id,
                        conversation_id,
                        user_id: 0,
                        username: String::new(),
                        display_name: String::new(),
                        avatar_emoji: String::new(),
                        badge: None,
                        role_color: None,
                        crypto_public_key: String::new(),
                        payload: dummy_system_payload(),
                        created_at,
                        reactions: Vec::new(),
                        system: Some(system),
                    };
                }
                let payload = serde_json::from_str(&payload).unwrap_or_else(|_| dummy_system_payload());
                Message {
                    id,
                    conversation_id,
                    user_id,
                    username,
                    display_name,
                    avatar_emoji,
                    badge,
                    role_color: (!role_color.is_empty()).then_some(role_color),
                    crypto_public_key,
                    payload,
                    created_at,
                    reactions: Vec::new(),
                    system: None,
                }
            },
        )
        .collect();

    messages.reverse();
    let floor_id = messages.first().map(|item| item.id).unwrap_or(i64::MAX);
    let reaction_rows: Vec<(i64, String, i64, i64)> = sqlx::query_as(
        "SELECT r.message_id, r.emoji, COUNT(*),
                SUM(CASE WHEN r.user_id = ? THEN 1 ELSE 0 END)
         FROM message_reactions r JOIN messages m ON m.id = r.message_id
         WHERE m.conversation_id = ? AND m.id < ? AND m.id >= ?
         GROUP BY r.message_id, r.emoji",
    )
    .bind(user_id)
    .bind(conversation_id)
    .bind(page.before.unwrap_or(i64::MAX))
    .bind(floor_id)
    .fetch_all(&state.pool)
    .await
    .map_err(db_err)?;
    let mut by_message: HashMap<i64, Vec<serde_json::Value>> = HashMap::new();
    for (id, emoji, count, mine) in reaction_rows {
        by_message.entry(id).or_default().push(serde_json::json!({
            "emoji": emoji, "count": count, "mine": mine > 0
        }));
    }
    for message in &mut messages {
        message.reactions = by_message.remove(&message.id).unwrap_or_default();
    }
    let mut headers = HeaderMap::new();
    headers.insert("x-belka-weekly-history", HeaderValue::from_static("1"));
    headers.insert("x-belka-history-floor", HeaderValue::from(history::floor(&state.pool).await.map_err(db_err)?));
    Ok((headers, Json(messages)))
}

// ============================================================
// WebSocket
// ============================================================

async fn ws_handler(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
) -> Result<Response, (StatusCode, String)> {
    rate_guard("ws", &headers, peer, 30).await?;
    let token = cookie_token(&headers)
        .ok_or((StatusCode::UNAUTHORIZED, "Нет токена".to_string()))?;

    // Проверяем токен и получаем пользователя.
    let (user_id, _, version) = user_from_token(&token, &state.pool).await?;

    // Поднимаем соединение. `on_upgrade` переключает HTTP на WebSocket.
    Ok(ws.max_message_size(64 * 1024).on_upgrade(move |socket| handle_socket(socket, state, user_id, version, token)))
}

#[derive(Deserialize)]
struct RealtimeEnvelope {
    recipients: Vec<i64>,
    event: serde_json::Value,
}

async fn handle_socket(
    mut socket: WebSocket,
    state: AppState,
    user_id: i64,
    version: i64,
    token: String,
) {
    static NEXT_SOCKET: AtomicU64 = AtomicU64::new(1);
    let socket_id = NEXT_SOCKET.fetch_add(1, Ordering::Relaxed);
    // Подписываемся на канал рассылки.
    let mut rx = state.tx.subscribe(user_id);
    let first_socket = {
        let mut online = state.online.lock().await;
        let count = online.entry(user_id).or_default();
        *count += 1;
        *count == 1
    };
    if first_socket { publish_presence(&state, user_id).await; }
    let mut joined_voice = HashSet::new();
    let mut auth_tick = tokio::time::interval(Duration::from_secs(20));
    let mut last_input = tokio::time::Instant::now();

    loop {
        tokio::select! {
            _ = auth_tick.tick() => {
                if last_input.elapsed() > Duration::from_secs(60)
                    || !write_ws(&mut socket, WsMessage::Ping(Default::default())).await
                    || matches!(user_from_token(&token, &state.pool).await, Err((StatusCode::UNAUTHORIZED, _)))
                {
                    break;
                }
                // A role can change while the socket and its media are live.
                for conversation_id in joined_voice.clone() {
                    if matches!(
                        conversation_perms(&state.pool, conversation_id, user_id).await,
                        Ok(perms) if !perms.as_ref().is_some_and(|perms| perms.join_voice)
                    ) {
                        joined_voice.remove(&conversation_id);
                        leave_voice_socket(&state, user_id, conversation_id, Some(socket_id)).await;
                        send_ws_event(&mut socket, serde_json::json!({
                            "type": "voice_error", "data": {
                                "conversation_id": conversation_id, "message": "Доступ к голосу отозван"
                            }
                        })).await;
                    }
                }
            }
            // Пришло новое сообщение от кого-то — пересылаем клиенту.
            msg = rx.recv() => {
                match msg {
                    Ok(text) => {
                        // Быстрый путь: получателей проверяем сканированием
                        // префикса конверта, event пересылаем сырой подстрокой.
                        // Полный парсинг нужен только редким типам событий,
                        // которым сокетный цикл меняет своё состояние.
                        if let Some((mine, raw_event)) = scan_envelope(&text, user_id) {
                            if mine {
                                let special = ["voice_replaced", "call_ended", "call_left", "voice_error",
                                    "call_moved", "sessions_changed", "session_revoked", "account_deleted"]
                                    .iter()
                                    .any(|kind| raw_event.contains(&format!("\"type\":\"{kind}\"")));
                                if !special {
                                    if !write_ws(&mut socket, WsMessage::Text(raw_event.to_string().into())).await {
                                        break;
                                    }
                                    continue;
                                }
                            } else {
                                continue;
                            }
                        }
                        // Не отправляем события и приватные сообщения посторонним.
                        if let Ok(envelope) = serde_json::from_str::<RealtimeEnvelope>(&text) {
                            if envelope.recipients.contains(&user_id) {
                                if envelope.event["type"] == "voice_replaced" {
                                    if envelope.event["data"]["socket_id"].as_u64() != Some(socket_id) {
                                        continue;
                                    }
                                    if let Some(id) = envelope.event["data"]["conversation_id"].as_i64() {
                                        joined_voice.remove(&id);
                                    }
                                }
                                if matches!(envelope.event["type"].as_str(), Some("call_ended" | "call_left" | "voice_error")) {
                                    if let Some(id) = envelope.event["data"]["conversation_id"].as_i64() {
                                        joined_voice.remove(&id);
                                    }
                                }
                                if envelope.event["type"] == "call_moved" {
                                    if let Some(id) = envelope.event["data"]["previous_id"].as_i64() {
                                        joined_voice.remove(&id);
                                    }
                                }
                                if envelope.event["type"] == "sessions_changed" &&
                                    envelope.event["data"]["version"].as_i64().is_some_and(|new| new > version)
                                {
                                    break;
                                }
                                if envelope.event["type"] == "session_revoked" {
                                    if user_from_token(&token, &state.pool).await.is_err() { break; }
                                    continue;
                                }
                                if envelope.event["type"] == "account_deleted"
                                    && envelope.event["data"]["user_id"].as_i64() == Some(user_id)
                                {
                                    send_ws_event(&mut socket, envelope.event.clone()).await;
                                    break;
                                }
                                let event = envelope.event.to_string();
                                if !write_ws(&mut socket, WsMessage::Text(event.into())).await {
                                    // Клиент отключился — выходим.
                                    break;
                                }
                            }
                        }
                    }
                    // При переподключении клиент перечитает историю.
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        // Клиенты перечитывают состояние при переподключении.
                        // lagged-события приflake'ygg-сети могут прилетать тысячами —
                        // логируем не чаще раза в минуту, иначе RAM-диск роутера забьётся.
                        {
                            use std::sync::atomic::Ordering;
                            static LAG_LOG: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
                            let now = now_ts();
                            let last = LAG_LOG.load(Ordering::Relaxed);
                            if now - last >= 60
                                && LAG_LOG.compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed).is_ok()
                            {
                                eprintln!("Belka: WebSocket lag, skipped {skipped} events");
                            }
                        }
                        break;
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            // Что-то пришло от клиента (или соединение закрылось).
            incoming = socket.recv() => {
                last_input = tokio::time::Instant::now();
                match incoming {
                    Some(Ok(WsMessage::Close(_))) | None => break,
                    Some(Ok(WsMessage::Text(text))) => {
                        handle_ws_command(
                            &mut socket,
                            &state,
                            user_id,
                            socket_id,
                            &mut joined_voice,
                            text.as_str(),
                        ).await;
                    }
                    Some(Ok(_)) => {}
                    Some(Err(_)) => break,
                }
            }
        }
    }

    drop(rx);
    state.tx.remove_idle(user_id);
    let last_socket = {
        let mut online = state.online.lock().await;
        let empty = online.get_mut(&user_id)
            .map(|count| { *count = count.saturating_sub(1); *count == 0 })
            .unwrap_or(false);
        if empty { online.remove(&user_id); }
        empty
    };
    if last_socket { publish_presence(&state, user_id).await; }
    for &conversation_id in &joined_voice {
        let changed = {
            let mut rooms = state.voice_users.lock().await;
            let seat = rooms.get_mut(&conversation_id).and_then(|room| room.get_mut(&user_id));
            if let Some(seat) = seat.filter(|seat| seat.socket == socket_id) {
                seat.reconnecting = true;
                seat.speaking = false;
                true
            } else { false }
        };
        if changed {
            publish_voice(&state, conversation_id).await;
        }
    }
    tokio::spawn(async move {
        tokio::time::sleep(calls::RECONNECT_GRACE).await;
        calls::expire_socket(&state, user_id, socket_id).await;
        for id in joined_voice {
            leave_voice_socket(&state, user_id, id, Some(socket_id)).await;
        }
    });
}

async fn publish_presence(state: &AppState, user: i64) {
    let mut recipients: Vec<i64> = sqlx::query_scalar(
        "SELECT there.user_id FROM server_members here
         JOIN server_members there ON there.server_id=here.server_id WHERE here.user_id=?1
         UNION SELECT CASE WHEN from_user=?1 THEN to_user ELSE from_user END
         FROM friend_requests WHERE status='accepted' AND (from_user=?1 OR to_user=?1)",
    ).bind(user).fetch_all(&state.pool).await.unwrap_or_default();
    // Свои другие вкладки и устройства тоже должны видеть смену присутствия.
    recipients.push(user);
    recipients.sort_unstable();
    recipients.dedup();
    let connected = state.online.lock().await.contains_key(&user);
    let raw_status: String = sqlx::query_scalar("SELECT presence_status FROM users WHERE id = ?")
        .bind(user).fetch_optional(&state.pool).await.ok().flatten()
        .unwrap_or_else(|| "online".into());
    let status = if raw_status == "invisible" { "offline".to_string() } else { raw_status.clone() };
    let online = connected && status != "offline";
    broadcast(&state.tx, recipients, serde_json::json!({
        "type": "presence", "data": {
            "user_id": user, "online": online, "status": status, "raw_status": raw_status
        }
    }));
}

async fn handle_ws_command(
    socket: &mut WebSocket,
    state: &AppState,
    user_id: i64,
    socket_id: u64,
    joined_voice: &mut HashSet<i64>,
    raw: &str,
) {
    let Ok(command) = serde_json::from_str::<serde_json::Value>(raw) else {
        return;
    };
    let Some(kind) = command.get("type").and_then(|v| v.as_str()) else {
        return;
    };
    let Some(conversation_id) = command.get("conversation_id").and_then(|v| v.as_i64()) else {
        return;
    };
    if kind.starts_with("call_") {
        calls::command(socket, state, user_id, socket_id, joined_voice, conversation_id, kind, &command).await;
        return;
    }

    match kind {
        "voice_join" => {
            if !joined_voice.is_empty() && !joined_voice.contains(&conversation_id) {
                send_ws_event(socket, serde_json::json!({
                    "type": "voice_error", "data": {
                        "conversation_id": conversation_id, "message": "Сначала покиньте текущую комнату"
                    }
                })).await;
                return;
            }
            // Голос доступен только участникам беседы и только с правом
            // join_voice. Проверку делаем ДО захвата замка: держать его во
            // время запроса к базе — значит останавливать все комнаты сразу.
            let room: Option<(Option<i64>, String, String)> =
                sqlx::query_as("SELECT server_id, kind, channel_type FROM conversations WHERE id = ?")
                    .bind(conversation_id)
                    .fetch_optional(&state.pool)
                    .await
                    .unwrap_or_default();
            let mut allowed = matches!(
                conversation_perms(&state.pool, conversation_id, user_id).await,
                Ok(Some(perms)) if perms.join_voice
            );
            allowed &= match room.as_ref().map(|(server, kind, channel)| (*server, kind.as_str(), channel.as_str())) {
                Some((Some(_), _, "voice")) => true,
                Some((None, "dm" | "group", _)) if allowed => calls::bind(state, conversation_id, user_id, socket_id).await,
                _ => false,
            };
            if !allowed {
                send_ws_event(
                    socket,
                    serde_json::json!({
                        "type": "voice_error",
                        "data": { "conversation_id": conversation_id, "message": "Нет доступа к голосовой комнате" }
                    }),
                )
                .await;
                return;
            }

            let admin_muted = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM voice_mutes WHERE conversation_id=? AND user_id=?)",
            ).bind(conversation_id).bind(user_id).fetch_one(&state.pool).await.unwrap_or(true);
            let mut rooms = state.voice_users.lock().await;
            // Лимит комнаты проверяем до вставки и не считаем самого
            // пользователя: повторный voice_join не должен упираться в лимит
            // из-за собственной же записи.
            let room_limit = state.limits.read().await.voice_room_limit.max(1) as usize;
            let full = {
                let users = rooms.entry(conversation_id).or_default();
                users.len() >= room_limit && !users.contains_key(&user_id)
            };
            if full {
                drop(rooms);
                send_ws_event(
                    socket,
                    serde_json::json!({
                        "type": "voice_error",
                        "data": {
                            "conversation_id": conversation_id,
                        "message": format!("В комнате уже {room_limit} участников")
                        }
                    }),
                )
                .await;
                return;
            }

            let mut ticket = [0; 16];
            OsRng.fill_bytes(&mut ticket);
            let (existing, replaced, repeated) = {
                let users = rooms.entry(conversation_id).or_default();
                let existing: Vec<i64> =
                    users.iter().filter_map(|(&id, seat)| (id != user_id && !seat.reconnecting).then_some(id)).collect();
                let repeated = users.get(&user_id).is_some_and(|seat| seat.socket == socket_id && !seat.reconnecting);
                if repeated { ticket = users[&user_id].ticket; }
                let seat = VoiceSeat {
                    socket: socket_id, ticket, audio_hq: command["audio_hq"].as_bool().unwrap_or(false), admin_muted, reconnecting: false, speaking: false,
                    self_muted: command["muted"].as_bool().unwrap_or(false),
                    deafened: command["deafened"].as_bool().unwrap_or(false),
                    changed_at: tokio::time::Instant::now(),
                };
                let replaced = users.insert(user_id, seat).map(|seat| seat.socket).filter(|old| *old != socket_id);
                (existing, replaced, repeated)
            };
            drop(rooms);
            joined_voice.insert(conversation_id);
            if let Some(old) = replaced {
                broadcast(&state.tx, vec![user_id], serde_json::json!({
                    "type": "voice_replaced", "data": { "socket_id": old, "conversation_id": conversation_id }
                }));
            }

            // Новый участник получает список уже подключённых и инициирует звонки им.
            send_ws_event(
                socket,
                serde_json::json!({
                    "type": "voice_roster",
                    "data": { "conversation_id": conversation_id, "users": existing, "media_ticket": data_encoding::HEXLOWER.encode(&ticket) }
                }),
            )
            .await;

            // Duplicate join refreshes the roster without resetting peers.
            if !repeated { broadcast(
                &state.tx,
                existing,
                serde_json::json!({
                    "type": "voice_user_joined",
                    "data": { "conversation_id": conversation_id, "user_id": user_id }
                }),
            ); }
            publish_voice(state, conversation_id).await;
        }
        "voice_controls" if joined_voice.contains(&conversation_id) => {
            let (Some(muted), Some(deafened)) = (command["muted"].as_bool(), command["deafened"].as_bool()) else { return };
            {
                let mut rooms = state.voice_users.lock().await;
                let Some(seat) = rooms.get_mut(&conversation_id).and_then(|room| room.get_mut(&user_id)) else { return };
                if seat.socket != socket_id || (seat.self_muted == muted && seat.deafened == deafened) {
                    return;
                }
                seat.self_muted = muted;
                seat.deafened = deafened;
                if muted || deafened { seat.speaking = false; }
            }
            publish_voice(state, conversation_id).await;
        }
        "voice_activity" if joined_voice.contains(&conversation_id) => {
            let Some(speaking) = command["speaking"].as_bool() else { return };
            {
                let mut rooms = state.voice_users.lock().await;
                let Some(seat) = rooms.get_mut(&conversation_id).and_then(|room| room.get_mut(&user_id)) else { return };
                if seat.socket != socket_id || seat.speaking == speaking
                    || seat.changed_at.elapsed() < Duration::from_millis(100) {
                    return;
                }
                seat.speaking = speaking;
                seat.changed_at = tokio::time::Instant::now();
            }
            // Лёгкое событие вместо полного ростера: говорящий меняется часто,
            // а состав/права — редко (их шлёт publish_voice на остальных путях).
            broadcast(
                &state.tx,
                voice_audience(state, conversation_id).await,
                serde_json::json!({
                    "type": "voice_speaking",
                    "data": {
                        "conversation_id": conversation_id,
                        "user_id": user_id,
                        "speaking": speaking
                    }
                }),
            );
        }
        "voice_leave" => {
            if joined_voice.remove(&conversation_id) {
                leave_voice_socket(state, user_id, conversation_id, Some(socket_id)).await;
            } else {
                let old = state.voice_users.lock().await.get(&conversation_id)
                    .and_then(|room| room.get(&user_id)).filter(|seat| seat.reconnecting).map(|seat| seat.socket);
                if let Some(old) = old {
                    leave_voice_socket(state, user_id, conversation_id, Some(old)).await;
                }
            }
        }
        "voice_signal" => {
            if !joined_voice.contains(&conversation_id) {
                return;
            }
            let Some(target_user) = command.get("target_user").and_then(|v| v.as_i64()) else {
                return;
            };
            let Some(signal) = command.get("signal") else {
                return;
            };

            // Сигналы разрешены только между участниками одной активной голосовой комнаты.
            let is_pair_in_voice = {
                let rooms = state.voice_users.lock().await;
                rooms
                    .get(&conversation_id)
                    .is_some_and(|users| users.get(&user_id).is_some_and(|seat| seat.socket == socket_id && !seat.reconnecting)
                        && users.get(&target_user).is_some_and(|seat| !seat.reconnecting))
            };
            if !is_pair_in_voice {
                return;
            }

            broadcast(
                &state.tx,
                vec![target_user],
                serde_json::json!({
                    "type": "voice_signal",
                    "data": {
                        "conversation_id": conversation_id,
                        "from_user": user_id,
                        "signal": signal
                    }
                }),
            );
        }
        _ => {}
    }
}

async fn leave_voice_room(state: &AppState, user_id: i64, conversation_id: i64) {
    leave_voice_socket(state, user_id, conversation_id, None).await;
}

async fn leave_voice_socket(state: &AppState, user_id: i64, conversation_id: i64, socket_id: Option<u64>) {
    let remaining = {
        let mut rooms = state.voice_users.lock().await;
        let Some(users) = rooms.get_mut(&conversation_id) else {
            return;
        };
        if socket_id.is_some_and(|id| !users.get(&user_id).is_some_and(|seat| seat.socket == id))
            || users.remove(&user_id).is_none() {
            return;
        }
        let remaining: Vec<i64> = users.keys().copied().collect();
        if users.is_empty() {
            rooms.remove(&conversation_id);
        }
        remaining
    };

    broadcast(
        &state.tx,
        remaining,
        serde_json::json!({
            "type": "voice_user_left",
            "data": { "conversation_id": conversation_id, "user_id": user_id }
        }),
    );
    publish_voice(state, conversation_id).await;
    #[cfg(feature = "watch")]
    watch::left(state, conversation_id, user_id).await;
}

async fn write_ws(socket: &mut WebSocket, message: WsMessage) -> bool {
    matches!(tokio::time::timeout(Duration::from_secs(3), socket.send(message)).await, Ok(Ok(())))
}

async fn send_ws_event(socket: &mut WebSocket, event: serde_json::Value) {
    let _ = write_ws(socket, WsMessage::Text(event.to_string().into())).await;
}

// ============================================================
// Работа с токенами и вспомогательные функции
// ============================================================

#[derive(Serialize, Deserialize)]
struct Claims {
    sub: String,
    username: String,
    exp: usize,
    #[serde(default)]
    version: i64,
    #[serde(default)]
    jti: String,
}

fn make_token(user_id: i64, username: &str, version: i64) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let exp = (now + SESSION_MAX_AGE as u64) as usize;
    let mut nonce = [0; 16];
    OsRng.fill_bytes(&mut nonce);

    let claims = Claims {
        sub: user_id.to_string(),
        username: username.to_string(),
        exp,
        version,
        jti: data_encoding::HEXLOWER.encode(&nonce),
    };

    encode(
        &Header::default(),
        &claims,
        &EncodingKey::from_secret(JWT_SECRET.get().expect("JWT secret not initialized")),
    )
    .expect("не удалось создать токен")
}

fn user_id_from_claims(claims: &Claims) -> i64 {
    claims.sub.parse().unwrap_or(0)
}

fn decode_token(token: &str) -> Result<Claims, (StatusCode, String)> {
    decode::<Claims>(
        token,
        &DecodingKey::from_secret(JWT_SECRET.get().expect("JWT secret not initialized")),
        &Validation::default(),
    )
    .map(|data| data.claims)
    .map_err(|_| (StatusCode::UNAUTHORIZED, "Токен недействителен".to_string()))
}

// Достаёт текущего пользователя из заголовка Authorization.
// ------------------------------------------------------------
// Профиль, значок артиста, приватность и публичные серверы
// ------------------------------------------------------------

#[derive(Deserialize)]
struct ProfileRequest {
    bio: String,
    dm_policy: String,
}

/// Описание о себе: 100 символов, ссылки запрещены всем.
/// Ссылка артиста живёт не здесь, а в отдельной колонке badge_url —
/// её выдают только вместе со значком, после проверки заявки.
fn bio_reject_reason(bio: &str) -> Option<&'static str> {
    if bio.chars().count() > 100 {
        return Some("Описание длиннее 100 символов");
    }
    let lowered = bio.to_lowercase();
    if lowered.contains("http://")
        || lowered.contains("https://")
        || lowered.contains("www.")
        || lowered.contains("://")
    {
        return Some("Ссылки в описании запрещены — для них есть заявка на значок");
    }
    None
}

async fn update_profile(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ProfileRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let (id, _) = current_user(&headers, &state.pool).await?;
    let bio = req.bio.trim();
    if let Some(reason) = bio_reject_reason(bio) {
        return Err((StatusCode::BAD_REQUEST, reason.to_string()));
    }
    // Значение приходит из клиента, поэтому нормализуем к двум известным
    // состояниям: иначе в базу можно записать произвольную строку.
    let policy = if req.dm_policy == "friends" { "friends" } else { "all" };
    sqlx::query("UPDATE users SET bio = ?, dm_policy = ? WHERE id = ?")
        .bind(bio)
        .bind(policy)
        .bind(id)
        .execute(&state.pool)
        .await
        .map_err(db_err)?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

#[derive(Deserialize)]
struct NicknameRequest { nickname: String }

/// Смена отображаемого ника. Логин не меняется: на нём висят KDF, E2E-пины и вход.
async fn change_nickname(
    State(state): State<AppState>, headers: HeaderMap, Json(req): Json<NicknameRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let (id, _) = current_user(&headers, &state.pool).await?;
    let nickname = req.nickname.trim();
    if !valid_nickname(nickname) {
        return Err(bad_request("Некорректный никнейм (2–32 символа, буквы, цифры, _ и -)"));
    }
    if !is_admin(&state.pool, id).await? {
        let changed: i64 = sqlx::query_scalar("SELECT display_name_changed_at FROM users WHERE id = ?")
            .bind(id).fetch_one(&state.pool).await.map_err(db_err)?;
        if changed > 0 && now_ts() - changed < 3600 {
            return Err(bad_request("Ник можно менять раз в час"));
        }
    }
    sqlx::query("UPDATE users SET display_name = ?, display_name_changed_at = ? WHERE id = ?")
        .bind(nickname).bind(now_ts()).bind(id).execute(&state.pool).await.map_err(db_err)?;
    let recipients = account_audience(&state.pool, id, &[id]).await;
    broadcast(&state.tx, recipients, serde_json::json!({
        "type": "nickname_changed", "data": { "user_id": id, "nickname": nickname }
    }));
    Ok(Json(serde_json::json!({ "ok": true, "display_name": nickname })))
}

#[derive(Deserialize)]
struct BadgeRequestPayload {
    url: String,
    note: String,
    #[serde(default)]
    kind: Option<String>,
}

fn valid_badge_url(url: &str) -> bool {
    let lowered = url.to_lowercase();
    let ok_scheme = lowered.starts_with("https://") || lowered.starts_with("http://");
    ok_scheme
        && url.chars().count() <= 200
        && !url.chars().any(|ch| ch.is_whitespace() || ch.is_control())
}

async fn request_badge(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<BadgeRequestPayload>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let (id, _) = current_user(&headers, &state.pool).await?;
    let url = req.url.trim();
    let kind = req.kind.as_deref().unwrap_or("artist");
    let note = req.note.trim();
    if kind == "sponsor" {
        if !(1..=200).contains(&url.chars().count()) || note.is_empty() || note.chars().count() > 200 {
            return Err(bad_request("Укажите площадку и имя, с которым отправили пожертвование"));
        }
    } else if kind != "artist" || !valid_badge_url(url) {
        return Err((
            StatusCode::BAD_REQUEST,
            "Нужна полная ссылка, начинающаяся с http:// или https://".to_string(),
        ));
    }
    if note.chars().count() > 200 {
        return Err((StatusCode::BAD_REQUEST, "Заметка длиннее 200 символов".to_string()));
    }
    // Антиспам: одна висящая заявка на вид значка + кулдаун 7 дней между
    // подачами (админов не ограничиваем — они тестируют и помогают другим).
    if !is_admin(&state.pool, id).await? {
        let last: i64 = sqlx::query_scalar("SELECT badge_request_at FROM users WHERE id = ?")
            .bind(id)
            .fetch_optional(&state.pool)
            .await
            .map_err(db_err)?
            .unwrap_or_default();
        if last > 0 && now_ts() - last < 7 * 24 * 3600 {
            return Err((
                StatusCode::TOO_MANY_REQUESTS,
                "Заявку на значок можно подавать раз в 7 дней".to_string(),
            ));
        }
    }
    // Одна висящая заявка на человека: иначе админы получают дубли.
    let added = sqlx::query(
        "INSERT INTO badge_requests (user_id, url, note, status, kind, created_at)
         SELECT ?, ?, ?, 'pending', ?, ? WHERE NOT EXISTS(
             SELECT 1 FROM badge_requests WHERE user_id = ? AND kind = ? AND status = 'pending'
         )",
    ).bind(id).bind(url).bind(note).bind(kind).bind(now_ts()).bind(id).bind(kind)
        .execute(&state.pool).await.map_err(db_err)?;
    if added.rows_affected() == 0 {
        return Err((
            StatusCode::CONFLICT,
            "Заявка уже на рассмотрении".to_string(),
        ));
    }
    let _ = sqlx::query("UPDATE users SET badge_request_at = ? WHERE id = ?")
        .bind(now_ts())
        .bind(id)
        .execute(&state.pool)
        .await;
    Ok(Json(serde_json::json!({ "ok": true })))
}

async fn is_admin(pool: &SqlitePool, user_id: i64) -> Result<bool, (StatusCode, String)> {
    let flag: Option<(i64,)> = sqlx::query_as("SELECT is_admin FROM users WHERE id = ?")
        .bind(user_id)
        .fetch_optional(pool)
        .await
        .map_err(db_err)?;
    Ok(flag.is_some_and(|(value,)| value != 0))
}

/// Публичный номер аккаунта: 1..N без дыр. Внутренний users.id не трогаем —
/// на нём висят JWT, E2E-конверты, ключевые пины и все связи в БД. После
/// удаления аккаунта номера следующих пользователей «съезжают» сами.
async fn account_number(pool: &SqlitePool, user_id: i64) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE id <= ?")
        .bind(user_id)
        .fetch_one(pool)
        .await
}

#[derive(Serialize, sqlx::FromRow)]
struct BadgeRequestView {
    id: i64,
    user_id: i64,
    username: String,
    avatar_emoji: String,
    url: String,
    note: String,
    status: String,
    kind: String,
    created_at: i64,
}

async fn list_badge_requests(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<BadgeRequestView>>, (StatusCode, String)> {
    let (id, _) = current_user(&headers, &state.pool).await?;
    let admin = is_admin(&state.pool, id).await?;
    // Админу — все заявки, обычному человеку — только свои: иначе можно
    // выгрести чужие ссылки.
    let rows: Vec<BadgeRequestView> = if admin {
        sqlx::query_as(
            "SELECT r.id, r.user_id, u.username, u.avatar_emoji, r.url, r.note, r.status, r.kind, r.created_at
             FROM badge_requests r JOIN users u ON u.id = r.user_id
             ORDER BY r.status = 'pending' DESC, r.created_at DESC",
        )
        .fetch_all(&state.pool)
        .await
        .map_err(db_err)?
    } else {
        sqlx::query_as(
            "SELECT r.id, r.user_id, u.username, u.avatar_emoji, r.url, r.note, r.status, r.kind, r.created_at
             FROM badge_requests r JOIN users u ON u.id = r.user_id
             WHERE r.user_id = ? ORDER BY r.created_at DESC",
        )
        .bind(id)
        .fetch_all(&state.pool)
        .await
        .map_err(db_err)?
    };
    Ok(Json(rows))
}

#[derive(Deserialize)]
struct BadgeReviewPayload {
    approve: bool,
}

async fn review_badge_request(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(request_id): Path<i64>,
    Json(req): Json<BadgeReviewPayload>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let (id, _) = current_user(&headers, &state.pool).await?;
    if !is_admin(&state.pool, id).await? {
        return Err((StatusCode::FORBIDDEN, "Только администратор Belka".to_string()));
    }
    let mut tx = state.pool.begin_with("BEGIN IMMEDIATE").await.map_err(db_err)?;
    let pending: Option<(i64, String, String)> = sqlx::query_as(
        "SELECT user_id, url, kind FROM badge_requests WHERE id = ? AND status='pending'",
    )
        .bind(request_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db_err)?;
    let (user_id, url, kind) = pending
        .ok_or((StatusCode::CONFLICT, "Заявка отсутствует или уже рассмотрена".into()))?;
    if req.approve && kind != "sponsor" && !valid_badge_url(&url) {
        return Err(bad_request("Ссылка заявки некорректна"));
    }
    // Разобрана — сразу удаляем: принятых/отклонённых в списке заявок не держим,
    // результат живёт в users.badge/badge_url и событии badge_reviewed ниже.
    sqlx::query("DELETE FROM badge_requests WHERE id = ?")
        .bind(request_id)
        .execute(&mut *tx)
        .await
        .map_err(db_err)?;
    if req.approve && kind == "sponsor" {
        sqlx::query("UPDATE users SET badge=CASE WHEN badge IS NULL OR badge='' THEN 'sponsor'
            WHEN instr('+' || badge || '+', '+sponsor+')=0 THEN badge || '+sponsor' ELSE badge END WHERE id=?")
            .bind(user_id).execute(&mut *tx).await.map_err(db_err)?;
    } else if req.approve {
        // Значок и ссылка выдаются одной операцией: ссылка без значка
        // нарушила бы правило «ссылки только у артистов».
        sqlx::query("UPDATE users SET badge=CASE WHEN badge IS NULL OR badge='' THEN 'artist'
            WHEN instr('+' || badge || '+', '+artist+')=0 THEN badge || '+artist' ELSE badge END,
            badge_url = ? WHERE id = ?")
            .bind(&url)
            .bind(user_id)
            .execute(&mut *tx)
            .await
            .map_err(db_err)?;
    }
    tx.commit().await.map_err(db_err)?;
    broadcast(&state.tx, vec![user_id], serde_json::json!({
        "type": "badge_reviewed", "data": { "approved": req.approve, "kind": kind }
    }));
    Ok(Json(serde_json::json!({ "ok": true })))
}

async fn account_audience(pool: &SqlitePool, user_id: i64, extra: &[i64]) -> Vec<i64> {
    let mut recipients: HashSet<i64> = extra.iter().copied().collect();
    recipients.insert(user_id);
    for query in [
        "SELECT DISTINCT m2.user_id FROM conversation_members m1
         JOIN conversation_members m2 ON m2.conversation_id = m1.conversation_id WHERE m1.user_id = ?",
        "SELECT DISTINCT m2.user_id FROM server_members m1
         JOIN server_members m2 ON m2.server_id = m1.server_id WHERE m1.user_id = ?",
        "SELECT CASE WHEN from_user = ? THEN to_user ELSE from_user END FROM friend_requests
         WHERE from_user = ? OR to_user = ?",
    ] {
        let mut statement = sqlx::query_scalar::<_, i64>(query).bind(user_id);
        if query.starts_with("SELECT CASE") {
            statement = statement.bind(user_id).bind(user_id);
        }
        if let Ok(rows) = statement.fetch_all(pool).await {
            recipients.extend(rows);
        }
    }
    recipients.into_iter().collect()
}

#[derive(Deserialize)]
struct RemoveBadgePayload {
    kind: String,
}

async fn remove_user_badge(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(target): Path<i64>,
    Json(req): Json<RemoveBadgePayload>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let (actor, _) = current_user(&headers, &state.pool).await?;
    if !is_admin(&state.pool, actor).await? {
        return Err(forbidden("Только администратор Belka"));
    }
    let kind = req.kind.trim();
    if !matches!(kind, "artist" | "sponsor" | "tester") {
        return Err(bad_request("Такой значок снять нельзя"));
    }
    let mut tx = state.pool.begin_with("BEGIN IMMEDIATE").await.map_err(db_err)?;
    let row: Option<(Option<String>,)> = sqlx::query_as("SELECT badge FROM users WHERE id = ?")
        .bind(target).fetch_optional(&mut *tx).await.map_err(db_err)?;
    let Some((badge,)) = row else {
        return Err((StatusCode::NOT_FOUND, "Пользователь не найден".into()));
    };
    let kinds: Vec<&str> = badge.as_deref().unwrap_or_default().split('+').filter(|value| !value.is_empty()).collect();
    if !kinds.contains(&kind) {
        return Err((StatusCode::CONFLICT, "У пользователя нет такого значка".into()));
    }
    let next: Vec<&str> = kinds.into_iter().filter(|value| *value != kind).collect();
    let next_badge = if next.is_empty() { None } else { Some(next.join("+")) };
    sqlx::query(
        "UPDATE users SET badge = ?,
         badge_url = CASE WHEN ? = 'artist' THEN '' ELSE badge_url END WHERE id = ?",
    ).bind(next_badge.as_deref()).bind(kind).bind(target)
        .execute(&mut *tx).await.map_err(db_err)?;
    tx.commit().await.map_err(db_err)?;
    let recipients = account_audience(&state.pool, target, &[actor]).await;
    broadcast(&state.tx, recipients, serde_json::json!({
        "type": "badge_changed",
        "data": { "user_id": target, "kind": kind, "badge": next_badge }
    }));
    Ok(Json(serde_json::json!({ "ok": true, "badge": next_badge })))
}

#[derive(Deserialize)]
struct GrantBadgePayload {
    kind: String,
}

/// Выдача значка тестера — только администратором Belka. Пользователи не
/// могут запросить его самостоятельно (в отличие от артиста/спонсора).
async fn grant_user_badge(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(target): Path<i64>,
    Json(req): Json<GrantBadgePayload>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let (actor, _) = current_user(&headers, &state.pool).await?;
    if !is_admin(&state.pool, actor).await? {
        return Err(forbidden("Только администратор Belka"));
    }
    let kind = req.kind.trim();
    if kind != "tester" {
        return Err(bad_request("Такой значок нельзя выдать"));
    }
    let row: Option<(Option<String>,)> = sqlx::query_as("SELECT badge FROM users WHERE id = ?")
        .bind(target).fetch_optional(&state.pool).await.map_err(db_err)?;
    let Some((badge,)) = row else {
        return Err((StatusCode::NOT_FOUND, "Пользователь не найден".into()));
    };
    let next_badge = if badge.as_deref().unwrap_or_default().split('+').any(|value| value == kind) {
        badge
    } else {
        Some(match badge.as_deref() {
            Some(value) if !value.is_empty() => format!("{value}+{kind}"),
            _ => kind.to_string(),
        })
    };
    sqlx::query("UPDATE users SET badge = ? WHERE id = ?")
        .bind(next_badge.as_deref()).bind(target)
        .execute(&state.pool).await.map_err(db_err)?;
    let recipients = account_audience(&state.pool, target, &[actor]).await;
    broadcast(&state.tx, recipients, serde_json::json!({
        "type": "badge_changed",
        "data": { "user_id": target, "kind": kind, "badge": next_badge }
    }));
    Ok(Json(serde_json::json!({ "ok": true, "badge": next_badge })))
}

async fn delete_user_account(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(target): Path<i64>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let (actor, _) = current_user(&headers, &state.pool).await?;
    if actor == target {
        return Err(forbidden("Нельзя удалить собственный аккаунт этим способом"));
    }
    if !is_admin(&state.pool, actor).await? {
        return Err(forbidden("Только администратор Belka"));
    }
    purge_account(&state, actor, target, false).await
}

#[derive(Deserialize)]
struct DeleteMeInput {
    password: String,
    totp_code: Option<String>,
}

/// Полное удаление собственного аккаунта: пароль (и TOTP, если включён)
/// подтверждают намерение. Каскад — общий с админским удалением.
async fn delete_me(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<DeleteMeInput>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let (id, _) = current_user(&headers, &state.pool).await?;
    let (hash, totp_enabled, totp_secret): (String, i64, Option<String>) = sqlx::query_as(
        "SELECT password_hash, totp_enabled, totp_secret FROM users WHERE id = ?",
    ).bind(id).fetch_one(&state.pool).await.map_err(db_err)?;
    verify_password(req.password, hash).await?;
    if totp_enabled != 0 {
        let code = req.totp_code.unwrap_or_default();
        totp_step(&state, id, totp_secret.as_deref(), &code).await?;
    }
    purge_account(&state, id, id, true).await
}

async fn purge_account(
    state: &AppState, actor: i64, target: i64, self_delete: bool,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let recipients = account_audience(&state.pool, target, &[actor]).await;
    let dm_ids: Vec<i64> = sqlx::query_scalar(
        "SELECT c.id FROM conversations c JOIN conversation_members m ON m.conversation_id = c.id
         WHERE m.user_id = ? AND c.kind = 'dm'",
    ).bind(target).fetch_all(&state.pool).await.unwrap_or_default();
    purge_voice_for_conversations(&state, &dm_ids).await;
    // Голосовые удаляемого в групповых каналах: файл + строки. Делаем до
    // транзакции — delete_voice_row работает через отдельный pool.
    let group_voice: Vec<i64> = sqlx::query_scalar(
        "SELECT v.id FROM voice_messages v JOIN messages m ON m.id = v.message_id WHERE m.user_id = ?",
    ).bind(target).fetch_all(&state.pool).await.unwrap_or_default();
    for voice_id in group_voice { delete_voice_row(&state, voice_id).await; }
    let owned_channels: Vec<i64> = sqlx::query_scalar(
        "SELECT c.id FROM conversations c JOIN servers s ON s.id = c.server_id WHERE s.owner_id = ?",
    ).bind(target).fetch_all(&state.pool).await.unwrap_or_default();
    purge_voice_for_conversations(&state, &owned_channels).await;
    let mut tx = state.pool.begin_with("BEGIN IMMEDIATE").await.map_err(db_err)?;
    let row: Option<(String, i64)> = sqlx::query_as("SELECT username, is_admin FROM users WHERE id = ?")
        .bind(target).fetch_optional(&mut *tx).await.map_err(db_err)?;
    let Some((username, target_is_admin)) = row else {
        return Err((StatusCode::NOT_FOUND, "Пользователь не найден".into()));
    };
    if target_is_admin != 0 && !self_delete {
        return Err(forbidden("Аккаунт администратора нельзя удалить"));
    }
    let deleted_dm_ids: Vec<i64> = sqlx::query_scalar(
        "SELECT c.id FROM conversations c JOIN conversation_members m ON m.conversation_id = c.id
         WHERE m.user_id = ? AND c.kind = 'dm'",
    ).bind(target).fetch_all(&mut *tx).await.map_err(db_err)?;
    let member_servers: Vec<i64> = sqlx::query_scalar("SELECT server_id FROM server_members WHERE user_id = ?")
        .bind(target).fetch_all(&mut *tx).await.map_err(db_err)?;
    let owned_servers: Vec<i64> = sqlx::query_scalar("SELECT id FROM servers WHERE owner_id = ?")
        .bind(target).fetch_all(&mut *tx).await.map_err(db_err)?;

    if self_delete {
        // При самоудалении серверы владельца удаляются целиком вместе с
        // каналами, сообщениями и голосовыми файлами.
        for server_id in &owned_servers {
            for query in [
                "DELETE FROM message_reactions WHERE message_id IN (SELECT id FROM messages WHERE conversation_id IN (SELECT id FROM conversations WHERE server_id = ?))",
                "DELETE FROM conversation_invites WHERE conversation_id IN (SELECT id FROM conversations WHERE server_id = ?)",
                "DELETE FROM messages WHERE conversation_id IN (SELECT id FROM conversations WHERE server_id = ?)",
                "DELETE FROM voice_mutes WHERE conversation_id IN (SELECT id FROM conversations WHERE server_id = ?)",
                "DELETE FROM conversation_members WHERE conversation_id IN (SELECT id FROM conversations WHERE server_id = ?)",
                "DELETE FROM conversations WHERE server_id = ?",
                "DELETE FROM server_invites WHERE server_id = ?",
                "DELETE FROM server_roles WHERE server_id = ?",
                "DELETE FROM server_bans WHERE server_id = ?",
                "DELETE FROM server_members WHERE server_id = ?",
                "DELETE FROM servers WHERE id = ?",
            ] {
                sqlx::query(query).bind(server_id).execute(&mut *tx).await.map_err(db_err)?;
            }
        }
    } else {
        // Серверы удаляемого не удаляем вместе с ним: они принадлежат сообществу,
        // а не только аккаунту. Владение переходит действующему администратору.
        for server_id in &owned_servers {
            sqlx::query("UPDATE servers SET owner_id = ? WHERE id = ? AND owner_id = ?")
                .bind(actor).bind(server_id).bind(target).execute(&mut *tx).await.map_err(db_err)?;
            sqlx::query("DELETE FROM server_bans WHERE server_id = ? AND user_id = ?")
                .bind(server_id).bind(actor).execute(&mut *tx).await.map_err(db_err)?;
            sqlx::query(
                "INSERT INTO server_members (server_id, user_id, role, joined_at) VALUES (?, ?, 'owner', ?)
                 ON CONFLICT(server_id, user_id) DO UPDATE SET role = 'owner'",
            ).bind(server_id).bind(actor).bind(now_ts()).execute(&mut *tx).await.map_err(db_err)?;
            sqlx::query(
                "INSERT OR IGNORE INTO conversation_members (conversation_id, user_id)
                 SELECT id, ? FROM conversations WHERE server_id = ?",
            ).bind(actor).bind(server_id).execute(&mut *tx).await.map_err(db_err)?;
        }
    }
    sqlx::query("UPDATE server_invites SET created_by = ? WHERE created_by = ?")
        .bind(actor).bind(target).execute(&mut *tx).await.map_err(db_err)?;
    sqlx::query("UPDATE server_bans SET banned_by = ? WHERE banned_by = ?")
        .bind(actor).bind(target).execute(&mut *tx).await.map_err(db_err)?;
    for query in [
        "DELETE FROM server_bans WHERE user_id = ?",
        "DELETE FROM voice_mutes WHERE user_id = ?",
        "DELETE FROM message_limits WHERE user_id = ?",
        "DELETE FROM badge_requests WHERE user_id = ?",
        "DELETE FROM friend_requests WHERE from_user = ? OR to_user = ?",
        "DELETE FROM server_members WHERE user_id = ?",
    ] {
        sqlx::query(query).bind(target).execute(&mut *tx).await.map_err(db_err)?;
    }
    for id in &deleted_dm_ids {
        for query in [
            "DELETE FROM messages WHERE conversation_id = ?",
            "DELETE FROM voice_mutes WHERE conversation_id = ?",
            "DELETE FROM conversation_members WHERE conversation_id = ?",
            "DELETE FROM conversations WHERE id = ?",
        ] {
            sqlx::query(query).bind(id).execute(&mut *tx).await.map_err(db_err)?;
        }
    }
    // Реакции удаляемого и реакции на его сообщения; блокировки и приглашения.
    for query in [
        "DELETE FROM message_reactions WHERE user_id = ?",
        "DELETE FROM message_reactions WHERE message_id IN (SELECT id FROM messages WHERE user_id = ?)",
        "DELETE FROM user_blocks WHERE blocker_id = ? OR blocked_id = ?",
        "DELETE FROM conversation_invites WHERE inviter_id = ? OR invitee_id = ?",
    ] {
        sqlx::query(query).bind(target).execute(&mut *tx).await.map_err(db_err)?;
    }
    // Все живые токены удаляемого перестают действовать сразу.
    sqlx::query("UPDATE users SET auth_version = auth_version + 1 WHERE id = ?")
        .bind(target).execute(&mut *tx).await.map_err(db_err)?;
    sqlx::query("DELETE FROM messages WHERE user_id = ?")
        .bind(target).execute(&mut *tx).await.map_err(db_err)?;
    sqlx::query("DELETE FROM conversation_members WHERE user_id = ?")
        .bind(target).execute(&mut *tx).await.map_err(db_err)?;
    sqlx::query(
        "DELETE FROM conversations WHERE kind = 'group' AND NOT EXISTS (
             SELECT 1 FROM conversation_members m WHERE m.conversation_id = conversations.id)",
    ).execute(&mut *tx).await.map_err(db_err)?;
    sqlx::query("DELETE FROM messages WHERE conversation_id NOT IN (SELECT id FROM conversations)")
        .execute(&mut *tx).await.map_err(db_err)?;
    sqlx::query("DELETE FROM conversation_unreads WHERE user_id = ?")
        .bind(target).execute(&mut *tx).await.map_err(db_err)?;
    sqlx::query("DELETE FROM conversation_unreads WHERE conversation_id NOT IN (SELECT id FROM conversations)")
        .execute(&mut *tx).await.map_err(db_err)?;
    // Освобождаем место под следующий аккаунт с того же адреса.
    let deleted_ip: String = sqlx::query_scalar("SELECT created_ip FROM users WHERE id = ?")
        .bind(target).fetch_one(&mut *tx).await.unwrap_or_default();
    sqlx::query("DELETE FROM users WHERE id = ?")
        .bind(target).execute(&mut *tx).await.map_err(db_err)?;
    if !deleted_ip.is_empty() {
        sqlx::query("UPDATE registration_ips SET count = MAX(0, count - 1) WHERE ip = ?")
            .bind(&deleted_ip).execute(&mut *tx).await.map_err(db_err)?;
    }
    tx.commit().await.map_err(db_err)?;

    state.totp_attempts.lock().await.remove(&target);
    calls::remove_user(&state, target).await;
    let voice_rooms: Vec<i64> = {
        state.voice_users.lock().await.iter()
            .filter_map(|(id, users)| users.contains_key(&target).then_some(*id))
            .collect()
    };
    for id in voice_rooms {
        leave_voice_room(&state, target, id).await;
    }
    let mut server_ids: HashSet<i64> = member_servers.into_iter().collect();
    server_ids.extend(owned_servers);
    broadcast(&state.tx, recipients, serde_json::json!({
        "type": "account_deleted",
        "data": {
            "user_id": target,
            "username": username,
            "conversation_ids": deleted_dm_ids,
            "server_ids": server_ids.into_iter().collect::<Vec<_>>(),
        }
    }));
    Ok(Json(serde_json::json!({ "ok": true })))
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct DonationLinks {
    sbp: String,
    card: String,
    eur: String,
    usd: String,
}

#[derive(Serialize, Deserialize)]
struct DonationSettings {
    url: String,
    links: Option<DonationLinks>,
}

fn donation_link(value: &str) -> Result<String, (StatusCode, String)> {
    let url = value.trim();
    if url.is_empty() {
        return Ok(String::new());
    }
    let authority = url.strip_prefix("https://").unwrap_or("").split(['/', '?', '#']).next().unwrap_or("");
    let expanded = url.replace("{amount}", "100.25");
    if url.len() > 1000 || url.chars().any(char::is_whitespace) || url.contains(['\\', '@'])
        || authority.contains(['{', '}']) || expanded.contains(['{', '}'])
        || !expanded.parse::<axum::http::Uri>().ok().is_some_and(|uri|
            uri.scheme_str() == Some("https") && uri.host().is_some())
    {
        return Err(bad_request("Нужна полная HTTPS-ссылка. Метка {amount} допустима только после имени сайта."));
    }
    Ok(url.to_owned())
}

/// Настройки экземпляра Belka (лимиты), которые правит администратор Belka
/// в настройках клиента. Одна строка в instance_settings; кэш Live в AppState.
#[derive(Clone, Serialize, Deserialize)]
struct InstanceLimits {
    /// Лимит символов одного сообщения (клиент режет ввод именно по нему).
    message_limit: i64,
    /// Сообщений в беседе, после которых переписка очищается целиком (0 = выкл).
    history_limit: i64,
    /// Полная очистка всех сообщений каждую неделю (модуль history).
    weekly_clean: bool,
    /// Автообновление самого сервера с GitHub (внешний updater-скрипт читает
    /// маркер auto-update в каталоге данных; сервер пишет его при сохранении).
    auto_update: bool,
    /// Транспорт медиа звонков: "websocket" (релей сервера, по умолчанию)
    /// или экспериментальный "webrtc" (P2P у клиентов с поддержкой).
    /// Env BELKA_MEDIA_TRANSPORT, если задан, перекрывает настройку.
    media_transport: String,
    text_channels_limit: i64,
    voice_channels_limit: i64,
    voice_room_limit: i64,
    group_limit: i64,
    /// Голосовых сообщений в беседе, после чего старое удаляется (0 = выкл).
    voice_message_limit: i64,
}

impl Default for InstanceLimits {
    fn default() -> Self {
        Self {
            message_limit: 5000,
            history_limit: 0,
            weekly_clean: true,
            auto_update: true,
            media_transport: "websocket".to_string(),
            text_channels_limit: MAX_TEXT_CHANNELS,
            voice_channels_limit: MAX_VOICE_CHANNELS,
            voice_room_limit: VOICE_ROOM_CAPACITY as i64,
            group_limit: calls::GROUP_CAPACITY,
            voice_message_limit: 10,
        }
    }
}

async fn load_limits(pool: &SqlitePool) -> InstanceLimits {
    let _ = sqlx::query(
        "CREATE TABLE IF NOT EXISTS instance_settings (
            id INTEGER PRIMARY KEY CHECK(id=1),
            message_limit INTEGER NOT NULL DEFAULT 5000,
            history_limit INTEGER NOT NULL DEFAULT 0,
            weekly_clean INTEGER NOT NULL DEFAULT 1,
            text_channels_limit INTEGER NOT NULL DEFAULT 4,
            voice_channels_limit INTEGER NOT NULL DEFAULT 2,
            voice_room_limit INTEGER NOT NULL DEFAULT 20,
            group_limit INTEGER NOT NULL DEFAULT 20,
            auto_update INTEGER NOT NULL DEFAULT 1,
            media_transport TEXT NOT NULL DEFAULT 'websocket',
            voice_message_limit INTEGER NOT NULL DEFAULT 10
        )",
    )
    .execute(pool)
    .await;
    let _ = sqlx::query(
        "ALTER TABLE instance_settings ADD COLUMN auto_update INTEGER NOT NULL DEFAULT 1",
    )
    .execute(pool)
    .await;
    let _ = sqlx::query(
        "ALTER TABLE instance_settings ADD COLUMN media_transport TEXT NOT NULL DEFAULT 'websocket'",
    )
    .execute(pool)
    .await;
    let _ = sqlx::query("ALTER TABLE instance_settings ADD COLUMN voice_message_limit INTEGER NOT NULL DEFAULT 10")
        .execute(pool)
        .await;
    let _ = sqlx::query("INSERT OR IGNORE INTO instance_settings VALUES (1, 5000, 0, 1, 4, 2, 20, 20, 1, 'websocket', 10)")
        .execute(pool)
        .await;
    sqlx::query_as::<_, (i64, i64, i64, i64, i64, i64, i64, i64, String, i64)>(
        "SELECT message_limit, history_limit, weekly_clean, text_channels_limit, \
                voice_channels_limit, voice_room_limit, group_limit, auto_update, media_transport, \
                voice_message_limit \
         FROM instance_settings WHERE id=1",
    )
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
    .map(|(message_limit, history_limit, weekly_clean, text_channels_limit, voice_channels_limit, voice_room_limit, group_limit, auto_update, media_transport, voice_message_limit)| {
        InstanceLimits {
            message_limit,
            history_limit,
            weekly_clean: weekly_clean != 0,
            auto_update: auto_update != 0,
            text_channels_limit,
            voice_channels_limit,
            voice_room_limit,
            group_limit,
            media_transport,
            voice_message_limit,
        }
    })
    .unwrap_or_default()
}

async fn admin_settings_get(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<InstanceLimits>, (StatusCode, String)> {
    let (id, _) = current_user(&headers, &state.pool).await?;
    if !is_admin(&state.pool, id).await? {
        return Err(forbidden("Только администратор Belka"));
    }
    Ok(Json(state.limits.read().await.clone()))
}

async fn admin_settings_set(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<InstanceLimits>,
) -> Result<StatusCode, (StatusCode, String)> {
    let (id, _) = current_user(&headers, &state.pool).await?;
    if !is_admin(&state.pool, id).await? {
        return Err(forbidden("Только администратор Belka"));
    }
    let valid = (req.media_transport == "websocket" || req.media_transport == "webrtc")
        && (50..=100_000).contains(&req.message_limit)
        && (0..=100_000).contains(&req.history_limit)
        && (1..=100).contains(&req.text_channels_limit)
        && (1..=100).contains(&req.voice_channels_limit)
        && (2..=200).contains(&req.voice_room_limit)
        && (2..=500).contains(&req.group_limit)
        && (0..=100).contains(&req.voice_message_limit);
    if !valid {
        return Err(bad_request("Некорректные значения лимитов"));
    }
    sqlx::query(
        "INSERT INTO instance_settings VALUES (1, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT(id) DO UPDATE SET message_limit=excluded.message_limit,
            history_limit=excluded.history_limit, weekly_clean=excluded.weekly_clean,
            text_channels_limit=excluded.text_channels_limit,
            voice_channels_limit=excluded.voice_channels_limit,
            voice_room_limit=excluded.voice_room_limit, group_limit=excluded.group_limit,
            auto_update=excluded.auto_update, media_transport=excluded.media_transport,
            voice_message_limit=excluded.voice_message_limit",
    )
    .bind(req.message_limit)
    .bind(req.history_limit)
    .bind(req.weekly_clean as i64)
    .bind(req.text_channels_limit)
    .bind(req.voice_channels_limit)
    .bind(req.voice_room_limit)
    .bind(req.group_limit)
    .bind(req.auto_update as i64)
    .bind(&req.media_transport)
    .bind(req.voice_message_limit)
    .execute(&state.pool)
    .await
    .map_err(db_err)?;
    // Маркер для внешнего updater-а: 1/0 в каталоге данных (обновлятор от root его читает).
    let _ = tokio::fs::write(
        state.data_dir.join("auto-update"),
        if req.auto_update { "1" } else { "0" },
    )
    .await;
    *state.limits.write().await = req;
    Ok(StatusCode::NO_CONTENT)
}

async fn admin_cleanup_now(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let (id, _) = current_user(&headers, &state.pool).await?;
    if !is_admin(&state.pool, id).await? {
        return Err(forbidden("Только администратор Belka"));
    }
    let (messages, voice) = history::wipe_all_messages(&state).await;
    Ok(Json(serde_json::json!({ "ok": true, "messages": messages, "voice": voice })))
}

async fn donation_settings(State(state): State<AppState>, headers: HeaderMap)
    -> Result<Json<DonationSettings>, (StatusCode, String)> {
    current_user(&headers, &state.pool).await?;
    let (url, links): (String, String) = sqlx::query_as("SELECT url, payment_links FROM donation_settings WHERE id=1")
        .fetch_optional(&state.pool).await.map_err(db_err)?.unwrap_or_default();
    Ok(Json(DonationSettings { url, links: Some(serde_json::from_str(&links).unwrap_or_default()) }))
}

async fn set_donation(State(state): State<AppState>, headers: HeaderMap, Json(settings): Json<DonationSettings>)
    -> Result<StatusCode, (StatusCode, String)> {
    let (id, _) = current_user(&headers, &state.pool).await?;
    if !is_admin(&state.pool, id).await? { return Err(forbidden("Только администратор Belka")); }
    let url = donation_link(&settings.url)?;
    let links = if let Some(links) = settings.links {
        Some(serde_json::json!({
            "sbp": donation_link(&links.sbp)?,
            "card": donation_link(&links.card)?,
            "eur": donation_link(&links.eur)?,
            "usd": donation_link(&links.usd)?,
        }).to_string())
    } else {
        None
    };
    sqlx::query(
        "INSERT INTO donation_settings(id, url, payment_links) VALUES(1, ?, COALESCE(?, '{}'))
         ON CONFLICT(id) DO UPDATE SET url=excluded.url, payment_links=COALESCE(?, donation_settings.payment_links)",
    ).bind(url).bind(links.as_deref()).bind(links.as_deref()).execute(&state.pool).await.map_err(db_err)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize, Deserialize)]
struct PatchNote {
    id: i64,
    version: String,
    title: String,
    body: String,
    created_at: i64,
    updated_at: i64,
    updated_by: String,
}

#[derive(Deserialize)]
struct PatchNoteInput {
    #[serde(default)]
    version: String,
    #[serde(default)]
    title: String,
    body: String,
}

fn patch_note_clean(input: &PatchNoteInput) -> Result<(String, String, String), (StatusCode, String)> {
    let version = input.version.trim().chars().take(32).collect::<String>();
    let title = input.title.trim().chars().take(160).collect::<String>();
    let body = input.body.trim().chars().take(20000).collect::<String>();
    if body.is_empty() {
        return Err(bad_request("Текст патчноутов пустой"));
    }
    Ok((version, title, body))
}

async fn list_patch_notes(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<PatchNote>>, (StatusCode, String)> {
    current_user(&headers, &state.pool).await?;
    let rows: Vec<(i64, String, String, String, i64, i64, String)> = sqlx::query_as(
        // Сортировка по версии чисел, а не по id: сиды вставляются пачками,
        // и порядок id не совпадает с хронологией релизов (2.29 после 2.30).
        "SELECT id, version, title, body, created_at, updated_at, updated_by FROM patch_notes \
         ORDER BY CAST(SUBSTR(version, 1, INSTR(version, '.') - 1) AS INTEGER) DESC, \
                  CAST(SUBSTR(version, INSTR(version, '.') + 1) AS INTEGER) DESC, id DESC LIMIT 50",
    )
    .fetch_all(&state.pool)
    .await
    .map_err(db_err)?;
    Ok(Json(
        rows.into_iter()
            .map(|(id, version, title, body, created_at, updated_at, updated_by)| PatchNote {
                id,
                version,
                title,
                body,
                created_at,
                updated_at,
                updated_by,
            })
            .collect(),
    ))
}

async fn create_patch_note(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<PatchNoteInput>,
) -> Result<Json<PatchNote>, (StatusCode, String)> {
    let (id, username) = current_user(&headers, &state.pool).await?;
    if !is_admin(&state.pool, id).await? {
        return Err(forbidden("Только администратор Belka"));
    }
    let (version, title, body) = patch_note_clean(&input)?;
    let stamp = now_ts();
    let row_id = sqlx::query(
        "INSERT INTO patch_notes (version, title, body, created_at, updated_at, updated_by) VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(&version)
    .bind(&title)
    .bind(&body)
    .bind(stamp)
    .bind(stamp)
    .bind(&username)
    .execute(&state.pool)
    .await
    .map_err(db_err)?
    .last_insert_rowid();
    Ok(Json(PatchNote {
        id: row_id,
        version,
        title,
        body,
        created_at: stamp,
        updated_at: stamp,
        updated_by: username,
    }))
}

async fn update_patch_note(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(note_id): Path<i64>,
    Json(input): Json<PatchNoteInput>,
) -> Result<StatusCode, (StatusCode, String)> {
    let (id, username) = current_user(&headers, &state.pool).await?;
    if !is_admin(&state.pool, id).await? {
        return Err(forbidden("Только администратор Belka"));
    }
    let (version, title, body) = patch_note_clean(&input)?;
    // Пустая версия/заголовок при правке означают «не менять», а не стереть.
    let done = sqlx::query(
        "UPDATE patch_notes SET
           version = CASE WHEN ?1 <> '' THEN ?1 ELSE version END,
           title = CASE WHEN ?2 <> '' THEN ?2 ELSE title END,
           body = ?3, updated_at = ?4, updated_by = ?5
         WHERE id = ?6",
    )
    .bind(&version)
    .bind(&title)
    .bind(&body)
    .bind(now_ts())
    .bind(&username)
    .bind(note_id)
    .execute(&state.pool)
    .await
    .map_err(db_err)?;
    if done.rows_affected() == 0 {
        return Err((StatusCode::NOT_FOUND, "Патчноут не найден".into()));
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_patch_note(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(note_id): Path<i64>,
) -> Result<StatusCode, (StatusCode, String)> {
    let (id, _) = current_user(&headers, &state.pool).await?;
    if !is_admin(&state.pool, id).await? {
        return Err(forbidden("Только администратор Belka"));
    }
    let done = sqlx::query("DELETE FROM patch_notes WHERE id = ?")
        .bind(note_id).execute(&state.pool).await.map_err(db_err)?;
    if done.rows_affected() == 0 {
        return Err((StatusCode::NOT_FOUND, "Патчноут не найден".into()));
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn public_stats(
    State(state): State<AppState>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    // Кэш на 10 секунд: статистика витринная, а три COUNT(*) под скрипт-спамом
    // превращались в постоянную нагрузку на диск роутера.
    static STATS_CACHE: std::sync::OnceLock<Mutex<Option<(tokio::time::Instant, serde_json::Value)>>> =
        std::sync::OnceLock::new();
    let cache = STATS_CACHE.get_or_init(|| Mutex::new(None));
    let mut guard = cache.lock().await;
    if let Some((at, value)) = guard.as_ref() {
        if at.elapsed() < Duration::from_secs(10) {
            return Ok(Json(value.clone()));
        }
    }
    let users: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM users")
        .fetch_one(&state.pool)
        .await
        .map_err(db_err)?;
    let servers: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM servers")
        .fetch_one(&state.pool)
        .await
        .map_err(db_err)?;
    let messages: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM messages")
        .fetch_one(&state.pool)
        .await
        .map_err(db_err)?;
    let value = serde_json::json!({
        "users": users.0,
        "servers": servers.0,
        "messages": messages.0,
    });
    *guard = Some((tokio::time::Instant::now(), value.clone()));
    Ok(Json(value))
}

#[derive(Serialize)]
struct PublicServer {
    id: i64,
    name: String,
    owner_id: i64,
    owner_name: String,
    member_count: i64,
    created_at: i64,
    joined: bool,
}

// В Belka нет приватных серверов: список отдаёт все, вступить можно в любой.
async fn list_public_servers(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<PublicServer>>, (StatusCode, String)> {
    let (me_id, _) = current_user(&headers, &state.pool).await?;
    let rows: Vec<(i64, String, i64, String, i64, i64, i64)> = sqlx::query_as(
        "SELECT s.id, s.name, s.owner_id, COALESCE(NULLIF(o.display_name, ''), o.username, '—'),
                (SELECT COUNT(*) FROM server_members m WHERE m.server_id = s.id),
                s.created_at,
                EXISTS(SELECT 1 FROM server_members m WHERE m.server_id = s.id AND m.user_id = ?)
         FROM servers s LEFT JOIN users o ON o.id = s.owner_id
         ORDER BY s.created_at DESC",
    )
    .bind(me_id)
    .fetch_all(&state.pool)
    .await
    .map_err(db_err)?;
    Ok(Json(
        rows.into_iter()
            .map(|(id, name, owner_id, owner_name, member_count, created_at, joined)| {
                PublicServer {
                    id,
                    name,
                    owner_id,
                    owner_name,
                    member_count,
                    created_at,
                    joined: joined != 0,
                }
            })
            .collect(),
    ))
}

async fn join_public_server(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(server_id): Path<i64>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let (id, _) = current_user(&headers, &state.pool).await?;
    let mut tx = state.pool.begin_with("BEGIN IMMEDIATE").await.map_err(db_err)?;
    let count: Option<i64> = sqlx::query_scalar(
        "SELECT (SELECT COUNT(*) FROM server_members WHERE server_id = s.id) FROM servers s WHERE id = ?",
    )
    .bind(server_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(db_err)?;
    let count = count.ok_or((StatusCode::NOT_FOUND, "Сервер не найден".into()))?;
    let banned: Option<(i64,)> =
        sqlx::query_as("SELECT user_id FROM server_bans WHERE server_id = ? AND user_id = ?")
            .bind(server_id)
            .bind(id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(db_err)?;
    if banned.is_some() {
        return Err((StatusCode::FORBIDDEN, "Вы заблокированы на этом сервере".to_string()));
    }
    let exists: Option<(i64,)> =
        sqlx::query_as("SELECT user_id FROM server_members WHERE server_id = ? AND user_id = ?")
            .bind(server_id)
            .bind(id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(db_err)?;
    if exists.is_none() && count >= 64 {
        return Err((StatusCode::CONFLICT, "На сервере уже 64 участника".into()));
    }
    add_server_member(&mut tx, server_id, id).await?;
    tx.commit().await.map_err(db_err)?;
    if exists.is_none() {
        broadcast(
            &state.tx,
            conversation_members_of_server(&state.pool, server_id).await,
            serde_json::json!({ "type": "server_roster_changed", "data": { "server_id": server_id } }),
        );
    }
    Ok(Json(serde_json::json!({ "ok": true, "server_id": server_id })))
}

async fn add_server_member(
    db: &mut sqlx::SqliteConnection,
    server_id: i64,
    user_id: i64,
) -> Result<(), (StatusCode, String)> {
    sqlx::query(
        "INSERT OR IGNORE INTO server_members (server_id, user_id, role, role_id, joined_at)
         VALUES (?1, ?2, 'member',
                 (SELECT id FROM server_roles WHERE server_id = ?1 AND name = 'Участник'), ?3)",
    )
    .bind(server_id)
    .bind(user_id)
    .bind(now_ts())
    .execute(&mut *db)
    .await
    .map_err(db_err)?;
    sqlx::query(
        "INSERT OR IGNORE INTO conversation_members (conversation_id, user_id)
         SELECT id, ?2 FROM conversations WHERE server_id = ?1",
    )
    .bind(server_id)
    .bind(user_id)
    .execute(db)
    .await
    .map_err(db_err)?;
    Ok(())
}

async fn current_user(
    headers: &HeaderMap,
    pool: &SqlitePool,
) -> Result<(i64, String), (StatusCode, String)> {
    let (id, username, _) = authenticated_user(headers, pool).await?;
    Ok((id, username))
}

async fn authenticated_user(
    headers: &HeaderMap,
    pool: &SqlitePool,
) -> Result<(i64, String, i64), (StatusCode, String)> {
    let token = session_token(headers).ok_or((StatusCode::UNAUTHORIZED, "Нет токена".into()))?;
    user_from_token(&token, pool).await
}

fn session_token(headers: &HeaderMap) -> Option<String> {
    // У браузера единый источник сессии для HTTP и WebSocket.
    // Bearer остаётся для API-клиентов без cookie.
    cookie_token(headers).or_else(|| headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|auth| auth.strip_prefix("Bearer "))
        .filter(|token| !token.is_empty())
        .map(str::to_owned))
}

// Смена настроек 2FA увеличивает версию и отзывает ранее выданные токены.
async fn user_from_token(
    token: &str,
    pool: &SqlitePool,
) -> Result<(i64, String, i64), (StatusCode, String)> {
    let claims = decode_token(token)?;

    let id: i64 = claims
        .sub
        .parse()
        .map_err(|_| (StatusCode::UNAUTHORIZED, "Токен недействителен".to_string()))?;

    let digest = Sha256::digest(token.as_bytes());
    let row: Option<(i64, String, i64)> = sqlx::query_as(
        "SELECT id, username, auth_version FROM users WHERE id = ? AND auth_version = ?
         AND NOT EXISTS (SELECT 1 FROM revoked_sessions WHERE digest = ?)",
    )
    .bind(id)
    .bind(claims.version)
    .bind(digest.as_slice())
    .fetch_optional(pool)
    .await
    .map_err(db_err)?;

    match row {
        Some(row) => Ok(row),
        None => Err((
            StatusCode::UNAUTHORIZED,
            "Сеанс истёк. Войдите снова.".to_string(),
        )),
    }
}

// ============================================================
// Кука сессии
// ============================================================
// Browser clients use only the cookie. On the router the loopback HTTP
// backend sits behind tlswrap, so Secure is configured by the service.
const SESSION_COOKIE: &str = "belka_session";
const SESSION_MAX_AGE: i64 = 60 * 60 * 24;
const SESSION_EXPIRY_LEEWAY: i64 = 60; // JWT Validation::default()

fn session_cookie(token: &str) -> HeaderMap {
    cookie_header(token, SESSION_MAX_AGE)
}

fn cleared_cookie() -> HeaderMap {
    cookie_header("", 0)
}

fn cookie_header(token: &str, max_age: i64) -> HeaderMap {
    let mut headers = HeaderMap::new();
    let secure = if web::secure_cookies() { "; Secure" } else { "" };
    let value = format!("{SESSION_COOKIE}={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age={max_age}{secure}");
    if let Ok(header) = HeaderValue::from_str(&value) {
        headers.insert(SET_COOKIE, header);
    }
    headers
}

async fn rtc_config(headers: HeaderMap, State(state): State<AppState>) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let (user, _) = current_user(&headers, &state.pool).await?;
    let limits_now = state.limits.read().await.clone();
    // Пустой массив из deploy-юнитов означал «вообще без STUN/TURN» — WebRTC
    // не мог пересечь NAT и соединение вставало на десятки секунд.
    let mut ice = std::env::var("BELKA_ICE_SERVERS").ok()
        .and_then(|value| serde_json::from_str::<Vec<serde_json::Value>>(&value).ok())
        .filter(|rows| !rows.is_empty())
        .unwrap_or_else(|| vec![serde_json::json!({ "urls": "stun:stun.l.google.com:19302" })]);
    let host = if state.relay_tls && web::secure_cookies() {
        headers.get(axum::http::header::HOST).and_then(|host| host.to_str().ok())
    } else { None };
    ice.extend(voice_relay::ice_server(&state.relay, host, user));
    let media_transport = match std::env::var("BELKA_MEDIA_TRANSPORT").as_deref() {
        Ok("webrtc") => "webrtc",
        Ok("websocket") => "websocket",
        // Экспериментальный WebRTC включается администратором в настройках;
        // веб-клиент сам откатывается на websocket-релей, если WebRTC недоступен.
        _ if limits_now.media_transport == "webrtc" => "webrtc",
        _ => "websocket",
    };
    Ok(Json(serde_json::json!({ "iceServers": ice, "mediaTransport": media_transport,
        "voiceCapacity": limits_now.voice_room_limit, "weeklyHistory": limits_now.weekly_clean,
         "messageLimit": limits_now.message_limit, "groupCapacity": limits_now.group_limit,
         "historyLimit": limits_now.history_limit,
         "textChannelsLimit": limits_now.text_channels_limit,
         "voiceChannelsLimit": limits_now.voice_channels_limit,
         "autoUpdate": limits_now.auto_update,
         "bridgeWebRtcToWs": media_transport == "webrtc" })))
}

/// Токен из куки. Нужен там, где Authorization задать нельзя: WebSocket и
/// обычная навигация по странице.
/// Токен из куки. Нужен там, где Authorization задать нельзя: WebSocket и
/// обычная навигация по странице.
///
/// Имя куки сравниваем целиком, а не по префиксу: `strip_prefix` совпадает и на
/// `belka_session_old`, и на любом другом имени, начинающемся так же. Из-за
/// раннего `?` такая чужая кука обрывала разбор и настоящую сессию не находило —
/// человек с валидной кукой получал 401 и снова экран входа.
fn cookie_token(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(COOKIE)?.to_str().ok()?;
    raw.split(';').find_map(|part| {
        let (name, value) = part.trim().split_once('=')?;
        if name.trim() != SESSION_COOKIE {
            return None;
        }
        let value = value.trim();
        (!value.is_empty()).then(|| value.to_owned())
    })
}

fn random_invite_code() -> String {
    let mut bytes = [0u8; 12];
    OsRng.fill_bytes(&mut bytes);
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn now_ts() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

static DB_ERR_LAST: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
static DB_ERR_SUPPRESSED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn db_err(error: sqlx::Error) -> (StatusCode, String) {
    // Rate-limit: живые ошибки БД не должны флудить журнал каждую секунду.
    {
        use std::sync::atomic::Ordering;
        let now = now_ts();
        let last = DB_ERR_LAST.load(Ordering::Relaxed);
        if now - last >= 60
            && DB_ERR_LAST
                .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
        {
            let suppressed = DB_ERR_SUPPRESSED.swap(0, Ordering::Relaxed);
            if suppressed > 0 {
                eprintln!("Belka: database error: {error} (+{suppressed} suppressed)");
            } else {
                eprintln!("Belka: {error}");
            }
        } else {
            DB_ERR_SUPPRESSED.fetch_add(1, Ordering::Relaxed);
        }
    }
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        "Ошибка базы данных".to_string(),
    )
}

// Публикует событие в общий канал; WebSocket пересылает его только указанным пользователям.
type UserQueues = HashMap<i64, broadcast::Sender<Arc<str>>>;

#[derive(Clone, Default)]
struct Realtime(Arc<std::sync::Mutex<UserQueues>>);

impl Realtime {
    fn subscribe(&self, user: i64) -> broadcast::Receiver<Arc<str>> {
        self.0.lock().unwrap_or_else(|error| error.into_inner())
            .entry(user).or_insert_with(|| broadcast::channel(512).0).subscribe()
    }

    fn remove_idle(&self, user: i64) {
        let mut users = self.0.lock().unwrap_or_else(|error| error.into_inner());
        if users.get(&user).is_some_and(|queue| queue.receiver_count() == 0) {
            users.remove(&user);
        }
    }
}

fn broadcast(tx: &Realtime, mut recipients: Vec<i64>, event: serde_json::Value) {
    recipients.sort_unstable();
    recipients.dedup();
    let envelope: Arc<str> = format!("{{\"recipients\":{:?},\"event\":{}}}", recipients, event).into();
    let users = tx.0.lock().unwrap_or_else(|error| error.into_inner());
    for queue in recipients.iter().filter_map(|id| users.get(id)) {
        let _ = queue.send(envelope.clone());
    }
}

/// Записывает системное сообщение о звонке в личку/группу и рассылает его.
/// Для серверных каналов и голосовых приглашений не используется.
pub(crate) async fn record_call_system_message(
    state: &AppState,
    conversation_id: i64,
    system: SystemMessage,
    unread: bool,
) {
    let room: Option<(String, Option<i64>)> = sqlx::query_as(
        "SELECT kind, server_id FROM conversations WHERE id = ?",
    )
    .bind(conversation_id)
    .fetch_optional(&state.pool)
    .await
    .ok()
    .flatten();
    let Some((kind, server_id)) = room else { return };
    if server_id.is_some() || !matches!(kind.as_str(), "dm" | "group") {
        return;
    }
    if system.kind != "call" || !matches!(system.status.as_str(), "missed" | "ended") {
        return;
    }
    let marker = serde_json::json!({
        "belka_system": 1,
        "kind": system.kind,
        "status": system.status,
        "duration": system.duration,
        "caller_id": system.caller_id,
        "caller_name": system.caller_name,
        "group": system.group,
    });
    let created_at = now_ts();
    let result = sqlx::query(
        "INSERT INTO messages (conversation_id, user_id, payload, created_at) VALUES (?, 0, ?, ?)",
    )
    .bind(conversation_id)
    .bind(marker.to_string())
    .bind(created_at)
    .execute(&state.pool)
    .await;
    let Ok(result) = result else { return };
    let id = result.last_insert_rowid();
    let members: Vec<i64> = sqlx::query_scalar(
        "SELECT user_id FROM conversation_members WHERE conversation_id = ?",
    )
    .bind(conversation_id)
    .fetch_all(&state.pool)
    .await
    .unwrap_or_default();
    if unread {
        for member in &members {
            if *member == system.caller_id {
                continue;
            }
            let _ = sqlx::query(
                "INSERT INTO conversation_unreads (user_id, conversation_id, count) VALUES (?, ?, 1)
                 ON CONFLICT(user_id, conversation_id) DO UPDATE SET count = count + 1",
            )
            .bind(member)
            .bind(conversation_id)
            .execute(&state.pool)
            .await;
        }
    }
    let message = Message {
        id,
        conversation_id,
        user_id: 0,
        username: String::new(),
        display_name: String::new(),
        avatar_emoji: String::new(),
        badge: None,
        role_color: None,
        crypto_public_key: String::new(),
        payload: dummy_system_payload(),
        created_at,
        reactions: Vec::new(),
        system: Some(system),
    };
    broadcast(
        &state.tx,
        members,
        serde_json::json!({ "type": "message", "data": message }),
    );
}
