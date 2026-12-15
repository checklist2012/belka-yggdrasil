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
        loop {
            tick.tick().await;
            if let Err(error) = clear_if_due(&state).await {
                eprintln!("Belka: weekly history cleanup: {error}");
            }
        }
    });
    Ok(())
}

async fn clear_if_due(state: &AppState) -> Result<(), sqlx::Error> {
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
    let floor: i64 = sqlx::query_scalar(
        "SELECT COALESCE(
        (SELECT seq FROM sqlite_sequence WHERE name='messages'), 0)+1",
    )
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query("DELETE FROM messages")
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE weekly_history SET next_at=?, floor=? WHERE id=1")
        .bind(next_at + ((now - next_at) / WEEK + 1) * WEEK)
        .bind(floor)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let users = state.online.lock().await.keys().copied().collect();
    broadcast(
        &state.tx,
        users,
        json!({ "type":"history_reset", "data":{
            "conversation_id": null, "first_id": floor, "weekly": true
        }}),
    );
    Ok(())
}

pub async fn floor(pool: &SqlitePool) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("SELECT floor FROM weekly_history WHERE id=1")
        .fetch_one(pool)
        .await
}
