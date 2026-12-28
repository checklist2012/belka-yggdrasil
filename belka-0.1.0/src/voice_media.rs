//! Bounded binary relay for encrypted call media. The control socket issues a
//! ticket for its exact voice seat; replacing or leaving the seat revokes it.
use super::{AppState, cookie_token, user_from_token};
use axum::{
    body::Bytes,
    extract::{
        Path, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, StatusCode},
    response::Response,
};
use std::{collections::{HashMap, VecDeque}, sync::Arc, time::Duration};
use tokio::{
    sync::{Mutex, mpsc, watch},
    time::{Instant, interval, timeout},
};

type Channel = mpsc::Sender<(Instant, Bytes)>;

/// Две полосы на получателя: аудио (микрофон и звук экрана) никогда не
/// ждёт за видео. Раньше был один канал на 24 сообщения: пачка кадров
/// демки забивала его, и голос шёл с задержками и разрывами.
/// Видео — «последний кадр»: при просадке сети старые кадры не копятся
/// и не отправляются с опозданием, а сразу заменяются новым.
#[derive(Clone)]
pub struct Lanes {
    pub audio: Channel,
    cancel: watch::Sender<bool>,
    video: Arc<std::sync::Mutex<VecDeque<(Instant, Bytes)>>>,
    video_ready: mpsc::Sender<()>,
}

impl Lanes {
    fn push_video(&self, packet: Bytes) {
        let Ok(mut queue) = self.video.lock() else { return };
        if let Some(frame) = queue.iter_mut().find(|(_, frame)| frame[..HEADER] == packet[..HEADER]) {
            *frame = (Instant::now(), packet);
        } else {
            if queue.len() == 32 { queue.pop_front(); }
            queue.push_back((Instant::now(), packet));
        }
        let _ = self.video_ready.try_send(());
    }

    fn pop_video(&self) -> Option<Bytes> {
        let mut queue = self.video.lock().ok()?;
        while let Some((at, packet)) = queue.pop_front() {
            if at.elapsed() <= Duration::from_millis(250) {
                if !queue.is_empty() { let _ = self.video_ready.try_send(()); }
                return Some(packet);
            }
        }
        None
    }
}

pub type Clients = Arc<Mutex<HashMap<(i64, u64), Lanes>>>;
const HEADER: usize = 9; // i64 recipient (sender on return), then media kind
const MAX_PACKET: usize = 56 * 1024;
const MAX_BYTES_PER_SECOND: usize = 12 * 1024 * 1024;
const MAX_AUDIO_BYTES_PER_SECOND: usize = 1024 * 1024;

