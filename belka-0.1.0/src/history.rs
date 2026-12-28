use super::*;
use serde_json::json;

const WEEK: i64 = 7 * 24 * 60 * 60;

pub async fn start(state: &AppState) -> Result<(), sqlx::Error> {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS weekly_history (
        id INTEGER PRIMARY KEY CHECK(id=1), next_at INTEGER NOT NULL, floor INTEGER NOT NULL
    )",
    )
    .execute(&state.pool)
    .await?;
    sqlx::query("INSERT OR IGNORE INTO weekly_history VALUES (1, ?, 0)")
        .bind(now_ts() + WEEK)
        .execute(&state.pool)
        .await?;
    clear_if_due(state).await?;
    let state = state.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(30));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut receipt_cleanup = tokio::time::interval(Duration::from_secs(3600));
        receipt_cleanup.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut last_error: Option<tokio::time::Instant> = None;
        loop {
            let result = tokio::select! {
                _ = tick.tick() => clear_if_due(&state).await,
                _ = receipt_cleanup.tick() => sqlx::query("DELETE FROM message_receipts WHERE created_at < ?")
                    .bind(now_ts() - WEEK).execute(&state.pool).await.map(|_| ()),
            };
            if let Err(error) = result {
                if last_error.is_none_or(|last| last.elapsed() >= Duration::from_secs(3600)) {
                    eprintln!("Belka: history/receipt cleanup: {error}");
                    last_error = Some(tokio::time::Instant::now());
                }
            }
        }
    });
    Ok(())
}

pub async fn wipe_all_messages(state: &AppState) -> (u64, u64) {
    let voice_ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM voice_messages")
        .fetch_all(&state.pool)
        .await
        .unwrap_or_default();
    for vid in &voice_ids {
        let _ = tokio::fs::remove_file(crate::voice_file_path(state, *vid)).await;
    }
    let _ = sqlx::query("DELETE FROM voice_message_listens").execute(&state.pool).await;
    let voice_deleted = sqlx::query("DELETE FROM voice_messages")
        .execute(&state.pool)
        .await
        .map(|r| r.rows_affected())
        .unwrap_or(0);
    let messages_deleted = sqlx::query("DELETE FROM messages")
        .execute(&state.pool)
        .await
        .map(|r| r.rows_affected())
        .unwrap_or(0);
    let floor: i64 = sqlx::query_scalar(
        "SELECT COALESCE(
        (SELECT seq FROM sqlite_sequence WHERE name='messages'), 0)+1",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap_or(0);
    let _ = sqlx::query("UPDATE weekly_history SET floor=? WHERE id=1")
        .bind(floor)
        .execute(&state.pool)
        .await;
    let users = state.online.lock().await.keys().copied().collect();
    broadcast(
        &state.tx,
        users,
        json!({ "type":"history_reset", "data":{
            "conversation_id": null, "first_id": floor, "weekly": true
        }}),
    );
    (messages_deleted, voice_deleted)
}

async fn clear_if_due(state: &AppState) -> Result<(), sqlx::Error> {
    // Недельная очистка выключается администратором в настройках экземпляра.
    let weekly_clean: Option<i64> = sqlx::query_scalar(
        "SELECT weekly_clean FROM instance_settings WHERE id=1",
    )
    .fetch_optional(&state.pool)
    .await?;
    if weekly_clean == Some(0) {
        return Ok(());
    }
    let now = now_ts();
    let next_at: i64 = sqlx::query_scalar("SELECT next_at FROM weekly_history WHERE id=1")
        .fetch_one(&state.pool)
        .await?;
    if next_at > now {
        return Ok(());
    }
    let mut tx = state.pool.begin_with("BEGIN IMMEDIATE").await?;
    let next_at: i64 = sqlx::query_scalar("SELECT next_at FROM weekly_history WHERE id=1")
        .fetch_one(&mut *tx)
        .await?;
    if next_at > now {
        return Ok(());
    }
    sqlx::query("UPDATE weekly_history SET next_at=? WHERE id=1")
        .bind(next_at + ((now - next_at) / WEEK + 1) * WEEK)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let _ = wipe_all_messages(state).await;
    Ok(())
}

pub async fn floor(pool: &SqlitePool) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("SELECT floor FROM weekly_history WHERE id=1")
        .fetch_one(pool)
        .await
}
