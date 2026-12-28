use super::*;
use serde_json::{Value, json};

pub const GROUP_CAPACITY: i64 = 20;
/// Слишком долгий grace заставлял web-script ждать минуту после обрыва,
/// пока voice_signal и медиа молча отбрасывались для reconnecting-пира.
pub const RECONNECT_GRACE: Duration = Duration::from_secs(30);

struct Call {
    since: tokio::time::Instant,
    active_since: Option<tokio::time::Instant>,
    answered: bool,
    owner: i64,
    group: bool,
    active: bool,
    audience: HashSet<i64>,
    participants: HashMap<i64, u64>,
}

#[derive(Clone, Default)]
pub struct Calls(Arc<Mutex<HashMap<i64, Call>>>);

fn event(state: &AppState, to: impl IntoIterator<Item = i64>, kind: &str, data: Value) {
    broadcast(
        &state.tx,
        to.into_iter().collect(),
        json!({ "type": kind, "data": data }),
    );
}

/// Системное embedded-сообщение о звонке в личке/группе (не от участника).
/// Для серверных голосовых каналов не вызывается: там звонков-бесед нет.
async fn emit_call_system(
    state: &AppState,
    conversation_id: i64,
    status: &str,
    duration: i64,
    caller_id: i64,
    group: bool,
    unread: bool,
) {
    let caller_name: String = sqlx::query_scalar(
        "SELECT COALESCE(NULLIF(display_name, ''), username) FROM users WHERE id = ?",
    )
    .bind(caller_id)
    .fetch_optional(&state.pool)
    .await
    .ok()
    .flatten()
    .unwrap_or_default();
    let system = crate::SystemMessage {
        kind: "call".into(),
        status: status.into(),
        duration: duration.max(0),
        caller_id,
        caller_name,
        group,
    };
    crate::record_call_system_message(state, conversation_id, system, unread).await;
}

async fn room(
    state: &AppState,
    id: i64,
    user: i64,
) -> Result<(bool, Option<String>), (StatusCode, String)> {
    let (kind, name): (String, Option<String>) = sqlx::query_as(
        "SELECT c.kind, c.name FROM conversations c JOIN conversation_members m
         ON c.id=m.conversation_id WHERE c.id=? AND c.server_id IS NULL AND m.user_id=?
         AND c.kind IN ('dm','group')",
    )
    .bind(id)
    .bind(user)
    .fetch_optional(&state.pool)
    .await
    .map_err(db_err)?
    .ok_or_else(|| forbidden("Эта переписка недоступна для звонка"))?;
    Ok((kind == "group", name))
}

