use super::*;
use axum::body::{Body, Bytes};

const MIB: i64 = 1024 * 1024;
const CHUNK: i64 = MIB / 2;
const MAX_FILE: i64 = 100 * MIB;
const OVERHEAD: i64 = 28;
const PENDING_SECONDS: i64 = 3600;
const DEFAULT_QUOTA: i64 = 256 * MIB;

pub(super) async fn init(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(
        "CREATE TABLE IF NOT EXISTS attachments (
             id INTEGER PRIMARY KEY AUTOINCREMENT,
             room INTEGER NOT NULL REFERENCES conversations(id) ON DELETE CASCADE,
             sender INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
             size INTEGER NOT NULL,
             expires INTEGER NOT NULL,
             message_id INTEGER UNIQUE REFERENCES messages(id) ON DELETE CASCADE
         );
         CREATE TABLE IF NOT EXISTS attachment_chunks (
             attachment INTEGER NOT NULL REFERENCES attachments(id) ON DELETE CASCADE,
             idx INTEGER NOT NULL,
             packet BLOB NOT NULL,
             PRIMARY KEY (attachment, idx)
         ) WITHOUT ROWID;",
    )
    .execute(pool)
    .await?;
    sqlx::query("DELETE FROM attachments WHERE message_id IS NULL AND expires <= ?")
        .bind(now_ts())
        .execute(pool)
        .await?;
    Ok(())
}

#[derive(Deserialize)]
pub(super) struct Start {
    size: i64,
}

pub(super) async fn start(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    Path(room): Path<i64>,
    Json(req): Json<Start>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    rate_guard("attachment", &headers, peer, 12).await?;
    let (sender, _) = current_user(&headers, &state.pool).await?;
    if !(0..=MAX_FILE).contains(&req.size) {
        return Err((StatusCode::PAYLOAD_TOO_LARGE, "Файл: до 100 МиБ".into()));
    }
    if !conversation_perms(&state.pool, room, sender)
        .await?
        .is_some_and(|p| p.send_messages)
    {
        return Err(forbidden("Нет права отправлять файлы"));
    }
    let quota = std::env::var("BELKA_ATTACHMENT_QUOTA_BYTES")
        .ok()
        .and_then(|value| value.parse::<i64>().ok())
        .filter(|&value| value >= 0)
        .unwrap_or(DEFAULT_QUOTA);
    let now = now_ts();
    let mut tx = state
        .pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(db_err)?;
    sqlx::query("DELETE FROM attachments WHERE message_id IS NULL AND expires <= ?")
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(db_err)?;
    // Include a minimum reservation per file for metadata and SQLite pages.
    let used: i64 = sqlx::query_scalar("SELECT COALESCE(SUM(size + 4096), 0) FROM attachments")
        .fetch_one(&mut *tx)
        .await
        .map_err(db_err)?;
    if quota.saturating_sub(used) < req.size + 4096 {
        tx.commit().await.map_err(db_err)?;
        return Err((
            StatusCode::INSUFFICIENT_STORAGE,
            "Хранилище вложений заполнено".into(),
        ));
    }
    let result =
        sqlx::query("INSERT INTO attachments (room, sender, size, expires) VALUES (?, ?, ?, ?)")
            .bind(room)
            .bind(sender)
            .bind(req.size)
            .bind(now + PENDING_SECONDS)
            .execute(&mut *tx)
            .await
            .map_err(db_err)?;
    tx.commit().await.map_err(db_err)?;
    Ok(Json(
        serde_json::json!({ "id": result.last_insert_rowid() }),
    ))
}

