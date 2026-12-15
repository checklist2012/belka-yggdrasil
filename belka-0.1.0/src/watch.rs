use super::*;
use serde_json::{Value, json};
use std::time::{SystemTime, UNIX_EPOCH};

static NEXT_WATCH_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Default)]
pub struct Sessions(Arc<Mutex<HashMap<i64, Session>>>);

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "provider", rename_all = "lowercase")]
pub enum Video {
    Youtube {
        id: String,
    },
    Rutube {
        id: String,
        key: Option<String>,
    },
    Vkvideo {
        owner: i64,
        id: u64,
        hash: Option<String>,
    },
}

fn token(value: &str, min: usize, max: usize) -> bool {
    (min..=max).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

impl Video {
    fn valid(&self) -> bool {
        match self {
            Self::Youtube { id } => token(id, 11, 11),
            Self::Rutube { id, key } => {
                id.len() == 32
                    && id.bytes().all(|b| b.is_ascii_hexdigit())
                    && key.as_deref().is_none_or(|key| token(key, 1, 150))
            }
            Self::Vkvideo { owner, id, hash } => {
                *owner != 0 && *id > 0 && hash.as_deref().is_none_or(|hash| token(hash, 1, 128))
            }
        }
    }
}

struct Session {
    id: u64,
    host: i64,
    video: Video,
    position: f64,
    playing: bool,
    since: tokio::time::Instant,
}

impl Session {
    fn payload(&self) -> Value {
        json!({
            "id": self.id, "host": self.host, "video": self.video, "playing": self.playing,
            "position": self.position + if self.playing { self.since.elapsed().as_secs_f64() } else { 0.0 },
            "server_time": SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64
        })
    }
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "lowercase")]
pub enum Command {
    Load { video: Video },
    Sync { position: f64, playing: bool },
    Stop { session: Option<u64> },
}

pub async fn get_state(
    State(state): State<AppState>,
    Path(room): Path<i64>,
    headers: HeaderMap,
) -> Result<Json<Value>, (StatusCode, String)> {
    let (user, _) = current_user(&headers, &state.pool).await?;
    let seats = state.voice_users.lock().await;
    if !seats
        .get(&room)
        .and_then(|room| room.get(&user))
        .is_some_and(|seat| !seat.reconnecting)
    {
        return Err(forbidden("Подключитесь к звонку для совместного просмотра"));
    }
    let watch = state.watch.0.lock().await;
    Ok(Json(watch.get(&room).map_or(Value::Null, Session::payload)))
}

pub async fn change(
    State(state): State<AppState>,
    Path(room): Path<i64>,
    headers: HeaderMap,
    Json(command): Json<Command>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let (user, _) = current_user(&headers, &state.pool).await?;
    let seats = state.voice_users.lock().await;
    let members = seats
        .get(&room)
        .filter(|members| members.get(&user).is_some_and(|seat| !seat.reconnecting))
        .ok_or_else(|| forbidden("Подключитесь к звонку для совместного просмотра"))?;
    let mut watch = state.watch.0.lock().await;
    // Загрузить и остановить просмотр может только ведущий, а позицию и
    // паузу двигает любой участник звонка: если зритель нажал паузу или
    // перемотал в своём плеере, это должно синхронизировать всех, а не
    // упираться в «только ведущий».
    let host_only = !matches!(command, Command::Sync { .. });
    if host_only && watch.get(&room).is_some_and(|entry| entry.host != user) {
        return Err(forbidden("Управлять просмотром может ведущий"));
    }
    match command {
        Command::Load { video } if video.valid() => {
            watch.insert(
                room,
                Session {
                    id: NEXT_WATCH_ID.fetch_add(1, Ordering::Relaxed),
                    host: user,
                    video,
                    position: 0.0,
                    playing: false,
                    since: tokio::time::Instant::now(),
                },
            );
        }
        Command::Sync { position, playing } if (0.0..=604800.0).contains(&position) => {
            let entry = watch
                .get_mut(&room)
                .ok_or_else(|| bad_request("Просмотр не начат"))?;
            entry.position = position;
            entry.playing = playing;
            entry.since = tokio::time::Instant::now();
        }
        Command::Stop { session } => {
            if session.is_some() && watch.get(&room).map(|entry| entry.id) != session {
                return Ok(Json(watch.get(&room).map_or(Value::Null, Session::payload)));
            }
            watch.remove(&room);
        }
        _ => return Err(bad_request("Некорректная ссылка или время просмотра")),
    }
    let payload = watch.get(&room).map_or(Value::Null, Session::payload);
    publish(&state, room, members.keys().copied().collect(), &payload);
    Ok(Json(payload))
}

fn publish(state: &AppState, room: i64, users: Vec<i64>, payload: &Value) {
    broadcast(
        &state.tx,
        users,
        json!({ "type":"watch_changed", "data": { "conversation_id": room, "watch": payload } }),
    );
}

pub async fn left(state: &AppState, room: i64, user: i64) {
    let seats = state.voice_users.lock().await;
    let mut watch = state.watch.0.lock().await;
    if watch.get(&room).is_some_and(|entry| entry.host == user)
        && !seats
            .get(&room)
            .is_some_and(|members| members.contains_key(&user))
    {
        watch.remove(&room);
        let members = seats
            .get(&room)
            .into_iter()
            .flat_map(|room| room.keys().copied())
            .collect();
        publish(state, room, members, &Value::Null);
    }
}