pub async fn snapshot(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, (StatusCode, String)> {
    let (user, _) = current_user(&headers, &state.pool).await?;
    let calls = state.calls.0.lock().await;
    // Активные — как раньше; плюс ещё недозвоненные (ringing): без них звонящий,
    // перезагрузившийся/переподключившийся во время дозвона, терял исходящее
    // состояние, и accept собеседника уезжал в никуда — звонок «не соединялся».
    let active: Vec<_> = calls
            .iter()
            .filter(|(_, c)| c.audience.contains(&user) || c.owner == user)
            .map(|(&id, c)| (id, c.group, c.active, c.participants.contains_key(&user), c.owner))
            .collect();
    drop(calls);
    let mut rows = Vec::with_capacity(active.len());
    for (id, group, is_active, participating, owner) in active {
        let members = if group { voice_members(&state, id).await.unwrap_or_default() } else { Vec::new() };
        let owner_name: String = sqlx::query_scalar("SELECT username FROM users WHERE id=?")
            .bind(owner)
            .fetch_optional(&state.pool)
            .await
            .ok()
            .flatten()
            .unwrap_or_default();
        rows.push(json!({
            "id": id,
            "group": group,
            "active": is_active,
            "participating": participating,
            "outgoing": !is_active && owner == user,
            "incoming": !is_active && owner != user,
            "owner": owner,
            "owner_name": owner_name,
            "members": members,
        }));
    }
    Ok(Json(json!(rows)))
}

pub async fn command(
    socket: &mut WebSocket,
    state: &AppState,
    user: i64,
    socket_id: u64,
    joined: &mut HashSet<i64>,
    id: i64,
    kind: &str,
    data: &Value,
) {
    let result = match kind {
        "call_invite" => invite(state, id, user, socket_id).await,
        "call_accept" | "call_join" => {
            accept(state, id, user, socket_id, kind == "call_join").await
        }
        "call_decline" | "call_cancel" => {
            cancel(state, id, user, kind == "call_cancel").await;
            Ok(())
        }
        "call_end" => {
            joined.remove(&id);
            leave(state, id, user, None).await;
            Ok(())
        }
        "call_add" => {
            add(
                state,
                id,
                user,
                socket_id,
                data["username"].as_str().unwrap_or(""),
            )
            .await
        }
        _ => return,
    };
    if let Err((_, message)) = result {
        send_ws_event(
            socket,
            json!({ "type": "call_error", "data": {
                "conversation_id": id, "message": message, "action": kind
            }}),
        )
        .await;
    }
}

async fn invite(
    state: &AppState,
    id: i64,
    user: i64,
    socket: u64,
) -> Result<(), (StatusCode, String)> {
    let (group, title) = room(state, id, user).await?;
    if !group {
        direct_call_allowed(state, id, user).await?;
    }
    let audience = conversation_members(&state.pool, id)
        .await
        .into_iter()
        .collect::<HashSet<_>>();
    if !group && audience.len() != 2 {
        return Err(bad_request("Не найден собеседник для звонка"));
    }
    let username: String = sqlx::query_scalar("SELECT username FROM users WHERE id=?")
        .bind(user)
        .fetch_one(&state.pool)
        .await
        .map_err(db_err)?;
    let mut calls = state.calls.0.lock().await;
    if calls
        .values()
        .any(|call| call.participants.contains_key(&user))
    {
        return Err(bad_request("Сначала выйдите из текущего звонка"));
    }
    if calls.contains_key(&id) {
        return Err(bad_request("В этой переписке уже идёт звонок"));
    }
    let now = tokio::time::Instant::now();
    calls.insert(
        id,
        Call {
            since: now,
            active_since: group.then_some(now),
            answered: false,
            owner: user,
            group,
            active: group,
            audience: audience.clone(),
            participants: HashMap::from([(user, socket)]),
        },
    );
    if group {
        event(
            state,
            audience.iter().copied(),
            "call_available",
            json!({ "conversation_id": id, "group": true }),
        );
        event(
            state,
            [user],
            "call_accepted",
            json!({ "conversation_id": id }),
        );
    }
    event(
        state,
        audience.clone().into_iter().filter(|id| *id != user),
        "call_incoming",
        json!({
            "conversation_id": id, "caller_id": user, "caller_name": username, "group": group, "title": title
        }),
    );
    // Звоним всем, но предупреждаем инициатора, если кто-то уже в звонке.
    // Это не ошибка: набор продолжается, кнопки принять/отклонить работают.
    let busy: Vec<i64> = audience.iter().copied()
        .filter(|member| *member != user && calls.values().any(|call| call.participants.contains_key(member)))
        .collect();
    if !busy.is_empty() {
        event(state, [user], "call_busy", json!({
            "conversation_id": id,
            "message": "Пользователь уже в звонке — скорее всего, не ответит"
        }));
    }
    Ok(())
}

async fn accept(
    state: &AppState,
    id: i64,
    user: i64,
    socket: u64,
    resume: bool,
) -> Result<(), (StatusCode, String)> {
    let (group, _) = room(state, id, user).await?;
    if !group {
        direct_call_allowed(state, id, user).await?;
    }
    let mut calls = state.calls.0.lock().await;
    // Не выдёргиваем человека из идущего звонка: новый звонок просто
    // не принимается, текущий разговор продолжается.
    if calls.iter().any(|(other, call)| *other != id && call.participants.contains_key(&user)) {
        return Err(bad_request("Сначала выйдите из текущего звонка"));
    }
    let call = calls
        .get_mut(&id)
        .filter(|c| c.audience.contains(&user))
        .ok_or_else(|| bad_request("Звонок уже завершён"))?;
    if resume && !call.active {
        return Err(bad_request("Звонок ещё не начался"));
    }
    let room_limit = state.limits.read().await.voice_room_limit as usize;
    if !call.participants.contains_key(&user) && call.participants.len() >= room_limit {
        return Err(bad_request(&format!(
            "В звонке уже {room_limit} участников"
        )));
    }
    let notify_caller = !call.active && call.owner != user;
    if !call.active && !notify_caller {
        return Err(bad_request("Ожидаем ответа"));
    }
    call.participants.insert(user, socket);
    call.active = true;
    call.active_since.get_or_insert_with(tokio::time::Instant::now);
    if call.owner != user {
        call.answered = true;
    }
    // Остальные устройства этого же аккаунта: звонок уже принят с другого
    // устройства — входящий экран и рингтон там гасятся обработчиком события.
    // Отправившее устройство событие получит тоже, но проигнорирует (не incoming).
    event(
        state,
        [user],
        "call_accepted_elsewhere",
        json!({ "conversation_id": id }),
    );
    if notify_caller || (!resume && !group && call.owner != user) {
        event(
            state,
            [call.owner],
            "call_accepted",
            json!({ "conversation_id": id }),
        );
        event(
            state,
            call.audience.iter().copied(),
            "call_available",
            json!({ "conversation_id": id, "group": false }),
        );
    }
    Ok(())
}

async fn direct_call_allowed(
    state: &AppState,
    conversation_id: i64,
    user: i64,
) -> Result<(), (StatusCode, String)> {
    let peer: Option<i64> = sqlx::query_scalar(
        "SELECT other.user_id FROM conversation_members other
         JOIN conversations c ON c.id = other.conversation_id
         WHERE other.conversation_id = ? AND other.user_id != ?
           AND c.kind = 'dm' AND c.server_id IS NULL LIMIT 1",
    )
    .bind(conversation_id)
    .bind(user)
    .fetch_optional(&state.pool)
    .await
    .map_err(db_err)?;
    if let Some(peer) = peer {
        let blocked: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM user_blocks WHERE
             (blocker_id = ? AND blocked_id = ?) OR (blocker_id = ? AND blocked_id = ?))",
        )
        .bind(user)
        .bind(peer)
        .bind(peer)
        .bind(user)
        .fetch_one(&state.pool)
        .await
        .map_err(db_err)?;
        if blocked {
            return Err(forbidden("Звонки между этими пользователями отключены"));
        }
    }
    Ok(())
}