pub(super) async fn upload(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, idx)): Path<(i64, i64)>,
    body: Bytes,
) -> Result<StatusCode, (StatusCode, String)> {
    let (sender, _) = current_user(&headers, &state.pool).await?;
    if headers
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        != Some("application/vnd.belka.encrypted")
    {
        return Err((
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Вложение должно быть зашифровано".into(),
        ));
    }
    if !(0..MAX_FILE / CHUNK).contains(&idx) || body.len() > (CHUNK + OVERHEAD) as usize {
        return Err(bad_request("Некорректная часть вложения"));
    }
    let changes = sqlx::query(
        "INSERT INTO attachment_chunks (attachment, idx, packet)
         SELECT id, ?, ? FROM attachments
         WHERE id = ? AND sender = ? AND message_id IS NULL AND expires > ?
           AND ? < MAX(1, (size + ? - 1) / ?)
           AND ? = MIN(?, size - ? * ?) + ?
         ON CONFLICT(attachment, idx) DO UPDATE SET packet = excluded.packet",
    )
    .bind(idx)
    .bind(body.as_ref())
    .bind(id)
    .bind(sender)
    .bind(now_ts())
    .bind(idx)
    .bind(CHUNK)
    .bind(CHUNK)
    .bind(body.len() as i64)
    .bind(CHUNK)
    .bind(idx)
    .bind(CHUNK)
    .bind(OVERHEAD)
    .execute(&state.pool)
    .await
    .map_err(db_err)?;
    if changes.rows_affected() != 1 {
        return Err(bad_request("Некорректная часть или вложение недоступно"));
    }
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn download(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, idx)): Path<(i64, i64)>,
) -> Result<Response, (StatusCode, String)> {
    let (user, _) = current_user(&headers, &state.pool).await?;
    let room: i64 =
        sqlx::query_scalar("SELECT room FROM attachments WHERE id = ? AND message_id IS NOT NULL")
            .bind(id)
            .fetch_optional(&state.pool)
            .await
            .map_err(db_err)?
            .ok_or_else(missing)?;
    if conversation_perms(&state.pool, room, user).await?.is_none() {
        return Err(missing());
    }
    let packet: Vec<u8> = sqlx::query_scalar(
        "SELECT c.packet FROM attachment_chunks c
         JOIN attachments a ON a.id = c.attachment
         JOIN conversation_members m ON m.conversation_id = a.room AND m.user_id = ?
         WHERE c.attachment = ? AND c.idx = ? AND a.message_id IS NOT NULL",
    )
    .bind(user)
    .bind(id)
    .bind(idx)
    .fetch_optional(&state.pool)
    .await
    .map_err(db_err)?
    .ok_or_else(missing)?;
    Response::builder()
        .header("content-type", "application/octet-stream")
        .header("content-disposition", "attachment")
        .header("cache-control", "no-store")
        .header("x-content-type-options", "nosniff")
        .body(Body::from(packet))
        .map_err(|_| missing())
}

fn missing() -> (StatusCode, String) {
    (StatusCode::NOT_FOUND, "Вложение недоступно".into())
}

pub(super) async fn cancel(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<StatusCode, (StatusCode, String)> {
    let (user, _) = current_user(&headers, &state.pool).await?;
    sqlx::query("DELETE FROM attachments WHERE id = ? AND sender = ? AND message_id IS NULL")
        .bind(id)
        .bind(user)
        .execute(&state.pool)
        .await
        .map_err(db_err)?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn link(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    id: i64,
    room: i64,
    sender: i64,
    message: i64,
) -> Result<(), (StatusCode, String)> {
    let changes = sqlx::query(
        "UPDATE attachments SET message_id = ?
         WHERE id = ? AND room = ? AND sender = ? AND expires > ? AND message_id IS NULL
           AND (SELECT COUNT(*) FROM attachment_chunks WHERE attachment = ?) =
               MAX(1, (size + ? - 1) / ?)",
    )
    .bind(message)
    .bind(id)
    .bind(room)
    .bind(sender)
    .bind(now_ts())
    .bind(id)
    .bind(CHUNK)
    .bind(CHUNK)
    .execute(&mut **tx)
    .await
    .map_err(db_err)?;
    if changes.rows_affected() != 1 {
        return Err(bad_request(
            "Вложение не загружено полностью или уже отправлено",
        ));
    }
    Ok(())
}