pub async fn upgrade(
    ws: WebSocketUpgrade,
    Path(room): Path<i64>,
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, (StatusCode, String)> {
    let token = cookie_token(&headers).ok_or((StatusCode::UNAUTHORIZED, "Нет токена".into()))?;
    let (user, _, _) = user_from_token(&token, &state.pool).await?;
    Ok(ws
        .max_message_size(MAX_PACKET)
        .max_frame_size(MAX_PACKET)
        .on_upgrade(move |socket| handle(socket, state, room, user, token)))
}

async fn handle(mut socket: WebSocket, state: AppState, room: i64, user: i64, token: String) {
    let Ok(Some(Ok(Message::Text(ticket)))) = timeout(Duration::from_secs(5), socket.recv()).await
    else {
        return;
    };
    let Ok(ticket) = data_encoding::HEXLOWER.decode(ticket.as_bytes()) else {
        return;
    };
    let seat = state
        .voice_users
        .lock()
        .await
        .get(&room)
        .and_then(|seats| seats.get(&user))
        .copied();
    let Some(seat) = seat.filter(|seat| !seat.reconnecting && seat.ticket.as_slice() == ticket)
    else {
        return;
    };
    let key = (room, seat.socket);
    let (audio_tx, mut audio_rx) = mpsc::channel(16);
    let (video_ready, mut video_rx) = mpsc::channel(1);
    let (cancel, mut cancelled) = watch::channel(false);
    let lanes = Lanes { audio: audio_tx.clone(), cancel, video: Arc::default(), video_ready };
    // A reconnect with the same valid ticket replaces its stale media socket.
    // The old socket is cancelled, never allowed to keep the seat occupied.
    if let Some(old) = state.voice_media.lock().await.insert(key, lanes.clone()) {
        old.cancel.send_replace(true);
    }

    if socket.send(Message::Text("ready".into())).await.is_ok() {
        let mut check = interval(Duration::from_secs(5));
        let mut roster = interval(Duration::from_millis(1000));
        roster.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut previous_roster = String::new();
        let mut last_roster = Instant::now();
        let mut last_current_check = Instant::now();
        let mut window = Instant::now();
        let mut bytes = 0usize;
        let mut audio_bytes = 0usize;
        loop {
            // Случайный выбор веток: аудио уже в отдельной дорожке и не
            // ждёт за видео, а biased тут голодал бы видео/входящие при
            // непрерывном потоке микрофона.
            tokio::select! {
                _ = cancelled.changed() => break,
                _ = roster.tick() => {
                    // Independent of the control roster: these peers have an
                    // authenticated, live media socket right now.
                    let peers = media_peers(&state, room, user).await;
                    if peers != previous_roster || last_roster.elapsed() >= Duration::from_secs(15) {
                        if !matches!(timeout(Duration::from_secs(2), socket.send(Message::Text(peers.clone().into()))).await, Ok(Ok(()))) { break; }
                        previous_roster = peers;
                        last_roster = Instant::now();
                    }
                }
                _ = check.tick() => {
                    // Пинг заодно детектит молча умерший клиентский сокет:
                    // без него место в комнате висело бы до TCP-таймаута.
                    if !is_current(&state, room, user, seat.ticket).await
                        || user_from_token(&token, &state.pool).await.is_err()
                        || !matches!(
                            timeout(Duration::from_secs(2), socket.send(Message::Ping(Default::default()))).await,
                            Ok(Ok(()))
                        )
                    {
                        break;
                    }
                }
                Some((queued_at, packet)) = audio_rx.recv() => {
                    if queued_at.elapsed() > Duration::from_millis(180) { continue; }
                    // Полную проверку билета делаем не чаще 250 мс: на слабом
                    // роутере лок HashMap на каждый пакет (50 аудио/сек) — лишняя
                    // работа на горячем пути. Отзыв билета всё равно ловит
                    // периодический чек выше и проверка отправителя в forward().
                    let stale = last_current_check.elapsed() >= Duration::from_millis(250);
                    if stale {
                        last_current_check = Instant::now();
                        if !is_current(&state, room, user, seat.ticket).await {
                            break;
                        }
                    }
                    if !matches!(timeout(Duration::from_secs(2), socket.send(Message::Binary(packet))).await, Ok(Ok(())))
                    {
                        break;
                    }
                }
                Some(()) = video_rx.recv(), if audio_rx.is_empty() => {
                    let Some(packet) = lanes.pop_video() else {
                        continue;
                    };
                    // Полную проверку билета делаем не чаще 250 мс: на слабом
                    // роутере лок HashMap на каждый пакет (50 аудио/сек) — лишняя
                    // работа на горячем пути. Отзыв билета всё равно ловит
                    // периодический чек выше и проверка отправителя в forward().
                    let stale = last_current_check.elapsed() >= Duration::from_millis(250);
                    if stale {
                        last_current_check = Instant::now();
                        if !is_current(&state, room, user, seat.ticket).await {
                            break;
                        }
                    }
                    if !matches!(timeout(Duration::from_secs(2), socket.send(Message::Binary(packet))).await, Ok(Ok(())))
                    {
                        break;
                    }
                }
                // Входящие — последними: непрерывный поток микрофона этого
                // же клиента иначе голодает доставку ему аудио и видео.
                incoming = socket.recv() => {
                    match incoming {
                        Some(Ok(Message::Binary(packet))) => {
                            if window.elapsed() >= Duration::from_secs(1) {
                                window = Instant::now();
                                bytes = 0;
                                audio_bytes = 0;
                            }
                            // Микрофон и звук демонстрации никогда не режем общим
                            // лимитом: перегруженная камера не должна глушить голос.
                            let kind = packet.get(8).copied().unwrap_or(255);
                            let audio = kind == 0 || kind == 3;
                            if audio {
                                audio_bytes += packet.len();
                                if audio_bytes > MAX_AUDIO_BYTES_PER_SECOND { continue; }
                            } else {
                                bytes += packet.len();
                            }
                            if audio || bytes <= MAX_BYTES_PER_SECOND {
                                forward(&state, room, user, seat.ticket, packet).await;
                            }
                        }
                        Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                        _ => break,
                    }
                }
            }
        }
    }
    let mut clients = state.voice_media.lock().await;
    if clients
        .get(&key)
        .is_some_and(|lanes| lanes.audio.same_channel(&audio_tx))
    {
        clients.remove(&key);
    }
}

async fn media_peers(state: &AppState, room: i64, user: i64) -> String {
    let rooms = state.voice_users.lock().await;
    let clients = state.voice_media.lock().await;
    let mut peers = rooms.get(&room).into_iter().flat_map(|seats| seats.iter())
        .filter(|(id, seat)| **id != user && !seat.reconnecting && clients.contains_key(&(room, seat.socket)))
        .map(|(id, seat)| format!("{}:{}", id, if seat.audio_hq { 1 } else { 0 }))
        .collect::<Vec<_>>();
    peers.sort_unstable();
    format!("peers:{}", peers.join(","))
}

async fn is_current(state: &AppState, room: i64, user: i64, ticket: [u8; 16]) -> bool {
    state
        .voice_users
        .lock()
        .await
        .get(&room)
        .and_then(|seats| seats.get(&user))
        .is_some_and(|seat| seat.ticket == ticket && !seat.reconnecting)
}

async fn forward(state: &AppState, room: i64, user: i64, ticket: [u8; 16], packet: Bytes) {
    if packet.len() <= HEADER + 12 + 16 || packet[8] > 3 {
        return;
    }
    if matches!(packet[8], 0 | 3) && packet.len() != 281 { return; }
    let target = i64::from_be_bytes(packet[..8].try_into().unwrap());
    if target == user {
        return;
    }
    // Снимок полос получателя под локами; сама отправка — уже без локов:
    // раньше try_reserve+send происходили внутри обоих мьютексов, и на демке
    // (11 кадров/с × зрители + 50 аудио/сек) это держало локи на горячем пути.
    let lanes = {
        let rooms = state.voice_users.lock().await;
        let Some(seats) = rooms.get(&room) else {
            return;
        };
        let Some(sender) = seats
            .get(&user)
            .filter(|seat| seat.ticket == ticket && !seat.reconnecting)
        else {
            return;
        };
        if (packet[8] == 0 || packet[8] == 3) && sender.admin_muted {
            return;
        }
        let Some(recipient) = seats.get(&target).filter(|seat| !seat.reconnecting) else {
            return;
        };
        let socket = recipient.socket;
        let clients = state.voice_media.lock().await;
        let Some(lanes) = clients.get(&(room, socket)) else {
            return;
        };
        lanes.clone()
    };
    let mut outbound = packet.to_vec();
    outbound[..8].copy_from_slice(&user.to_be_bytes());
    let outbound = Bytes::from(outbound);
    if packet[8] == 0 || packet[8] == 3 {
        // Аудио — в ограниченную очередь; при переполнении лучше потерять
        // новый пакет, чем копить задержку. Голос не ждёт видео.
        if let Ok(permit) = lanes.audio.try_reserve() {
            permit.send((Instant::now(), outbound));
        }
    } else {
        // Видео — только самый свежий кадр: старые не копятся в очереди
        // и не приходят с запозданием после просадки сети.
        lanes.push_video(outbound);
    }
}