pub async fn bind(state: &AppState, id: i64, user: i64, socket: u64) -> bool {
    let mut calls = state.calls.0.lock().await;
    let Some(connection) = calls
        .get_mut(&id)
        .filter(|call| call.active)
        .and_then(|call| call.participants.get_mut(&user))
    else {
        return false;
    };
    *connection = socket;
    true
}

pub async fn membership_added(state: &AppState, id: i64, user: i64) {
    let mut calls = state.calls.0.lock().await;
    if let Some(call) = calls.get_mut(&id).filter(|call| call.group && call.active) {
        call.audience.insert(user);
        event(
            state,
            [user],
            "call_available",
            json!({ "conversation_id": id, "group": true }),
        );
    }
}

async fn cancel(state: &AppState, id: i64, user: i64, owner: bool) {
    let mut calls = state.calls.0.lock().await;
    if !calls
        .get(&id)
        .is_some_and(|c| !c.active && c.audience.contains(&user) && (c.owner == user) == owner)
    {
        return;
    }
    let call = calls.remove(&id).unwrap();
    let (caller_id, group) = (call.owner, call.group);
    event(
        state,
        call.audience.into_iter().filter(|other| *other != user),
        if owner {
            "call_cancelled"
        } else {
            "call_declined"
        },
        json!({ "conversation_id": id }),
    );
    // Звонок не был принят: для собеседника это пропущенный вызов.
    emit_call_system(state, id, "missed", 0, caller_id, group, true).await;
}

pub async fn leave(state: &AppState, id: i64, user: i64, socket: Option<u64>) {
    let (leavers, ended, audience, ended_meta) = {
        let mut calls = state.calls.0.lock().await;
        let Some(call) = calls.get_mut(&id) else {
            return;
        };
        let Some(&current_socket) = call.participants.get(&user) else {
            return;
        };
        if socket.is_some_and(|expected| expected != current_socket) {
            return;
        }
        let ended = !call.group || call.participants.len() == 1;
        if ended {
            let call = calls.remove(&id).unwrap();
            let duration = call
                .active_since
                .map(|started| started.elapsed().as_secs() as i64)
                .unwrap_or(0);
            let meta = if call.answered {
                Some(("ended", duration))
            } else {
                Some(("missed", 0))
            }
            .map(|(status, duration)| (status, duration, call.owner, call.group));
            (
                call.participants.into_keys().collect::<Vec<_>>(),
                true,
                call.audience,
                meta,
            )
        } else {
            call.participants.remove(&user);
            (vec![user], false, HashSet::new(), None)
        }
    };
    for participant in leavers {
        leave_voice_socket(
            state,
            participant,
            id,
            if participant == user { socket } else { None },
        )
        .await;
    }
    if ended {
        event(
            state,
            audience,
            "call_ended",
            json!({ "conversation_id": id }),
        );
        if let Some((status, duration, caller_id, group)) = ended_meta {
            emit_call_system(
                state,
                id,
                status,
                duration,
                caller_id,
                group,
                status == "missed",
            )
            .await;
        }
    } else {
        event(state, [user], "call_left", json!({ "conversation_id": id }));
    }
}

/// Убирает удаляемого пользователя из живых звонков: сначала завершает
/// его активные звонки обычным путём, затем снимает его из аудитории
/// оставшихся (ещё не начавшихся) и при необходимости отменяет их.
#[allow(dead_code)] // в clearnet-сборке удаление аккаунтов недоступно
pub async fn remove_user(state: &AppState, user: i64) {
    let participant_rooms = {
        let calls = state.calls.0.lock().await;
        calls.iter().filter_map(|(id, call)| {
            call.participants.get(&user).map(|socket| (*id, *socket))
        }).collect::<Vec<_>>()
    };
    for (id, socket) in participant_rooms {
        leave(state, id, user, Some(socket)).await;
    }

    let removed = {
        let mut calls = state.calls.0.lock().await;
        let mut removed = Vec::new();
        for id in calls.keys().copied().collect::<Vec<_>>() {
            let Some(call) = calls.get_mut(&id) else { continue };
            let was_owner = call.owner == user;
            let was_audience = call.audience.remove(&user);
            if was_audience && !call.active && (was_owner || !call.group) {
                removed.push((id, calls.remove(&id).unwrap()));
            }
        }
        removed
    };
    for (id, call) in removed {
        let (caller_id, group, answered) = (call.owner, call.group, call.answered);
        let duration = call
            .active_since
            .map(|started| started.elapsed().as_secs() as i64)
            .unwrap_or(0);
        event(
            state,
            call.audience.iter().copied(),
            if call.owner == user { "call_cancelled" } else { "call_declined" },
            json!({ "conversation_id": id }),
        );
        if answered {
            emit_call_system(state, id, "ended", duration, caller_id, group, false).await;
        } else {
            emit_call_system(state, id, "missed", 0, caller_id, group, true).await;
        }
    }
}

pub async fn expire_socket(state: &AppState, user: i64, socket: u64) {
    let rooms = state
        .calls
        .0
        .lock()
        .await
        .iter()
        .filter_map(|(id, call)| (call.participants.get(&user) == Some(&socket)).then_some(*id))
        .collect::<Vec<_>>();
    for id in rooms {
        leave(state, id, user, Some(socket)).await;
    }
}

async fn add(
    state: &AppState,
    id: i64,
    user: i64,
    socket: u64,
    username: &str,
) -> Result<(), (StatusCode, String)> {
    let (group, name) = room(state, id, user).await?;
    let (friend, display): (i64, String) = sqlx::query_as(
        "SELECT u.id, (SELECT username FROM users WHERE id=?1) FROM users u WHERE u.username=?2
         AND EXISTS (SELECT 1 FROM friend_requests f WHERE f.status='accepted' AND
         ((f.from_user=?1 AND f.to_user=u.id) OR (f.to_user=?1 AND f.from_user=u.id)))",
    )
    .bind(user)
    .bind(username.trim())
    .fetch_optional(&state.pool)
    .await
    .map_err(db_err)?
    .ok_or_else(|| bad_request("Приглашать в звонок можно друзей"))?;
    // Проверяем состояние звонка ДО записи в БД: иначе при ошибке
    // останутся осиротевшие группы и лишние строки участников.
    {
        let calls = state.calls.0.lock().await;
        let call = calls
            .get(&id)
            .filter(|c| c.active && c.participants.get(&user) == Some(&socket))
            .ok_or_else(|| forbidden("Сначала подключитесь к звонку"))?;
        if friend == user || call.participants.contains_key(&friend) {
            return Err(bad_request("Этот пользователь уже в звонке"));
        }
        let room_limit = state.limits.read().await.voice_room_limit.max(1) as usize;
        if call.participants.len() >= room_limit {
            return Err(bad_request(&format!("В звонке уже {room_limit} участников")));
        }
    }
    // Не держим глобальный лок звонков на время SQLite-транзакции:
    // иначе все остальные команды звонка встают в очередь записью.
    // Читаем лимит до BEGIN IMMEDIATE: чтение конфига внутри транзакции
    // держит WRITE-блокировку дольше, чем нужно, и парализует весь пул.
    let group_limit = state.limits.read().await.group_limit as usize;
    let mut tx = state
        .pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(db_err)?;
    let members: Vec<i64> =
        sqlx::query_scalar("SELECT user_id FROM conversation_members WHERE conversation_id=?")
            .bind(id)
            .fetch_all(&mut *tx)
            .await
            .map_err(db_err)?;
    // Участник беседы, которого добавляют в звонок, НЕ должен блокироваться:
    // ему нужно позвонить. Запрещаем только реальный лимит группы и случай,
    // когда его уже нет смысла добавлять в беседу (credits ниже).
    let already_member = members.contains(&friend);
    if !already_member && members.len() >= group_limit {
        return Err(bad_request(&format!(
            "Достигнут лимит участников беседы в {group_limit} человек"
        )));
    }
    let title = name.unwrap_or_else(|| format!("Группа · {display}"));
    let dest = if group {
        id
    } else {
        let new_id =
            sqlx::query("INSERT INTO conversations (name,kind,created_at) VALUES (?,'group',?)")
                .bind(&title)
                .bind(now_ts())
                .execute(&mut *tx)
                .await
                .map_err(db_err)?
                .last_insert_rowid();
        sqlx::query(
            "INSERT INTO conversation_members (conversation_id,user_id)
                     SELECT ?, user_id FROM conversation_members WHERE conversation_id=?",
        )
        .bind(new_id)
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(db_err)?;
        new_id
    };
    if !already_member {
        sqlx::query("INSERT INTO conversation_members (conversation_id,user_id) VALUES (?,?)")
            .bind(dest)
            .bind(friend)
            .execute(&mut *tx)
            .await
            .map_err(db_err)?;
    }
    tx.commit().await.map_err(db_err)?;
    let mut calls = state.calls.0.lock().await;
    let call = calls
        .get_mut(&id)
        .filter(|c| c.active && c.participants.get(&user) == Some(&socket))
        .ok_or_else(|| forbidden("Сначала подключитесь к звонку"))?;
    call.audience.insert(friend);
    if !group {
        let mut call = calls.remove(&id).unwrap();
        call.group = true;
        calls.insert(dest, call);
    }
    drop(calls);
    // Заголовок событий call_moved/call_incoming берём из сохранённого имени
    // беседы, а не из «Группа · имя»: иначе переименованная группа
    // отображается как «Группа и ник создателя».
    let saved_title: String = sqlx::query_scalar(
        "SELECT COALESCE(NULLIF(name, ''), ?) FROM conversations WHERE id = ?",
    )
    .bind(&title).bind(dest)
    .fetch_one(&state.pool).await.unwrap_or_else(|_| title.clone());

    let audience: std::collections::HashSet<i64> = members.iter().copied().chain([friend]).collect();
    event(
        state,
        audience,
        "conversation_created",
        json!({ "id": dest, "kind": "group" }),
    );
    if !group {
        for participant in &members {
            leave_voice_room(state, *participant, id).await;
        }
        event(
            state,
            members,
            "call_moved",
            json!({ "previous_id": id, "conversation_id": dest, "title": saved_title.clone() }),
        );
    }
    event(
        state,
        [friend],
        "call_available",
        json!({ "conversation_id": dest, "group": true }),
    );
    event(
        state,
        [friend],
        "call_incoming",
        json!({
            "conversation_id": dest, "group": true, "title": saved_title, "caller_id": user, "caller_name": display
        }),
    );
    Ok(())
}

/// Убираем забытые звонки: без TTL висящий входящий вызов живёт в карте
/// вечно, а вместе с ним — весь HashSet audience.
pub async fn reap_stale(state: &AppState, ttl: Duration) {
    let mut expired = Vec::new();
    {
        let mut calls = state.calls.0.lock().await;
        calls.retain(|id, call| {
            if !call.active && call.since.elapsed() > ttl {
                expired.push((*id, call.owner, call.group, call.audience.clone()));
                false
            } else {
                true
            }
        });
    }
    for (id, owner, group, audience) in expired {
        event(state, audience.into_iter().filter(|user| *user != owner),
            "call_cancelled", json!({ "conversation_id": id, "from_user": owner }));
        emit_call_system(state, id, "missed", 0, owner, group, true).await;
    }
}
