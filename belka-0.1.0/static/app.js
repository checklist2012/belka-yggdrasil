// ============================================================
// Belka — клиент чата
// ============================================================

const $ = (sel) => document.querySelector(sel);

// ============================================================
// Сессия браузера хранится в HttpOnly cookie.
// ============================================================
try { localStorage.removeItem('belka:token'); } catch (_) { /* хранилище отключено */ }
let rtcConfig = { iceServers: [], mediaTransport: 'websocket' };
let screenAudioTrack = null;


let activeConversationId = null;
let activeConversationKind = null;
let previousTextTitle = 'Выберите беседу';
let activeServerId = null;
let servers = [];
// Сигнатуры последних отрисованных списков: периодическая синхронизация
// не пересобирает DOM, если данные не менялись (меньше GC и лишних замыканий).
let serversSig = '';
let conversationsSig = '';
const conversationActivity = new Map();
let friendsSig = '';
let requestsSig = '';
let voiceAutoPlay = true;
let replyingTo = null;
const chatDrafts = new Map();
const messageRetries = new Map();
function messageRequestId() {
    return Array.from(crypto.getRandomValues(new Uint8Array(16)), b => b.toString(16).padStart(2, "0")).join("");
}
try { voiceAutoPlay = localStorage.getItem('belka:voice-autoplay') !== '0'; } catch (_) {}
function playNextVoiceAfter(currentId) {
    if (!voiceAutoPlay) return;
    const next = [...document.querySelectorAll('#messages .message[data-id]')]
        .filter((row) => Number(row.dataset.id) > Number(currentId))
        .find((row) => row.querySelector('.voice-card:not(.voice-played) .voice-play:not(:disabled)'));
    next?.querySelector('.voice-play')?.click();
}
let groupMembers = [];
let groupMembersFor = null;
let bulkRendering = false;
let cryptoSession = null;
let messageLoadId = 0;
let conversationGeneration = 0;
const liveMessages = new Map();
const olderMessages = new Map();
let hasOlderMessages = false;
let loadedEarlier = false;
let textMuteUntil = 0;
let textMuteTimer;
let historyFloor = 0;
let historyNoticeTimer;
let totpEnabled = false;
let totpChanging = false;
const sending = new Set();
const roleLabels = { owner: 'Владелец', admin: 'Администратор', member: 'Участник', banned: 'Заблокирован' };
let myId = null;
let ws = null;
let wsConnected = false;
let wsFailures = 0;
let backgroundSync = false;
let pollTimer = null;
let messagesRequest = null;
let socialSyncTimer = null;
let voiceConversationId = null;
let localVoiceStream = null;
const visualTracks = { camera: null, screen: null };
const mediaBusy = new Set();
const mediaSettings = { microphone: '', camera: '', output: '', screenAudio: '', noise: true, push: false };
let micMuted = false;
let deafened = false;
let voiceChannelView = null;
let voiceDestination = null;
let pttHeld = false;
let voicePeers = new Set();
let peerConnections = new Map();
let voiceJoining = false;
let voiceJoiningConversationId = null;
let voiceJoinGeneration = 0;
let voiceRosterTimer = null;
let outgoingMic = null;
function releaseOutgoingMic() {
    const pending = outgoingMic; outgoingMic = null;
    pending?.stream.then(stream => stream?.getTracks().forEach(track => track.stop()));
}
let callConversationId = null;
// Server id for a server voice-channel invite/call (null for DM/group calls).
let callServerId = null;
let callState = 'idle';
let availableCalls = new Map();
let restoreVoicePending = false;
let pendingVoiceLeave = null;
let incomingCall = null;
let callTimer = null;
let callStatusTimer = null;

// ============================================================
// WebRTC требует secure context
// ============================================================
// Браузер отдаёт микрофон только на https:// (или localhost). На http://
// getUserMedia падает, поэтому кнопка звонка не начинает вызов, а предлагает
// перейти на HTTPS-версию того же адреса. Порты — собственные порты Belka:
// внутренний HTTP 8081, публичный HTTPS 8443.

function callableNow() {
    return window.isSecureContext && !!navigator.mediaDevices?.getUserMedia;
}

function httpsUpgradeUrl() {
    const url = new URL(location.href);
    url.protocol = 'https:';
    // Порт HTTPS берём из конфигурации сервера (/rtc-config), а не хардкодим.
    if (url.port === '8081' || (url.port && Number(url.port) === Number(rtcConfig?.httpPort || 8081))) {
        const securePort = Number(rtcConfig?.httpsPort || 8443);
        url.port = securePort === 443 ? '' : String(securePort);
    }
    return url.toString();
}

function callLabel() {
    return $('#call-button .call-label');
}

// Показываем вход в HTTPS-версию там, где звонки физически невозможны.
function syncHttpsButtons() {
    const blocked = !callableNow();
    $('#https-upgrade').classList.toggle('hidden', !blocked || activeConversationKind !== 'dm' || callState !== 'idle');
}

function showHttpsUpgrade() {
    $('#https-upgrade').classList.remove('hidden');
    showTemporaryCallStatus('Звонки работают только по HTTPS');
}

async function ensureSecureContext() {
    if (callableNow()) return true;

    if (location.protocol === 'https:') {
        await BelkaUI.alert(
            'Для звонков нужен доверенный сертификат роутера и браузер с доступом к микрофону. '
            + 'Импортируйте ca.crt роутера в доверенные центры сертификации и откройте Belka заново.',
            { title: 'Микрофон недоступен' },
        );
        return false;
    }

    const agreed = await BelkaUI.confirm(
        'Микрофон и камера доступны по HTTPS. Если браузер не доверяет сертификату, '
        + 'импортируйте ca.crt роутера и попробуйте снова.',
        { title: 'Для звонка нужен HTTPS', okLabel: 'Открыть по HTTPS' },
    );
    if (!agreed) return false;
    location.replace(httpsUpgradeUrl());
    return false;
}

// ============================================================
// Работа с API
// ============================================================

async function api(path, method = 'GET', body = null) {
    const headers = {};
    if (body) headers['Content-Type'] = 'application/json';

    // Без таймаута fetch, начатый в момент обрыва сети, висит вечно —
    // из-за этого «Загрузка…» в чате никогда не сбрасывается.
    const controller = new AbortController();
    const timeout = setTimeout(() => controller.abort(), 8000);
    try {
        return await fetch(path, {
            method,
            headers,
            signal: controller.signal,
            body: body ? JSON.stringify(body) : null,
        });
    } finally {
        clearTimeout(timeout);
    }
}

async function errorText(res) {
    const text = await res.text();
    return text || 'Ошибка ' + res.status;
}

// ============================================================
// WebSocket (realtime-сообщения)
// ============================================================

function connectWs() {
    if (ws) return;

    const proto = location.protocol === 'https:' ? 'wss' : 'ws';
    setWsStatus('connecting');
    ws = new WebSocket(proto + '://' + location.host + '/ws');
    const socket = ws;

    ws.onopen = () => {
        if (ws !== socket) return;
        wsConnected = true;
        wsFailures = 0;
        setWsStatus('online');
        // Соединение работает — резервный опрос не нужен.
        stopPolling();
        loadMessages();
        loadServers().catch(() => {});
        BelkaDirectory.refresh();
        if (pendingVoiceLeave) {
            if (pendingVoiceLeave.user === myId) sendWsCommand(pendingVoiceLeave.command);
            pendingVoiceLeave = null;
        }
        refreshCalls();
        refreshMessageMute();
        if (voiceConversationId !== null && localVoiceStream) {
            BelkaVoice.resetActivity();
            sendVoiceJoin(voiceConversationId);
        } else restoreVoicePlace();
        renderVoiceUi();
    };

    ws.onmessage = (event) => {
        if (ws !== socket) return;
        try {
            const ev = JSON.parse(event.data);
            handleEvent(ev);
        } catch (e) {
            // Пришло не JSON — пропускаем.
        }
    };

    ws.onclose = () => {
        if (ws !== socket) return;
        ws = null;
        wsConnected = false;
        setWsStatus('offline');
        // Keep pending calls until their normal timer expires; refreshCalls reconciles lost accept events on reconnect.
        BelkaMedia.stop();
        closeVoicePeers();
        voicePeers.clear();
        if (voiceConversationId !== null) {
            setVoiceStatus('Переподключение к голосу…');
        }
        renderVoiceUi();
        // Пока WebSocket не восстановился, подтягиваем сообщения опросом.
        if (cryptoSession) {
            startPolling();
            const retryDelay = Math.min(30000, 1000 * 2 ** Math.min(wsFailures++, 5)) + Math.random() * 500;
            setTimeout(async () => {
                if (totpChanging || ws || !cryptoSession) return;
                try {
                    // Проверка сессии не должна вечно блокировать reconnect:
                    // при полуоткрытом соединении /me висит, и звонок «не встаёт».
                    const me = await Promise.race([
                        api('/me'),
                        new Promise((resolve) => setTimeout(() => resolve(null), 3000)),
                    ]);
                    if (me?.status === 401) {
                        await logout();
                        $('#login-error').textContent = 'Сеанс завершён. Войдите снова.';
                        return;
                    }
                } catch {
                    // При обрыве сети переподключение повторится.
                }
                connectWs();
            }, retryDelay);
        }
    };

    ws.onerror = () => {
        setWsStatus('offline');
    };
}

// Точка рядом с именем показывает и соединение, и выбранное присутствие.
// Присутствие хранится здесь, чтобы переподключение не сбрасывало его.
let connectionState = 'connecting';
let presenceState = 'online';

function refreshStatusDot() {
    const el = $('#ws-status');
    if (!el) return;
    const effective = connectionState === 'offline' ? 'offline'
        : connectionState === 'connecting' ? 'connecting'
        : presenceState;
    el.className = 'ws-status ' + effective;
    el.title = {
        online: 'Соединение установлено — сообщения приходят мгновенно',
        dnd: 'Не беспокоить — уведомления приглушены',
        invisible: BelkaI18n.t('Невидимка — другие видят вас не в сети'),
        offline: 'Соединение потеряно — обновление каждые 2 сек',
        connecting: 'Подключение…',
    }[effective] || '';
}

function setWsStatus(status) {
    connectionState = status;
    refreshStatusDot();
}

// Резервный режим: опрос раз в 3 секунды, если WebSocket недоступен.
function startPolling() {
    if (pollTimer) return;
    pollTimer = setInterval(async () => {
        if (document.hidden || wsConnected || backgroundSync) return;
        backgroundSync = true;
        try {
            await Promise.allSettled([loadRequests(), loadFriends(),
                activeConversationId !== null && !messagesRequest ? loadMessages() : Promise.resolve()]);
        } finally { backgroundSync = false; }
    }, 5000);
}

function stopPolling() {
    if (pollTimer) {
        clearInterval(pollTimer);
        pollTimer = null;
    }
}

// Обрабатывает событие реального времени, пришедшее по WebSocket.
function handleEvent(ev) {
    switch (ev.type) {
        case 'call_invite':
            // Звонок на сервере — такой же входящий вызов, как обычный:
            // экран «тебе звонят», рингтон и кнопки принять/отклонить.
            receiveIncomingCall({
                conversation_id: ev.data.voice_conversation_id,
                caller_name: ev.data.inviter_name || BelkaI18n.t('Участник сервера'),
                title: ev.data.channel_name,
                group: true,
                server_invite_id: ev.data.invite_id,
                server_id: ev.data.server_id,
            });
            break;
        case 'call_invite_accepted':
            toast(BelkaI18n.t('Приглашение в звонок принято'));
            break;
        case 'call_declined':
            toast(BelkaI18n.t('Приглашение в звонок отклонено'));
            break;
        case 'presence':
            // Сервер рассылает presence и на свои  устройства: точка в панели
            // должна меняться даже если статус выставлен в другой вкладке.
            const uid = Number(ev.data.user_id);
            const raw = ev.data.raw_status || ev.data.status;
            if (uid === Number(myId)) {
                if (raw) {
                    presenceState = raw;
                    if (myProfile) myProfile.presence_status = presenceState;
                    refreshStatusDot();
                }
            } else {
                BelkaDirectory.presence(uid, ev.data.online, ev.data.status);
            }
            // Панель «Участники» живёт в BelkaDirectory — без этого статус
            // оставался прежним до перезагрузки списка.
            BelkaDirectory.serverPresence(uid, ev.data.online, raw);
            break;
        case 'message_reactions':
            if (ev.data.conversation_id === activeConversationId) {
                const row = [...$('#messages').children].find((el) => Number(el.dataset.id) === ev.data.message_id);
                if (row) api(`/conversations/${activeConversationId}/messages/${ev.data.message_id}/reactions`)
                    .then((res) => res.ok ? res.json() : [])
                    .then((reactions) => renderMessageReactions(row, reactions));
            }
            break;
        case 'badge_reviewed':
            loadProfile();
            toast(ev.data.approved ? (ev.data.kind === 'sponsor' ? 'Значок спонсора выдан' : 'Значок артиста выдан') : 'Заявка на значок отклонена');
            break;
        case 'badge_changed':
            if (ev.data.user_id === myId) loadProfile();
            loadFriends();
            loadConversations();
            loadServers().catch(() => {});
            BelkaDirectory.refresh();
            if (activeConversationId !== null) loadMessages();
            break;
        case 'account_deleted':
            if (ev.data.user_id === myId) {
                toast('Аккаунт удалён администратором');
                logout();
            } else {
                if (ev.data.conversation_ids?.includes(activeConversationId)
                    || ev.data.conversation_ids?.includes(voiceConversationId)) selectHome();
                loadConversations();
                loadFriends();
                loadRequests();
                loadServers().catch(() => {});
                BelkaDirectory.refresh();
                if (activeConversationId !== null && !ev.data.conversation_ids?.includes(activeConversationId)) loadMessages();
            }
            break;
        case 'history_reset':
            if (activeConversationId !== null && (ev.data.conversation_id === null || ev.data.conversation_id === activeConversationId)) {
                historyFloor = Math.max(historyFloor, ev.data.first_id);
                for (const id of liveMessages.keys()) if (id < historyFloor) liveMessages.delete(id);
                for (const id of olderMessages.keys()) if (id < historyFloor) olderMessages.delete(id);
                if (ev.data.weekly) loadedEarlier = false;
                for (const row of $('#messages').children) {
                    if (Number(row.dataset.id) < historyFloor) row.classList.add('expired-message');
                }
                $('#messages').querySelectorAll('.expired-message').forEach((row) => row.remove());
                showHistoryNotice();
                loadMessages();
            }
            break;
        case 'message_muted':
            setMessageMute(ev.data.seconds);
            break;
        case 'voice_presence':
            if (availableCalls.has(ev.data.conversation_id)) {
                availableCalls.get(ev.data.conversation_id).members = ev.data.members;
                if (voiceConversationId !== ev.data.conversation_id && activeConversationId === ev.data.conversation_id) {
                    renderCallUi();
                }
            }
            BelkaVoice.presence(ev.data);
            if (ev.data.conversation_id === voiceConversationId) {
                const current = new Set(ev.data.members.filter(m => !m.reconnecting && Number(m.user_id) !== Number(myId)).map(m => Number(m.user_id)));
                for (const id of peerConnections.keys()) if (!current.has(id)) closeVoicePeer(id);
                voicePeers = current;
                for (const id of current) if (!peerConnections.has(id)) connectVoicePeer(id, myId > id);
                if (!BelkaMedia.enabled() && typeof BelkaRtc !== 'undefined') BelkaRtc.onRoster([...current]);
            }
            break;
        case 'voice_speaking':
            // Лёгкое событие говорящего вместо полного ростера на каждый чих.
            BelkaVoice.speaking(ev.data.conversation_id, ev.data.user_id, ev.data.speaking === true);
            break;
        case 'message': {
            conversationActivity.set(ev.data.conversation_id, ev.data.created_at || Date.now() / 1000);
            // Сервер присылает поле user_id (не from_user): старая проверка
            // сравнивала undefined и проигрывала звук даже на своём сообщении
            // в личке, группе и текстовом канале.
            const sender = Number(ev.data.user_id ?? ev.data.from_user);
            // Системные сообщения о звонках: звук и уведомление только для
            // пропущенного звонка у вызываемого; завершённый звонок не «новое
            // сообщение» и не должен пищать у всех участников.
            const systemCall = ev.data.system && ev.data.system.kind === 'call' ? ev.data.system : null;
            const notify = systemCall
                ? systemCall.status === 'missed' && Number(systemCall.caller_id) !== Number(myId)
                : Number.isFinite(sender) && sender !== Number(myId);
            if (notify) {
                BelkaSounds.notify();
                showMessageNotification(ev.data, systemCall);
            }
            // Новое сообщение — показываем, если его беседа открыта.
            if (ev.data.conversation_id === activeConversationId) {
                appendLiveMessage(ev.data);
                // Открытая беседа считается прочитанной: иначе сервер копил бы
                // непрочитанные даже за сообщения, которые ты уже видишь.
                markActiveConversationRead();
            } else {
                void loadConversations();
            }
            break;
        }

        case 'voice_deleted': {
            for (const card of document.querySelectorAll(`.voice-card[data-voice-id="${ev.data.voice_id}"]`)) card.remove();
            break;
        }

        case 'nickname_changed': {
            // Ник обновляется у всех сразу: сервер рассылает событие.
            const uid = Number(ev.data.user_id);
            if (uid === Number(myId) && myProfile) myProfile.display_name = ev.data.nickname;
            for (const message of liveMessages.values()) {
                if (Number(message.user_id) === uid) message.display_name = ev.data.nickname;
            }
            conversationsSig = '';
            friendsSig = '';
            requestsSig = '';
            serversSig = '';
            groupMembersFor = null;
            groupMembers = [];
            void loadConversations();
            void loadFriends();
            void loadProfile?.();
            break;
        }

        case 'message_deleted':
            // Голосовое дослушано (или отменено автором): сервер удалил само
            // сообщение — убираем пузырёк из открытого чата сразу.
            if (ev.data.conversation_id === activeConversationId && ev.data.message_id) {
                document.querySelector(`.message[data-id="${ev.data.message_id}"]`)?.remove();
            }
            break;

        case 'friend_request':
            // Звук только для входящей заявки, не для своей же отправленной.
            if (Number(ev.data.to_user) === Number(myId)) {
                BelkaSounds.notify();
                loadRequests();
            }
            break;
        case 'room_invite':
            loadRoomInvites();
            break;

        case 'friend_accepted':
            // Нашу заявку приняли — обновляем заявки и список друзей.
            if (ev.data.from_user === myId || ev.data.to_user === myId) {
                loadRequests();
                loadFriends();
            }
            break;

        case 'friend_declined':
            // Нашу заявку отклонили — обновляем заявки.
            if (ev.data.from_user === myId) loadRequests();
            break;

        case 'friend_removed':
            // Нас удалили из друзей — обновляем список друзей.
            if (ev.data.from_user === myId || ev.data.to_user === myId) {
                loadFriends();
            }
            break;

        case 'conversation_deleted':
            if (ev.data.conversation_id === activeConversationId || ev.data.conversation_id === voiceConversationId) {
                if (ev.data.conversation_id === voiceConversationId) leaveVoiceChat(false);
                selectHome();
            }
            loadConversations();
            break;

        case 'conversation_created':
            // Собеседник открыл новую личную переписку.
            loadConversations();
            break;

        case 'server_membership_changed':
            if (ev.data.removed_channels.includes(voiceConversationId)
                || ev.data.removed_channels.includes(voiceJoiningConversationId)) leaveVoiceChat(false);
            if (ev.data.removed_channels.includes(activeConversationId)) selectHome();
            loadServers().catch(() => {});
            break;

        case 'server_roster_changed':
            loadServers().catch(() => {});
            BelkaDirectory.refresh();
            break;
        case 'member_role_changed':
            BelkaDirectory.refresh();
            break;

        case 'voice_roster':
            if (ev.data.conversation_id === voiceConversationId) {
                clearTimeout(voiceRosterTimer);
                if (activeServerId !== null && callConversationId !== voiceConversationId) {
                    try { sessionStorage.setItem('belka:voice-place', JSON.stringify({
                        user: myId, id: voiceConversationId, server: activeServerId,
                    })); } catch (_) {}
                }
                voicePeers = new Set(ev.data.users);
                for (const id of peerConnections.keys()) if (!voicePeers.has(id)) closeVoicePeer(id);
                if (BelkaMedia.enabled()) BelkaMedia.join(voiceConversationId, ev.data.media_ticket);
                if (rtcConfig?.mediaTransport === 'webrtc' && !BelkaMedia.enabled() && typeof BelkaRtc !== 'undefined') {
                    BelkaRtc.start(voiceConversationId, localVoiceStream, myId, sendWsCommand);
                    BelkaRtc.onRoster([...voicePeers]);
                }
                for (const peerId of voicePeers) {
                    // Договорённое правило: участник с большим id начинает offer.
                    connectVoicePeer(peerId, myId > peerId);
                }
                renderVoiceUi();
            }
            break;

        case 'voice_user_joined':
            if (ev.data.conversation_id === voiceConversationId) {
                const peerId = ev.data.user_id;
                voicePeers.add(peerId);
                if (rtcConfig?.mediaTransport === 'webrtc' && !BelkaMedia.enabled() && typeof BelkaRtc !== 'undefined') {
                    BelkaRtc.start(voiceConversationId, localVoiceStream, myId, sendWsCommand);
                    BelkaRtc.onRoster([...voicePeers]);
                }
                // Тот же tie-breaker, что и при получении roster:
                // клиент с большим id всегда создаёт offer.
                connectVoicePeer(peerId, myId > peerId);
                renderVoiceUi();
            }
            break;

        case 'voice_user_left':
            if (ev.data.conversation_id === voiceConversationId) {
                voicePeers.delete(ev.data.user_id);
                if (rtcConfig?.mediaTransport === 'webrtc' && !BelkaMedia.enabled() && typeof BelkaRtc !== 'undefined') {
                    BelkaRtc.remove(ev.data.user_id);
                }
                closeVoicePeer(ev.data.user_id);
                renderVoiceUi();
            }
            break;

        case 'voice_signal':
            if (ev.data.conversation_id === voiceConversationId) {
                if (ev.data.signal?.rtc && rtcConfig?.mediaTransport === 'webrtc'
                    && !BelkaMedia.enabled()
                    && typeof BelkaRtc !== 'undefined') {
                    BelkaRtc.onSignal(ev.data);
                } else if (!ev.data.signal?.rtc) {
                    handleVoiceSignal(ev.data);
                }
            }
            break;

        case 'voice_replaced':
            if (ev.data.conversation_id === voiceConversationId) {
                leaveVoiceChat(false);
                resetCallUi('Голос открыт в другой вкладке');
            }
            break;

        case 'voice_error':
            if (ev.data.conversation_id === voiceConversationId
                || ev.data.conversation_id === voiceJoiningConversationId) {
                const message = ev.data.message || 'Не удалось подключиться к голосу';
                if (callState === 'active' && callConversationId === ev.data.conversation_id) {
                    endCall();
                    showTemporaryCallStatus(message);
                } else {
                    leaveVoiceChat(false);
                    setVoiceStatus(message);
                }
            }
            break;

        case 'call_incoming':
            receiveIncomingCall(ev.data);
            break;

        case 'call_available':
            availableCalls.set(ev.data.conversation_id, { group: ev.data.group });
            if (callState === 'outgoing' && callConversationId === ev.data.conversation_id) {
                clearCallTimer();
                callState = 'active';
                joinCallWithRetry(callConversationId);
            }
            renderCallUi();
            break;
        case 'call_moved':
            moveCall(ev.data);
            break;
        case 'call_left':
            if (callConversationId === ev.data.conversation_id) {
                leaveVoiceChat(false);
                resetCallUi();
            }
            refreshCalls();
            break;
        case 'call_accepted':
            if (callConversationId === ev.data.conversation_id && callState === 'outgoing') {
                clearCallTimer();
                callState = 'active';
                renderCallUi();
                joinCallWithRetry(callConversationId).then((joined) => {
                    if (!joined && callState === 'active') endCall();
                });
            }
            break;

        case 'call_accepted_elsewhere':
            // Тот же аккаунт принял звонок с другого устройства (телефон/ПК):
            // гасим входящий экран и рингтон здесь, звонок не трогаем.
            if (callState === 'incoming' && callConversationId === ev.data.conversation_id) {
                resetCallUi('Звонок принят с другого устройства');
            }
            break;

        case 'call_declined':
            if (callConversationId === ev.data.conversation_id) {
                resetCallUi('Вызов отклонён');
            }
            break;

        case 'call_cancelled':
            if (callConversationId === ev.data.conversation_id) {
                resetCallUi('Вызов отменён');
            }
            break;

        case 'call_ended':
            availableCalls.delete(ev.data.conversation_id);
            if (callConversationId === ev.data.conversation_id) {
                if (voiceConversationId === ev.data.conversation_id
                    || voiceJoiningConversationId === ev.data.conversation_id) {
                    leaveVoiceChat(false);
                }
                resetCallUi('Звонок завершён');
            }
            renderCallUi();
            break;

        case 'call_busy':
            showTemporaryCallStatus(ev.data.message);
            break;

        case 'call_error':
            if (ev.data.action === 'call_add') {
                $('#message-status').textContent = ev.data.message;
                break;
            }
            if (callConversationId === ev.data.conversation_id) {
                if (voiceConversationId === callConversationId || voiceJoiningConversationId === callConversationId) {
                    leaveVoiceChat(false);
                }
                resetCallUi(ev.data.message || 'Не удалось начать звонок');
            }
            refreshCalls();
            break;
    }

    // Панель совместного просмотра и консоль сервера слушают те же события. Каждая сама решает по
    // conversation_id / server_id, её ли это событие, — здесь никакого выбора не делаем,
    // иначе появилось бы третье место, где надо помнить про все ветки.
    window.BelkaWatch?.onEvent(ev);
    BelkaConsole.onEvent(ev);
}

// ============================================================
// Звонки и голосовой чат (WebRTC)
// ============================================================

function sendWsCommand(command) {
    if (!ws || ws.readyState !== WebSocket.OPEN) return false;
    ws.send(JSON.stringify(command));
    return true;
}

function renderCallUi() {
    const button = $('#call-button');
    const label = callLabel();
    const status = $('#call-status');
    const inDirectMessage = ['dm', 'group'].includes(activeConversationKind) || callState !== 'idle';
    const available = availableCalls.get(activeConversationId);
    $('#outgoing-call').classList.toggle('hidden', callState !== 'outgoing');
    button.classList.toggle('hidden', !inDirectMessage);
    button.classList.toggle('calling', callState !== 'idle');
    button.disabled = !inDirectMessage
        || (!['outgoing', 'active'].includes(callState)
            && (!ws || ws.readyState !== WebSocket.OPEN))
        || callState === 'incoming';

    if (callState === 'outgoing') {
        label.textContent = 'Отменить вызов';
        status.textContent = 'Звоним…';
    } else if (callState === 'incoming') {
        label.textContent = 'Входящий вызов';
        status.textContent = 'Входящий вызов…';
    } else if (callState === 'active') {
        label.textContent = 'Завершить звонок';
        status.textContent = '';
    } else {
        label.textContent = available ? (available.group && !available.participating ? 'Войти в звонок' : 'Вернуться в звонок') : 'Позвонить';
        button.setAttribute('aria-label', label.textContent);
        if (!status.dataset.temporary) status.textContent = '';
    }
    syncHttpsButtons();
    BelkaVoice.render();
}

function showTemporaryCallStatus(message) {
    const status = $('#call-status');
    status.dataset.temporary = 'true';
    status.textContent = message;
    clearTimeout(callStatusTimer);
    callStatusTimer = setTimeout(() => {
        delete status.dataset.temporary;
        renderCallUi();
    }, 3000);
}

function clearCallTimer() {
    if (callTimer) {
        clearTimeout(callTimer);
        callTimer = null;
    }
}

function resetCallUi(message = '') {
    BelkaSounds.stopRing();
    releaseOutgoingMic();
    clearCallTimer();
    incomingCall = null;
    callConversationId = null;
    callServerId = null;
    callState = 'idle';
    $('#incoming-call').classList.add('hidden');
    renderCallUi();
    if (message) showTemporaryCallStatus(message);
}

function startCall() {
    if (activeConversationId === null || !['dm', 'group'].includes(activeConversationKind)) return;
    if (callState !== 'idle' || voiceConversationId !== null || voiceJoining) {
        showTemporaryCallStatus('Сначала заверши текущий звонок или голосовой чат');
        return;
    }
    if (BelkaMedia.enabled()) BelkaMedia.resume();

    callConversationId = activeConversationId;
    callServerId = null;
    if (availableCalls.has(activeConversationId)) {
        callState = 'active';
        renderCallUi();
        if (!sendWsCommand({ type: 'call_join', conversation_id: callConversationId })) {
            resetCallUi('Соединение с сервером потеряно');
        } else joinCallWithRetry(callConversationId).then((joined) => {
            if (!joined && callState === 'active') endCall();
        });
        return;
    }
    callState = 'outgoing';
    releaseOutgoingMic();
    // Acquire the microphone on the originating gesture, before waiting for
    // the other user to accept. Do not send audio until the call is active.
    outgoingMic = { room: callConversationId, stream: navigator.mediaDevices.getUserMedia({ audio: microphoneConstraints() }).catch(() => null) };
    $('#outgoing-call-title').textContent = $('#chat-title').textContent;
    renderCallUi();
    $('#call-cancel').focus();
    if (!sendWsCommand({
        type: 'call_invite',
        conversation_id: callConversationId,
    })) {
        resetCallUi('Нет соединения с сервером');
        return;
    }

    // Если ответа нет, автоматически прекращаем вызов через 30 секунд.
    callTimer = setTimeout(() => {
        sendWsCommand({
            type: 'call_cancel',
            conversation_id: callConversationId,
        });
        resetCallUi('Нет ответа');
    }, 30000);
}

function receiveIncomingCall(data) {
    if (callState !== 'idle' || voiceConversationId !== null || voiceJoining) {
        sendWsCommand({
            type: 'call_decline',
            conversation_id: data.conversation_id,
        });
        return;
    }

    callConversationId = data.conversation_id;
    callServerId = data.server_id ?? null;
    callState = 'incoming';
    incomingCall = data;
    $('#incoming-call-title').textContent = data.title || data.caller_name;
    const callable = callableNow();
    $('#incoming-call-subtitle').textContent = callable
        ? (data.group ? `${data.caller_name} приглашает в групповой звонок` : 'Звонит тебе')
        : 'Чтобы принять, включите HTTPS-версию';
    $('#call-accept').classList.toggle('hidden', !callable);
    $('#incoming-https').classList.toggle('hidden', callable);
    $('#incoming-call').classList.remove('hidden');
    BelkaSounds.ring();
    (callable ? $('#call-accept') : $('#incoming-https')).focus();
    renderCallUi();
    callTimer = setTimeout(() => {
        if (callState !== 'incoming' || callConversationId !== data.conversation_id) return;
        sendWsCommand({
            type: 'call_decline',
            conversation_id: data.conversation_id,
        });
        resetCallUi('Пропущенный вызов');
    }, 30000);

    // Открываем переписку звонящего, чтобы контекст вызова был виден.
    openConversation(data.conversation_id, data.title || data.caller_name, data.group ? 'group' : 'dm');
}

async function refreshCalls() {
    const session = cryptoSession;
    try {
        const response = await api('/calls');
        if (!response.ok || cryptoSession !== session) return;
        const rows = await response.json();
        availableCalls = new Map(rows.map((entry) => [entry.id, entry]));
        if (wsConnected && callState === 'outgoing' && rows.some(entry => entry.id === callConversationId && entry.active && entry.participating)) {
            clearCallTimer();
            callState = 'active';
            joinCallWithRetry(callConversationId);
        }
        renderCallUi();
        // Восстановление недозвоненного вызова после перезагрузки/обрыва:
        // без этого accept собеседника приходил, когда исходящее состояние
        // уже потеряно, и звонящий никогда не входил в голос.
        if (callState === 'idle' && voiceConversationId === null && !voiceJoining) {
            const outgoing = rows.find((entry) => entry.outgoing);
            const incoming = rows.find((entry) => entry.incoming);
            if (outgoing) {
                callConversationId = outgoing.id;
                callState = 'outgoing';
                $('#outgoing-call-title').textContent = outgoing.owner_name || '';
                renderCallUi();
                clearCallTimer();
                callTimer = setTimeout(() => {
                    sendWsCommand({ type: 'call_cancel', conversation_id: callConversationId });
                    resetCallUi('Нет ответа');
                }, 30000);
                return;
            }
            if (incoming) {
                receiveIncomingCall({
                    conversation_id: incoming.id,
                    caller_name: incoming.owner_name || 'Собеседник',
                    group: incoming.group,
                    title: null,
                });
                return;
            }
        }
        const resumable = rows.find((entry) => entry.participating);
        if (!resumable || callState !== 'idle' || activeConversationId !== null || activeServerId !== null) return;
        await loadConversations();
        if (cryptoSession === session && activeConversationId === null && activeServerId === null) {
            $(`#conversation-list [data-conversation-id="${resumable.id}"]`)?.click();
        }
    } catch (_) { /* Состояние придёт при следующем подключении. */ }
}

async function restoreVoicePlace() {
    if (restoreVoicePending || callState !== 'idle') return;
    const session = cryptoSession;
    try {
        const saved = JSON.parse(sessionStorage.getItem('belka:voice-place'));
        if (!saved || saved.user !== myId) return;
        restoreVoicePending = true;
        await loadServers();
        const server = servers.find(({ id }) => id === saved.server);
        if (!server || cryptoSession !== session || voiceConversationId !== null || callState !== 'idle') return;
        await selectServer(server);
        if (activeServerId === server.id) await BelkaConsole.joinBroadcastChannel(saved.id);
    } catch (_) { /* После временного обрыва можно подключиться вручную. */ }
    finally { restoreVoicePending = false; }
}

function moveCall(data) {
    availableCalls.delete(data.previous_id);
    availableCalls.set(data.conversation_id, { group: true, participating: true });
    if (callConversationId !== data.previous_id || callState !== 'active') return;
    BelkaMedia.stop();
    closeVoicePeers();
    voicePeers.clear();
    BelkaVoice.reset();
    callConversationId = data.conversation_id;
    voiceConversationId = data.conversation_id;
    voiceDestination = { title: data.title, kind: 'group', server: null };
    openConversation(data.conversation_id, data.title, 'group');
    if (localVoiceStream) BelkaVoice.monitor(localVoiceStream);
    sendVoiceJoin(callConversationId);
}

// Вход в голос после ответа/согласия: единичный транзиентный провал
// (сокет в переподключении, getUserMedia не успел) не должен сразу
// завершать звонок для обеих сторон — повторяем вход несколько секунд.
async function joinCallWithRetry(conversationId) {
    for (let attempt = 0; attempt < 7; attempt++) {
        if (await joinVoiceChat(conversationId)) return true;
        if (callState !== 'active') return false;
        await new Promise((resolve) => setTimeout(resolve, 900));
    }
    return false;
}

function acceptIncomingCall() {
    if (callState !== 'incoming' || !incomingCall) return;
    if (BelkaMedia.enabled()) BelkaMedia.resume();
    if (!callableNow()) {
        $('#incoming-https').classList.remove('hidden');
        $('#call-accept').classList.add('hidden');
        return;
    }
    const conversationId = callConversationId;
    const inviteId = incomingCall?.server_invite_id;
    const inviteServerId = incomingCall?.server_id ?? null;
    clearCallTimer();
    BelkaSounds.stopRing();
    $('#incoming-call').classList.add('hidden');
    callState = 'active';
    renderCallUi();
    if (inviteId) {
        // Принятие серверного приглашения добавляет на сервер и в канал;
        // затем открываем этот сервер и голосовой канал, как Android.
        callServerId = inviteServerId;
        api(`/call-invites/${inviteId}/accept`, 'POST', {}).then(async (res) => {
            if (!res.ok || callState !== 'active') { resetCallUi(BelkaI18n.t('Не удалось принять приглашение')); return false; }
            const reply = await res.json().catch(() => ({}));
            if (reply.server_id) callServerId = reply.server_id;
            const joined = await joinCallWithRetry(conversationId);
            if (joined && callState === 'active' && reply.server_id) {
                const serverId = reply.server_id;
                await loadServers();
                const server = servers.find(({ id }) => id === serverId);
                if (server && cryptoSession) {
                    await selectServer(server);
                    await BelkaConsole.joinBroadcastChannel(conversationId);
                }
            }
            return joined;
        }).then((joined) => {
            if (joined === false && callState === 'active') endCall();
        }).catch(() => resetCallUi('Соединение с сервером потеряно'));
        return;
    }
    if (!sendWsCommand({ type: 'call_accept', conversation_id: conversationId })) {
        resetCallUi('Соединение с сервером потеряно');
        return;
    }
    joinCallWithRetry(conversationId).then((joined) => {
        if (!joined && callState === 'active') endCall();
    });
}

function declineIncomingCall() {
    if (callState !== 'incoming' || callConversationId === null) return;
    const inviteId = incomingCall?.server_invite_id;
    if (inviteId) {
        api(`/call-invites/${inviteId}/decline`, 'POST', {}).catch(() => {});
        resetCallUi();
        return;
    }
    sendWsCommand({
        type: 'call_decline',
        conversation_id: callConversationId,
    });
    resetCallUi();
}

function endCall() {
    if (callConversationId === null) return;
    const conversationId = callConversationId;
    const state = callState;

    if (state === 'outgoing') {
        sendWsCommand({ type: 'call_cancel', conversation_id: conversationId });
    } else if (state === 'incoming') {
        sendWsCommand({ type: 'call_decline', conversation_id: conversationId });
    } else {
        sendVoiceLeave('call_end', conversationId);
    }

    if (voiceConversationId === conversationId
        || voiceJoiningConversationId === conversationId) {
        leaveVoiceChat(false);
    }
    resetCallUi(state === 'active' ? 'Звонок завершён' : '');
}

function setVoiceStatus(text, connected = false) {
    const status = $('#voice-status');
    status.textContent = text;
    status.classList.toggle('connected', connected);
}

function sendVoiceLeave(type, conversationId) {
    const command = { type, conversation_id: conversationId };
    if (!sendWsCommand(command)) pendingVoiceLeave = { user: myId, command };
}

function sendVoiceJoin(conversationId, attempt = 0) {
    clearTimeout(voiceRosterTimer);
    const sent = sendWsCommand({ type: 'voice_join', conversation_id: conversationId, muted: micMuted, deafened, audio_hq: true });
    if (attempt < 5) voiceRosterTimer = setTimeout(() => {
        if (voiceConversationId === conversationId) sendVoiceJoin(conversationId, attempt + 1);
    }, 2500);
    return sent;
}

function sendVoiceControls() {
    if (voiceConversationId === null) return;
    sendWsCommand({ type: 'voice_controls', conversation_id: voiceConversationId, muted: micMuted, deafened });
}

function renderVoiceUi() {
    const button = $('#voice-leave');
    const muteButton = $('#voice-mute');
    const inVoice = voiceConversationId !== null;

    const groupCall = availableCalls.get(callConversationId)?.group;
    const leaveLabel = callState === 'active'
        ? (groupCall ? 'Покинуть групповой звонок' : 'Завершить звонок')
        : 'Выйти из голосового канала';
    button.setAttribute('aria-label', leaveLabel);
    button.title = leaveLabel;
    $('#voice-quick-leave').classList.toggle('hidden', !inVoice || voiceConversationId === voiceChannelView || callState !== 'idle');

    const adminMuted = Boolean(BelkaVoice.voiceMember(myId)?.admin_muted);
    muteButton.disabled = deafened || adminMuted;
    muteButton.setAttribute('aria-pressed', String(micMuted || deafened || adminMuted));
    $('#voice-panel-mute').disabled = muteButton.disabled;
    $('#voice-panel-mute').setAttribute('aria-pressed', muteButton.getAttribute('aria-pressed'));
    $('#voice-deafen').setAttribute('aria-pressed', String(deafened));
    // Приглашать друзей можно и в личный/групповой звонок, и в голосовой канал сервера.
    $('#voice-invite').classList.toggle('hidden', callState !== 'active' && !inVoice);
    $('#voice-panel-deafen').setAttribute('aria-pressed', String(deafened));
    $('#voice-ptt').classList.toggle('hidden', !inVoice || !mediaSettings.push);
    for (const kind of Object.keys(visualTracks)) {
        const toggle = $(`#voice-${kind}`);
        const available = kind === 'screen' ? navigator.mediaDevices?.getDisplayMedia : navigator.mediaDevices?.getUserMedia;
        const enabled = Boolean(visualTracks[kind]);
        toggle.classList.toggle('hidden', !inVoice || !available);
        toggle.disabled = mediaBusy.has(kind);
        toggle.setAttribute('aria-pressed', String(enabled));
        toggle.classList.toggle('in-voice', enabled);
    }

    if (voiceJoining) {
        setVoiceStatus('Запрашиваем доступ к микрофону…');
    } else if (!inVoice) {
        setVoiceStatus('Голос выключен');
    } else if (ws?.readyState !== WebSocket.OPEN) {
        setVoiceStatus('Переподключение к голосу…');
    } else if (BelkaMedia.enabled() && BelkaMedia.status()) {
        setVoiceStatus(BelkaMedia.status());
    } else if ([...peerConnections.values()].some(({ pc }) => pc?.connectionState === 'failed')) {
        setVoiceStatus('Медиа не соединяется. Пробуем переподключиться…');
    } else if ([...peerConnections.values()].some(({ pc }) => pc && pc.connectionState !== 'connected')) {
        setVoiceStatus('Подключаем звук и видео…');
    } else {
        setVoiceStatus(callState === 'active' ? '' : `В голосе · ${voicePeers.size + 1}`, true);
    }
    BelkaVoice.render();
    const visibleCall = voiceConversationId !== null && (voiceChannelView === voiceConversationId
        || (callState === 'active' && activeConversationId === callConversationId));
    $('#return-to-call').classList.toggle('hidden', !inVoice || visibleCall);
    BelkaDirectory.sync();
    syncStreamContext();
}

function syncStreamContext() {
    const dm = callState === 'active' && activeConversationId === callConversationId
        && voiceConversationId === callConversationId;
    const voice = voiceChannelView !== null && voiceChannelView === voiceConversationId;
    const connected = voiceConversationId !== null && wsConnected;
    // В Ygg-сборке BelkaWatch отсутствует (фича watch вырезана при сборке).
    window.BelkaWatch?.setRoom(connected ? voiceConversationId : null, voice || dm);
}

async function joinVoiceChat(conversationId) {
    if (voiceConversationId === conversationId && localVoiceStream) return true;
    if (voiceConversationId !== null || voiceJoining) return false;
    if (!callableNow()) {
        showHttpsUpgrade();
        setVoiceStatus('Для голоса и звонков нужен HTTPS');
        return false;
    }
    if (!ws || ws.readyState !== WebSocket.OPEN) {
        setVoiceStatus('Подключаемся к серверу…');
        return false;
    }

    const session = cryptoSession;
    const destination = callConversationId === conversationId
        ? { title: $('#chat-title').textContent, kind: activeConversationKind, server: callServerId }
        : { server: activeServerId };
    const generation = ++voiceJoinGeneration;
    voiceJoining = true;
    voiceJoiningConversationId = conversationId;
    if (BelkaMedia.enabled()) BelkaMedia.resume();
    renderVoiceUi();
    try {
        let stream;
        try {
            const pending = outgoingMic?.room === conversationId ? outgoingMic : null;
            if (pending) outgoingMic = null;
            stream = pending ? await pending.stream : null;
            if (!stream) stream = await navigator.mediaDevices.getUserMedia({ audio: microphoneConstraints() });
        } catch (error) {
            if (!['NotAllowedError', 'NotFoundError', 'NotReadableError'].includes(error.name)) throw error;
            stream = new MediaStream();
        }
        if (generation !== voiceJoinGeneration || !cryptoSession || cryptoSession !== session) {
            for (const track of stream.getTracks()) track.stop();
            if (generation === voiceJoinGeneration) {
                voiceJoining = false;
                voiceJoiningConversationId = null;
                renderVoiceUi();
            }
            return false;
        }
        localVoiceStream = stream;
        if (!stream.getAudioTracks().length) micMuted = true;
        applyMicState();
        voiceConversationId = conversationId;
        voiceDestination = destination;
        BelkaVoice.monitor(stream);
        voiceJoining = false;
        voiceJoiningConversationId = null;
        voicePeers.clear();
        renderVoiceUi();

        if (!sendVoiceJoin(voiceConversationId)) {
            leaveVoiceChat(false);
            setVoiceStatus('Соединение с сервером потеряно');
            return false;
        }
        if (!stream.getAudioTracks().length) toast('Микрофон недоступен. Ты в звонке в режиме прослушивания.', 'error');
        return true;
    } catch (error) {
        if (generation !== voiceJoinGeneration) return false;
        voiceJoining = false;
        voiceJoiningConversationId = null;
        console.error('Не удалось получить доступ к микрофону:', error);
        renderVoiceUi();
        setVoiceStatus(error.name === 'NotAllowedError'
            ? 'Разреши доступ к микрофону в браузере'
            : 'Не удалось включить микрофон');
        return false;
    }
}

function leaveVoiceChat(notifyServer = true) {
    clearTimeout(voiceRosterTimer);
    releaseOutgoingMic();
    if (typeof BelkaRtc !== 'undefined') BelkaRtc.stop();
    voiceJoinGeneration += 1;
    const conversationId = voiceConversationId;
    const wasViewingRoom = voiceChannelView !== null;
    if (conversationId !== null && callConversationId !== conversationId) {
        try { sessionStorage.removeItem('belka:voice-place'); } catch (_) {}
    }
    const serverVoice = Boolean(callServerId || voiceDestination?.server);
    const wasCall = callConversationId === conversationId && callState === 'active';
    if (notifyServer && conversationId !== null) {
        if (wasCall && !serverVoice) {
            sendVoiceLeave('call_end', conversationId);
            resetCallUi('Звонок завершён');
        } else {
            sendVoiceLeave('voice_leave', conversationId);
            if (wasCall) resetCallUi();
        }
    }

    BelkaMedia.stop();
    closeVoicePeers();
    voicePeers.clear();
    if (localVoiceStream) {
        for (const track of localVoiceStream.getTracks()) track.stop();
    }
    localVoiceStream = null;
    $('#screen-share-status').textContent = '';
    screenAudioTrack?.stop();
    screenAudioTrack = null;
    for (const kind of Object.keys(visualTracks)) {
        visualTracks[kind]?.stop();
        visualTracks[kind] = null;
    }
    pttHeld = false;
    voiceConversationId = null;
    voiceDestination = null;
    voiceChannelView = null;
    callServerId = null;
    voiceJoining = false;
    voiceJoiningConversationId = null;
    BelkaVoice.reset();
    renderVoiceUi();
    if (wasViewingRoom) {
        const title = activeConversationId === null ? 'Выберите беседу' : previousTextTitle;
        $('#chat-title').textContent = title;
        renderChatSubtitle();
    }
    // Вышли из голосового канала — подсветка в списке каналов больше не актуальна.
    BelkaConsole.renderChannels();
}

function closeVoicePeer(userId) {
    const peer = peerConnections.get(userId);
    if (!peer) return;
    videoStateSent.delete(userId);
    peer.pc?.close();
    BelkaMedia.closePeer(peer);
    clearTimeout(peer.recoveryTimer);
    peer.audio.remove();
    peer.screenAudio.remove();
    peerConnections.delete(userId);
    BelkaVoice.render();
}

function closeVoicePeers() {
    for (const userId of peerConnections.keys()) closeVoicePeer(userId);
}

async function connectVoicePeer(userId, initiateOffer, iceRestart = false) {
    if (!localVoiceStream || voiceConversationId === null || Number(userId) === Number(myId)) return;

    let peer = peerConnections.get(userId);
    if (!peer) {
        const relay = BelkaMedia.enabled();
        const pc = relay ? null : new RTCPeerConnection(rtcConfig);
        const audio = document.createElement('audio');
        audio.autoplay = true;
        audio.playsInline = true;
        const screenAudio = audio.cloneNode();
        $('#remote-audio-container').append(audio, screenAudio);

        peer = { pc, audio, screenAudio, pendingCandidates: [], makingOffer: false, videos: {}, visible: {} };
        peerConnections.set(userId, peer);
        applyAudioOutput(audio);
        applyAudioOutput(screenAudio);
        if (!pc) {
            if (relay) BelkaMedia.addPeer(userId, peer);
            sendVideoState(userId);
            return;
        }

        pc.onicecandidate = (event) => {
            if (event.candidate) {
                sendVoiceSignal(userId, {
                    type: 'candidate',
                    candidate: event.candidate,
                });
            }
        };

        pc.ontrack = (event) => {
            if (event.track.kind === 'video') {
                const index = pc.getTransceivers().filter((slot) => slot.receiver.track.kind === 'video')
                    .indexOf(event.transceiver);
                const kind = ['camera', 'screen'][index];
                if (kind) {
                    peer.videos[kind] = event.track;
                    BelkaVoice.render();
                }
                return;
            }
            const streams = pc.getTransceivers().filter((slot) => slot.receiver.track.kind === 'audio');
            const sink = streams.indexOf(event.transceiver) === 1 ? screenAudio : audio;
            sink.srcObject = new MediaStream([event.track]);
            BelkaVoice.render();
        };

        pc.onconnectionstatechange = () => {
            clearTimeout(peer.recoveryTimer);
            renderVoiceUi();
            if (pc.connectionState === 'failed') {
                if (myId > userId) connectVoicePeer(userId, true, true);
                else sendVoiceSignal(userId, { type: 'restart' });
            } else if (pc.connectionState === 'disconnected') {
                peer.recoveryTimer = setTimeout(() => {
                    if (peerConnections.get(userId) !== peer || !wsConnected) return;
                    if (myId > userId) connectVoicePeer(userId, true, true);
                    else sendVoiceSignal(userId, { type: 'restart' });
                }, 4000);
            }
        };
    }

    if (initiateOffer && !peer.makingOffer && peer.pc?.signalingState === 'stable') {
        peer.makingOffer = true;
        try {
            if (!peer.pc.getTransceivers().length) {
                peer.pc.addTransceiver('audio');
                peer.pc.addTransceiver('audio');
                peer.pc.addTransceiver('video');
                peer.pc.addTransceiver('video');
            }
            await updatePeerTracks(peer);
            const offer = await peer.pc.createOffer({ iceRestart });
            await peer.pc.setLocalDescription(offer);
            sendVoiceSignal(userId, {
                type: 'description',
                description: peer.pc.localDescription,
            });
            sendVideoState(userId);
        } catch (error) {
            console.error('Не удалось создать WebRTC offer:', error);
        } finally {
            peer.makingOffer = false;
        }
    }
}

function sendVoiceSignal(targetUser, signal) {
    sendWsCommand({
        type: 'voice_signal',
        conversation_id: voiceConversationId,
        target_user: targetUser,
        signal,
    });
}

async function handleVoiceSignal(data) {
    const peerId = data.from_user;
    await connectVoicePeer(peerId, false);
    const peer = peerConnections.get(peerId);
    if (!peer) return;

    try {
        const signal = data.signal;
        if (!peer.pc && !['media', 'screen_watch'].includes(signal.type)) return;
        if (signal.type === 'description') {
            await peer.pc.setRemoteDescription(signal.description);
            for (const candidate of peer.pendingCandidates.splice(0)) {
                await peer.pc.addIceCandidate(candidate);
            }

            if (signal.description.type === 'offer') {
                await updatePeerTracks(peer);
                const answer = await peer.pc.createAnswer();
                await peer.pc.setLocalDescription(answer);
                sendVoiceSignal(peerId, {
                    type: 'description',
                    description: peer.pc.localDescription,
                });
            }
            sendVideoState(peerId);
        } else if (signal.type === 'restart' && myId > peerId) {
            await connectVoicePeer(peerId, true, true);
        } else if (signal.type === 'media') {
            peer.visible = { camera: signal.camera === true, screen: signal.screen === true };
            BelkaVoice.render();
        } else if (signal.type === 'screen_watch') {
            peer.watchesScreen = signal.enabled === true;
            await updatePeerTracks(peer);
        } else if (signal.type === 'candidate' && signal.candidate) {
            if (peer.pc.remoteDescription) {
                await peer.pc.addIceCandidate(signal.candidate);
            } else {
                peer.pendingCandidates.push(signal.candidate);
            }
        }
    } catch (error) {
        console.error('Ошибка обработки WebRTC-сигнала:', error);
    }
}

async function toggleMicrophone() {
    if (localVoiceStream && !localVoiceStream.getAudioTracks().length && !await replaceMicrophone()) {
        toast('Разреши доступ к микрофону, чтобы говорить.', 'error');
        return;
    }
    micMuted = !micMuted;
    applyMicState();
    sendVoiceControls();
    renderVoiceUi();
}

function microphoneConstraints() {
    return {
        deviceId: mediaSettings.microphone ? { exact: mediaSettings.microphone } : undefined,
        echoCancellation: true,
        noiseSuppression: mediaSettings.noise && !BelkaMedia.enabled(), // relay uses continuous soft attenuation
        // Keep microphone gain stable across silence and device clocks.
        autoGainControl: false,
        channelCount: { ideal: 1 },
    };
}

function applyMicState() {
    const enabled = !deafened && !micMuted && !BelkaVoice.voiceMember(myId)?.admin_muted
        && (!mediaSettings.push || pttHeld);
    for (const track of localVoiceStream?.getAudioTracks() || []) track.enabled = enabled;
    $('#voice-ptt').classList.toggle('in-voice', pttHeld);
    $('#voice-ptt').setAttribute('aria-pressed', String(pttHeld));
}

function setPtt(held) {
    pttHeld = held && mediaSettings.push && Boolean(localVoiceStream);
    applyMicState();
}

async function updatePeerTracks(peer) {
    if (!peer.pc) return;
    const video = [visualTracks.camera, peer.watchesScreen ? visualTracks.screen : null];
    const audio = [localVoiceStream?.getAudioTracks()[0], peer.watchesScreen ? screenAudioTrack : null];
    await Promise.all(peer.pc.getTransceivers().map((slot) => {
        const track = slot.receiver.track.kind === 'audio' ? audio.shift() : video.shift();
        if (slot.direction !== 'stopped') slot.direction = 'sendrecv';
        return slot.sender.replaceTrack(track || null);
    }));
}

// Последний отправленный каждому пиру media-статус: повторяющиеся сигналы
// (sendVideoState дёргается из многих мест) не шлём, если ничего не изменилось.
const videoStateSent = new Map();

function sendVideoState(userId) {
    const sig = `${visualTracks.camera ? 1 : 0}${visualTracks.screen ? 1 : 0}`;
    if (videoStateSent.get(userId) === sig) return;
    videoStateSent.set(userId, sig);
    sendVoiceSignal(userId, { type: 'media', camera: Boolean(visualTracks.camera), screen: Boolean(visualTracks.screen) });
}

async function setVisualTrack(kind, track, audio = null) {
    const previous = visualTracks[kind];
    visualTracks[kind] = track;
    previous?.stop();
    if (kind === 'screen') {
        $('#screen-share-status').textContent = '';
        screenAudioTrack?.stop();
        screenAudioTrack = audio;
    }
    if (track) {
        track.onended = () => {
            if (visualTracks[kind] === track) setVisualTrack(kind, null);
        };
    }
    BelkaMedia.sync();
    renderVoiceUi();
    await Promise.allSettled([...peerConnections].map(async ([userId, peer]) => {
        try {
            await updatePeerTracks(peer);
        } catch {
            setVoiceStatus('Не удалось передать видео одному из участников');
        } finally {
            // Сигнал о выключенной вебке/демке должен дойти до собеседника
            // даже если замена трека у него не удалась.
            if (peerConnections.get(userId) === peer) sendVideoState(userId);
        }
    }));
}

async function captureDisplay() {
    if (window.BelkaAndroid) return window.BelkaAndroid.display();
    const input = mediaSettings.screenAudio;
    // Захват ограничиваем на источнике: без этого Chrome захватывает родные
    // разрешение/частоту монитора (4K/144 Гц), а кодируем мы всё равно до 30 fps
    // с адаптивным бюджетом байт — хост не платит GPU за лишние 144 кадра.
    const stream = await navigator.mediaDevices.getDisplayMedia({
        video: { width: { max: 1920 }, height: { max: 1080 }, frameRate: { ideal: 30, max: 30 } },
        audio: !input, systemAudio: 'include', windowAudio: 'system',
    });
    if (!input) return stream;
    const video = stream.getVideoTracks()[0];
    let loopback;
    try {
        loopback = await navigator.mediaDevices.getUserMedia({
            audio: {
                deviceId: { exact: input }, echoCancellation: false, noiseSuppression: false, autoGainControl: false,
            },
        });
        if (video.readyState === 'ended') throw new DOMException('Демонстрация завершена', 'AbortError');
        stream.addTrack(loopback.getAudioTracks()[0]);
        return stream;
    } catch (error) {
        stream.getTracks().forEach((track) => track.stop());
        loopback?.getTracks().forEach((track) => track.stop());
        throw error;
    }
}

async function toggleVisual(kind, replace = false) {
    if (voiceConversationId === null || mediaBusy.has(kind)) return;
    if (visualTracks[kind] && !replace) {
        await setVisualTrack(kind, null);
        return;
    }
    const generation = voiceJoinGeneration;
    if (kind === 'screen') $('#screen-share-status').textContent = '';
    mediaBusy.add(kind);
    renderVoiceUi();
    try {
        const stream = kind === 'screen'
            ? await captureDisplay()
            : await navigator.mediaDevices.getUserMedia({
                video: {
                    deviceId: mediaSettings.camera ? { exact: mediaSettings.camera } : undefined,
                    width: { ideal: 1280 }, height: { ideal: 720 },
                },
            });
        if (generation !== voiceJoinGeneration) {
            stream.getTracks().forEach((track) => track.stop());
            return;
        }
        const audio = stream.getAudioTracks()[0] ?? null;
        await setVisualTrack(kind, stream.getVideoTracks()[0], audio);
        if (kind === 'screen' && !audio) {
            $('#screen-share-status').textContent = window.BelkaAndroid
                ? 'Экран передаётся без звука: Android не предоставил захват звука.'
                : 'Экран передаётся без звука. Включи звук в окне выбора экрана или выбери источник в настройках.';
        }
    } catch (e) {
        if (generation !== voiceJoinGeneration) return;
        const label = kind === 'camera' ? 'камеру' : 'демонстрацию экрана';
        $(kind === 'screen' ? '#screen-share-status' : '#message-status').textContent
            = `Не удалось включить ${label}${e.name === 'NotAllowedError' ? ': доступ не предоставлен.' : '.'}`;
    } finally {
        mediaBusy.delete(kind);
        renderVoiceUi();
    }
}

function applyAudioOutput(audio) {
    if (typeof audio.setSinkId === 'function') {
        audio.setSinkId(mediaSettings.output).catch(() => {
            $('#media-status').textContent = 'Не удалось выбрать устройство вывода звука.';
            // A previously selected device may have disappeared.
            if (audio.sinkId) audio.setSinkId('').catch(() => {});
        });
    }
}

async function showMediaSettings() {
    const dialog = $('#media-dialog');
    $('#media-status').textContent = '';
    dialog.showModal();
    $('#media-output-label').classList.toggle('hidden', typeof HTMLMediaElement.prototype.setSinkId !== 'function');
    $('#media-screen-audio-label').classList.toggle('hidden', Boolean(window.BelkaAndroid));
    try {
        const devices = await navigator.mediaDevices.enumerateDevices();
        for (const [setting, kind] of Object.entries({
            microphone: 'audioinput', camera: 'videoinput', output: 'audiooutput', 'screen-audio': 'audioinput',
        })) {
            const select = $(`#media-${setting}`);
            const screenAudio = setting === 'screen-audio';
            select.replaceChildren(new Option(screenAudio ? 'Из окна выбора экрана' : 'По умолчанию', ''));
            devices.filter((device) => device.kind === kind && device.deviceId).forEach((device, index) => {
                select.add(new Option(device.label || `Устройство ${index + 1}`, device.deviceId));
            });
            select.value = mediaSettings[screenAudio ? 'screenAudio' : setting];
            if (select.selectedIndex === -1) select.selectedIndex = 0;
        }
    } catch {
        $('#media-status').textContent = 'Список устройств недоступен. Проверьте разрешения браузера.';
    }
}

async function replaceMicrophone() {
    const stream = localVoiceStream;
    if (!stream || mediaBusy.has('microphone')) return false;
    mediaBusy.add('microphone');
    try {
        const next = await navigator.mediaDevices.getUserMedia({ audio: microphoneConstraints() });
        const track = next.getAudioTracks()[0];
        if (stream !== localVoiceStream) {
            track.stop();
            return false;
        }
        const previous = stream.getAudioTracks()[0];
        if (previous) stream.removeTrack(previous);
        stream.addTrack(track);
        applyMicState();
        BelkaMedia.sync();
        BelkaVoice.monitor(stream);
        await Promise.allSettled([...peerConnections.values()].map(updatePeerTracks));
        await BelkaRtc.syncMicrophone();
        previous?.stop();
        return true;
    } catch {
        $('#media-status').textContent = 'Не удалось переключить микрофон.';
        return false;
    } finally {
        mediaBusy.delete('microphone');
    }
}

// ============================================================
// Вход / регистрация
// ============================================================

async function authenticate(register) {
    const username = $('#login-username').value.trim();
    const password = $('#login-password').value;
    const error = $('#login-error');

    if (!username || !password) {
        error.textContent = 'Введите имя и пароль';
        return;
    }

    if (!window.isSecureContext || !window.crypto?.subtle) {
        error.textContent = 'Для шифрования откройте Belka по HTTPS или через localhost.';
        return;
    }
    if (register && ([...password].length < 10 || new TextEncoder().encode(password).length > 256)) {
        error.textContent = 'Пароль: не менее 10 символов и не более 256 байт.';
        return;
    }

    const login = $('#btn-login');
    const registerButton = $('#btn-register');
    if (login.disabled) return;
    login.disabled = registerButton.disabled = true;
    error.textContent = 'Подготовка ключей…';
    try {
        const credentials = await BelkaCrypto.credentials(username, password, register);
        const code = $('#login-totp').value.trim();
        if (!register && code) credentials.totp_code = code;
        if (register) {
            const bootstrap = $('#login-bootstrap')?.value.trim();
            if (bootstrap) credentials.bootstrap_code = bootstrap;
        }
        const res = await api(register ? '/register' : '/login', 'POST', credentials);
        if (res.status === 428) {
            $('#login-totp').classList.remove('hidden');
            $('#login-totp').focus();
        }
        if (!res.ok) {
            const message = await errorText(res);
            if (register && res.status === 403 &&
                (message.startsWith('bootstrap_required:') || message.includes('первого администратора'))) {
                const field = $('#login-bootstrap');
                if (field) {
                    field.classList.remove('hidden');
                    field.focus();
                }
            }
            throw new Error(message.replace(/^bootstrap_required:\s*/, ''));
        }
        const account = await res.json();
        try {
            cryptoSession = await BelkaCrypto.unlock(account, password);
        } catch {
            throw new Error('Не удалось открыть ключ этого аккаунта.');
        }
        totpEnabled = account.totp_enabled;
        // Ключ уходит в IndexedDB: после перезагрузки пароль не спросим.
        BelkaCrypto.remember(account, cryptoSession).catch(() => {});
        $('#login-password').value = '';
        $('#login-bootstrap').value = '';
        $('#login-bootstrap').classList.add('hidden');
        $('#login-totp').value = '';
        $('#login-totp').classList.add('hidden');
        error.textContent = '';
        enterChat(account);
    } catch (e) {
        error.textContent = e.message || 'Не удалось войти.';
    } finally {
        login.disabled = registerButton.disabled = false;
    }
}

async function logout() {
    messagesRequest?.controller.abort();
    messagesRequest = null;
    if (callState !== 'idle') endCall();
    else if (voiceConversationId !== null || voiceJoining) leaveVoiceChat();

    // Сообщаем серверу о выходе (гостевой аккаунт при этом удаляется).
    // Важно: вызываем ДО удаления токена, чтобы сервер нас "узнал".
    try {
        await api('/logout', 'POST');
    } catch (e) {
        // Даже если запрос не прошёл (например, нет сети) — выходим локально.
    }

    BelkaCrypto.forget().catch(() => {});
    cryptoSession = null;
    chatDrafts.clear();
    messageRetries.clear();
    sending.clear();
    myId = null;
    availableCalls.clear();
    setMessageMute(0);
    servers = [];
    serversSig = '';
    conversationsSig = '';
    friendsSig = '';
    requestsSig = '';
    selectHome();
    closeSettings();
    $('#key-list').replaceChildren();
    $('#key-dialog').close();
    $('#totp-dialog').close();
    $('#user-search').value = '';
    $('#search-results').replaceChildren();

    if (ws) {
        ws.close();
        ws = null;
    }
    wsConnected = false;
    stopPolling();
    stopSocialSync();

    $('#login-screen').classList.remove('hidden');
    $('#chat-screen').classList.add('hidden');
    $('#login-password').value = '';
    $('#login-totp').value = '';
    $('#login-totp').classList.add('hidden');
    $('#login-error').textContent = '';
}

async function deleteOwnAccountFromSettings() {
    if (!cryptoSession) return;
    const password = await BelkaUI.prompt({
        title: BelkaI18n.t('Удалить аккаунт'),
        label: BelkaI18n.t('Пароль аккаунта'),
        maxlength: 128,
        inputType: 'password',
    });
    if (!password) return;
    if (!await BelkaUI.confirm(
        BelkaI18n.t('Удалить аккаунт и все данные на сервере безвозвратно?'),
        { title: BelkaI18n.t('Удалить аккаунт'), danger: true, okLabel: BelkaI18n.t('Удалить') },
    )) return;
    const send = async (totp) => {
        try {
            const body = { password };
            if (totp) body.totp_code = totp;
            const res = await api('/me', 'DELETE', body);
            if (!res.ok) {
                const text = await errorText(res);
                if (/TOTP/i.test(text)) {
                    const code = await BelkaUI.prompt({
                        title: BelkaI18n.t('Двухфакторная аутентификация'),
                        label: BelkaI18n.t('Код TOTP'),
                        maxlength: 6,
                    });
                    if (code) await send(code.trim());
                    return;
                }
                throw new Error(text);
            }
            closeSettings();
            toast(BelkaI18n.t('Аккаунт удалён'));
            await logout();
        } catch (error) {
            toast(error.message, 'error');
        }
    };
    await send(null);
}

function showTotp() {
    $('#totp-form').reset();
    $('#totp-seed').textContent = '';
    $('#totp-seed').classList.add('hidden');
    $('#totp-code-label').classList.toggle('hidden', !totpEnabled);
    $('#totp-code').required = totpEnabled;
    $('#totp-submit').textContent = totpEnabled ? 'Отключить 2FA' : 'Создать ключ';
    $('#totp-status').textContent = '';
    $('#totp-instructions').textContent = totpEnabled
        ? 'Для отключения введите пароль и новый код из приложения.'
        : 'Приложение-аутентификатор будет создавать одноразовые коды для входа. Сохраните ключ: без него восстановить доступ нельзя.';
    $('#totp-dialog').showModal();
}

async function submitTotp(event) {
    event.preventDefault();
    if (totpChanging || !cryptoSession) return;
    const session = cryptoSession;
    const seed = $('#totp-seed');
    const code = $('#totp-code');
    const status = $('#totp-status');
    const submit = $('#totp-submit');
    const action = totpEnabled ? 'disable' : seed.textContent ? 'enable' : 'prepare';
    totpChanging = true;
    submit.disabled = true;
    status.textContent = '';
    try {
        const { login_secret } = await BelkaCrypto.credentials(session.username, $('#totp-password').value, false);
        if (session !== cryptoSession) return;
        const res = await api('/me/totp', 'POST', { login_secret, action, code: code.value });
        if (!res.ok) throw new Error(await errorText(res));
        const result = await res.json();
        if (session !== cryptoSession) return;
        if (action === 'prepare') {
            if (!$('#totp-dialog').open) return;
            seed.textContent = result.secret;
            seed.classList.remove('hidden');
            $('#totp-instructions').textContent = 'Добавьте ключ в аутентификатор: TOTP, 6 цифр, 30 секунд. Затем введите код.';
            $('#totp-code-label').classList.remove('hidden');
            code.required = true;
            submit.textContent = 'Включить 2FA';
            code.focus();
        } else {
            totpEnabled = result.totp_enabled;
            $('#totp-dialog').close();
            if (ws) {
                ws.close();
                ws = null;
                wsConnected = false;
                closeVoicePeers();
                voicePeers.clear();
            }
            connectWs();
            $('#message-status').textContent = totpEnabled ? '2FA включена.' : '2FA отключена.';
        }
    } catch (e) {
        status.textContent = e.message;
    } finally {
        totpChanging = false;
        submit.disabled = false;
        if (!ws) connectWs();
    }
}

// ============================================================
// Переход в чат и загрузка данных
// ============================================================

async function enterChat(account) {
    serversSig = '';
    conversationsSig = '';
    friendsSig = '';
    requestsSig = '';
    myId = account.id;
    $('#current-user').textContent = `${account.avatar_emoji} ${account.display_name || account.username}`;
    $('#login-screen').classList.add('hidden');
    $('#chat-screen').classList.remove('hidden');

    connectWs();
    api('/rtc-config').then(async (res) => {
        if (res.ok) rtcConfig = await res.json();
    }).catch(() => {});
    startSocialSync();
    loadProfile();

    await Promise.all([loadServers(), loadConversations(), loadFriends(), loadRequests(), loadRoomInvites()]).catch(() => {});
    const invited = new URL(location.href).searchParams.get('invite');
    if (invited && cryptoSession?.id === account.id) await joinServer(invited);
}

// Синхронизируем социальные списки даже при активном WebSocket.
// Это страховка от потерянных событий и устаревшей вкладки.
function startSocialSync() {
    if (socialSyncTimer) return;
    socialSyncTimer = setInterval(() => {
        if (!cryptoSession) {
            stopSocialSync();
            return;
        }
        // Свёрнутая вкладка списки не смотрит: не гоняем трафик и рендеры впустую.
        if (document.hidden || backgroundSync) return;
        backgroundSync = true;
        Promise.allSettled([loadServers(), loadRequests(), loadRoomInvites(), loadFriends(), loadConversations(), BelkaDirectory.refresh()]).finally(() => { backgroundSync = false; });
    }, 60_000);
}

function stopSocialSync() {
    if (socialSyncTimer) {
        clearInterval(socialSyncTimer);
        socialSyncTimer = null;
    }
}

async function loadServers(attempt = 0) {
    const session = cryptoSession;
    if (!session) return;
    let res;
    try {
        res = await api('/servers');
    } catch (error) {
        if (attempt < 1 && cryptoSession === session) {
            await new Promise((resolve) => setTimeout(resolve, 600));
            return loadServers(attempt + 1);
        }
        throw error;
    }
    if (!res.ok) {
        if (attempt < 1 && res.status >= 500 && cryptoSession === session) {
            await new Promise((resolve) => setTimeout(resolve, 600));
            return loadServers(attempt + 1);
        }
        return;
    }
    const list = await res.json();
    if (cryptoSession !== session) return;
    const sig = JSON.stringify(list);
    const box = document.getElementById('server-list');
    const domEmpty = !box || box.childElementCount === 0;
    if (sig === serversSig && !domEmpty) return;
    serversSig = sig;
    servers = list;
    if (activeServerId !== null && !servers.some((server) => server.id === activeServerId)) {
        selectHome();
    } else {
        renderServers();
    }
}

function openServerLeaveModal(server) {
    const isOwner = Number(server.owner_id) === Number(myId);
    const body = document.createElement('div');
    body.className = 'server-leave-card';
    const head = document.createElement('div');
    head.className = 'server-leave-head';
    const icon = document.createElement('span');
    icon.className = 'server-leave-icon';
    icon.textContent = [...String(server.name || '')].slice(0, 2).join('').toUpperCase();
    const copy = document.createElement('div');
    copy.className = 'server-leave-copy';
    const name = document.createElement('strong');
    name.textContent = server.name || '';
    const subtitle = document.createElement('small');
    subtitle.textContent = BelkaI18n.t(isOwner ? 'Вы владелец этого сервера' : 'Вы участник этого сервера');
    copy.append(name, subtitle);
    head.append(icon, copy);
    const text = document.createElement('p');
    text.className = 'ui-text';
    text.textContent = BelkaI18n.t(isOwner
        ? 'Владелец не может покинуть сервер. Удалите сервер в настройках, если он больше не нужен.'
        : 'Вы действительно хотите покинуть этот сервер? Вы больше не будете видеть его каналы и сообщения, пока вас снова не пригласят.');
    body.append(head, text);
    const actions = isOwner
        ? [{ label: BelkaI18n.t('Понятно'), value: null, kind: 'primary' }]
        : [
            { label: BelkaI18n.t('Отмена'), value: null },
            { label: BelkaI18n.t('Покинуть сервер'), value: 'leave', kind: 'danger' },
        ];
    BelkaUI.modal({
        title: BelkaI18n.t('Покинуть сервер'),
        body,
        actions,
        dialogClass: 'server-leave-dialog',
        focusInput: false,
    }).then(async (value) => {
        if (value !== 'leave') return;
        try {
            const res = await api(`/servers/${server.id}/leave`, 'POST', {});
            if (!res.ok) throw new Error(await errorText(res));
            if (Number(activeServerId) === Number(server.id)) {
                activeServerId = null;
                selectHome();
            }
            await loadServers();
            toast(BelkaI18n.t('Вы покинули сервер'));
        } catch (error) {
            toast(error.message, 'error');
        }
    });
}

function renderServers() {
    const active = servers.find((server) => server.id === activeServerId);
    $('#btn-home').classList.toggle('selected', !active);
    $('#btn-home').setAttribute('aria-pressed', String(!active));
    $('#server-list').replaceChildren(...servers.map((server) => {
        const button = document.createElement('button');
        button.type = 'button';
        button.className = 'server-icon';
        button.classList.toggle('selected', server.id === activeServerId);
        button.setAttribute('aria-pressed', String(server.id === activeServerId));
        button.setAttribute('aria-label', server.name);
        button.title = server.name;
        button.textContent = [...server.name].slice(0, 2).join('').toUpperCase();
        button.onclick = () => selectServer(server);
        button.oncontextmenu = (event) => {
            event.preventDefault();
            openServerLeaveModal(server);
        };
        return button;
    }));
    $('#sidebar-title').textContent = active?.name || 'Belka';
    $('#home-panel').classList.toggle('hidden', Boolean(active));
    $('#server-panel').classList.toggle('hidden', !active);
    if (!active) return;
    $('#server-summary').textContent = `${roleLabels[active.role]} · ${active.member_count} / 64`;
    // Каналы и кнопки рисует консоль сервера: она знает и типы каналов, и
    // права из ответа /servers, а не только слово 'admin' в карточке сервера.
    BelkaConsole.showServer(active);
}

function selectHome() {
    activeServerId = null;
    openConversation(null, 'Выберите беседу', null);
    renderServers();
}

function selectServer(server) {
    // Сначала запоминаем сервер, потом просим консоль открыть его первый
    // текстовый канал: у сервера их может быть несколько, и «channel_id»
    // из карточки — только первый созданный.
    activeServerId = server.id;
    renderServers();
    return BelkaConsole.openServer(server).catch(() => {
        if (activeServerId === server.id) openConversation(server.channel_id || null, server.name, 'server');
    });
}

// Участники, роли и каналы живут в одном окне — консоли сервера (console.js). Раньше здесь был
// отдельный диалог со списком участников: он умел только гнать promote/demote по текстовой роли
// и не знал ни про ранги, ни про цвета. Две разные правды об одном сервере — хуже одной.
function openServerConsole(tab = 'members') {
    if (activeServerId === null) return;
    BelkaConsole.open(tab).catch((e) => BelkaUI.alert(e.message, { title: 'Консоль сервера' }));
}

async function createServer() {
    const name = (await BelkaUI.prompt({ title: 'Новый сервер', label: 'Название', maxlength: 64 }))?.trim();
    if (!name) return;
    try {
        const res = await api('/servers', 'POST', { name });
        if (!res.ok) throw new Error(await errorText(res));
        const server = await res.json();
        servers = [server, ...servers.filter((entry) => entry.id !== server.id)];
        selectServer(server);
    } catch (e) {
        BelkaUI.alert(e.message, { title: 'Не получилось создать сервер' });
    }
}

async function createInvite() {
    try {
        await showInviteLink(await inviteLink(activeServerId));
    } catch (e) {
        BelkaUI.alert(e.message, { title: 'Приглашение не создано' });
    }
}

async function inviteLink(serverId) {
    const res = await api(`/servers/${serverId}/invite`, 'POST', { expires_hours: 24, max_uses: 1 });
    if (!res.ok) throw new Error(await errorText(res));
    const invite = await res.json();
    const url = new URL('/', location.href);
    url.searchParams.set('invite', invite.code);
    return url.href;
}

async function inviteFriend() {
    const server = servers.find(({ id }) => id === activeServerId);
    if (!server?.permissions?.invite) return;
    try {
        const res = await api('/friends');
        if (!res.ok) throw new Error(await errorText(res));
        const friends = await res.json();
        if (!friends.length) {
            await BelkaUI.alert('Сначала добавьте человека в друзья.', { title: 'Нет друзей для приглашения' });
            return;
        }
        const select = document.createElement('select');
        select.className = 'ui-input';
        select.setAttribute('aria-label', 'Друг');
        for (const friend of friends) {
            const option = new Option(`${friend.avatar_emoji} ${friend.display_name || friend.username}`, friend.username);
            select.add(option);
        }
        const confirmed = await BelkaUI.modal({
            title: `Пригласить друга на «${server.name}»`,
            body: select,
            actions: [{ label: 'Отмена', value: false }, { label: 'Отправить в личку', value: true, kind: 'primary' }],
        });
        if (!confirmed) return;
        const dm = await api('/dm', 'POST', { username: select.value });
        if (!dm.ok) throw new Error(await errorText(dm));
        await postEncryptedMessage(cryptoSession, (await dm.json()).id, await inviteLink(server.id));
        toast(`Приглашение отправлено: ${select.value}`);
    } catch (error) {
        await BelkaUI.alert(error.message, { title: 'Не удалось пригласить друга' });
    }
}

// Ссылку не показываем в системном prompt: там нельзя выделить текст
// одной кнопкой и невозможно объяснить срок жизни приглашения.
async function showInviteLink(link) {
    const box = document.createElement('div');
    box.className = 'ui-invite';
    const field = document.createElement('input');
    field.className = 'ui-input';
    field.value = link;
    field.readOnly = true;
    box.appendChild(field);
    const hint = document.createElement('p');
    hint.className = 'ui-hint';
    hint.textContent = 'Одноразовая ссылка, действует 24 часа.';
    box.appendChild(hint);
    await BelkaUI.modal({
        title: 'Приглашение на сервер',
        body: box,
        actions: [
            {
                label: 'Скопировать',
                value: 'copy',
                kind: 'primary',
            },
            { label: 'Закрыть', value: null },
        ],
    }).then(async (action) => {
        if (action !== 'copy') return;
        try {
            await navigator.clipboard.writeText(link);
            toast('Ссылка скопирована');
        } catch (_) {
            field.select();
            toast('Выделите и скопируйте вручную');
        }
    });
}

async function joinServer(code, confirmed = false) {
    try {
        const path = '/invites/' + encodeURIComponent(code);
        if (!confirmed) {
            const preview = await api(path);
            if (!preview.ok) throw new Error(await errorText(preview));
            const invite = await preview.json();
            const card = document.createElement('div');
            card.className = 'invite-card';
            card.textContent = `${invite.server_name} · ${invite.member_count} участников`;
            if (!(await BelkaUI.modal({
                title: 'Приглашение на сервер', body: card,
                actions: [{ label: 'Отмена', value: false }, { label: 'Вступить', value: true, kind: 'primary' }],
            }))) return;
        }
        const res = await api(path + '/join', 'POST');
        if (!res.ok) throw new Error(await errorText(res));
        const server = await res.json();
        servers = [server, ...servers.filter((entry) => entry.id !== server.id)];
        selectServer(server);
        const url = new URL(location.href);
        url.searchParams.delete('invite');
        history.replaceState(null, '', url);
    } catch (e) {
        BelkaUI.alert(e.message, { title: 'Не удалось вступить' });
    }
}


// Удаление диалога/канала с сервера: ПКМ по пункту списка (сайт) —
// модальное окно BelkaUI вместо нативного контекстного меню.
async function deleteConversationWithConfirm(id, label, what = 'диалог') {
    const isGroup = what === 'группу';
    const isChannel = what === 'текстовый канал' || what === 'голосовой канал' || what === 'канал';
    const message = isChannel
        ? `Удалить канал «${label}»? Переписка в нём удалится вместе с каналом.`
        : isGroup
            ? 'Удалить группу безвозвратно? Сообщения и вся информация будут удалены с сервера у всех участников.'
            : 'Удалить диалог безвозвратно? Сообщения и вся информация будут удалены с сервера у всех участников.';
    const okLabel = isChannel ? 'Удалить канал' : isGroup ? 'Удалить группу' : 'Удалить диалог';
    const action = await BelkaUI.modal({
        title: label,
        body: `<p class="ui-text">${BelkaI18n.t(message)}</p>`,
        actions: [
            { label: 'Отмена', value: null },
            { label: BelkaI18n.t(okLabel), value: 'delete', kind: 'danger' },
        ],
        focusInput: false,
    });
    if (action !== 'delete') return;
    try {
        const res = await api(`/conversations/${id}`, 'DELETE');
        if (!res.ok) throw new Error(await errorText(res));
        if (activeConversationId === id) await openConversation(null, 'Выберите беседу', null);
        await loadConversations();
        toast('Удалено');
    } catch (error) {
        toast(error.message, 'error');
    }
}

async function loadConversations() {
    const res = await api('/conversations');
    if (!res.ok) return;

    const conversations = (await res.json()).slice().sort((a, b) =>
        Math.max(conversationActivity.get(b.id) || 0, b.updated_at || 0)
        - Math.max(conversationActivity.get(a.id) || 0, a.updated_at || 0));
    const sig = `${activeConversationId}|${JSON.stringify(conversations)}`;
    if (sig === conversationsSig) return;
    conversationsSig = sig;
    const list = $('#conversation-list');
    const scroll = list.scrollTop;
    list.innerHTML = '';

    for (const c of conversations) {
        const item = document.createElement('div');
        item.className = 'list-item';
        if (c.id === activeConversationId) item.classList.add('active');

        const label = c.name || 'Без названия';
        const icon = c.kind === 'group' ? '#' : '@';

        item.innerHTML = `
            <span class="avatar">${escapeHtml(icon)}</span>
            <span class="label">${escapeHtml(label)}</span>
            ${Number(c.unread) > 0 ? `<span class="unread-badge">${Number(c.unread) > 99 ? '99+' : Number(c.unread)}</span>` : ''}
        `;
        item.dataset.conversationId = c.id;
        item.onclick = () => openConversation(c.id, label, c.kind);
        item.oncontextmenu = (event) => {
            event.preventDefault();
            deleteConversationWithConfirm(c.id, label, c.kind === 'group' ? 'группу' : 'диалог');
        };
        list.appendChild(item);
    }

    if (conversations.length === 0) {
        list.innerHTML = '<div class="placeholder" style="padding:12px">Пока нет бесед</div>';
    }
    list.scrollTop = scroll;
}

function showMessageNotification(data, systemCall = null) {
    if (!('Notification' in window) || Notification.permission !== 'granted' || !document.hidden) return;
    const name = systemCall
        ? (systemCall.caller_name || 'Belka')
        : (data.display_name || data.username || 'Belka');
    const body = systemCall
        ? BelkaI18n.t(systemCall.group ? 'Пропущенный групповой звонок' : 'Пропущенный звонок')
        : 'новое сообщение';
    const note = new Notification(`${name}: ${body}`, {
        tag: `belka-msg-${data.conversation_id}`,
    });
    note.onclick = () => {
        window.focus();
        note.close();
        void openConversation(data.conversation_id, data.name || name, data.kind || 'dm');
    };
}

// ============================================================
// Друзья
// ============================================================

// Загружает список друзей в сайдбар (клик — начать личную переписку).
async function loadFriends() {
    const res = await api('/friends');
    if (!res.ok) return;

    const friends = await res.json();
    const sig = JSON.stringify(friends);
    if (sig === friendsSig) return;
    friendsSig = sig;
    const list = $('#friend-list');
    list.innerHTML = '';

    if (friends.length === 0) {
        list.innerHTML = '<div class="placeholder" style="padding:8px">Пока нет друзей</div>';
        return;
    }

    for (const f of friends) {
        const item = document.createElement('div');
        item.className = 'list-item';
        item.dataset.friend = f.id;
        item.innerHTML = `
            <span class="avatar">${escapeHtml(f.avatar_emoji)}</span>
            <span class="actions"><button class="btn-decline" title="Удалить">×</button></span>
        `;
        const label = BelkaDirectory.link(f.id, f.display_name || f.username, null);
        label.classList.add('label');
        item.querySelector('.avatar').after(label, BelkaDirectory.status(f.presence_status === 'dnd' && f.online ? 'dnd' : f.online));
        item.onclick = () => startDm(f.username);
        item.querySelector('.btn-decline').onclick = (e) => {
            e.stopPropagation();
            removeFriend(f.id);
        };
        list.appendChild(item);
    }
}

// Загружает входящие заявки в друзья.
async function loadRequests() {
    const res = await api('/friends/requests');
    if (!res.ok) return;

    const requests = await res.json();
    const sig = JSON.stringify(requests);
    if (sig === requestsSig) return;
    requestsSig = sig;
    const list = $('#request-list');
    list.innerHTML = '';

    if (requests.length === 0) {
        list.innerHTML = '<div class="placeholder" style="padding:8px">Нет входящих заявок</div>';
        return;
    }

    for (const r of requests) {
        const item = document.createElement('div');
        item.className = 'list-item';
        item.innerHTML = `
            <span class="avatar">${escapeHtml(r.avatar_emoji)}</span>
            <span class="label">${escapeHtml(r.display_name || r.username)}</span>
            <span class="actions">
                <button class="btn-accept" title="Принять">✓</button>
                <button class="btn-decline" title="Отклонить">✗</button>
            </span>
        `;
        item.querySelector('.btn-accept').onclick = () => acceptRequest(r.id);
        item.querySelector('.btn-decline').onclick = () => declineRequest(r.id);
        const label = BelkaDirectory.link(r.from_user, r.username, null);
        label.classList.add('label');
        item.querySelector('.label').replaceWith(label);
        list.appendChild(item);
    }
}

async function loadRoomInvites() {
    const res = await api('/room-invites');
    if (!res.ok) return;
    const list = $('#room-invite-list');
    list.replaceChildren();
    const invites = await res.json();
    for (const invite of invites) {
        const row = document.createElement('div');
        row.className = 'list-item';
        const label = document.createElement('span');
        label.className = 'label';
        const inviteText = {
            en: '{inviter} invited you to "{room}"',
            zh: '{inviter} 邀请你加入“{room}”',
            hi: '{inviter} ने आपको “{room}” में आमंत्रित किया',
            ru: '{inviter} приглашает в «{room}»',
        }[BelkaI18n.lang] || '{inviter} invited you to "{room}"';
        label.textContent = inviteText
            .replace('{inviter}', invite.inviter_name)
            .replace('{room}', invite.conversation_name);
        row.appendChild(label);
        const actions = document.createElement('span');
        actions.className = 'actions';
        for (const [action, title] of [['accept', BelkaI18n.t('Принять')], ['decline', BelkaI18n.t('Отклонить')]]) {
            const button = document.createElement('button');
            button.className = action === 'accept' ? 'btn-accept' : 'btn-decline';
            button.title = title;
            button.textContent = action === 'accept' ? '✓' : '✗';
            button.onclick = async () => {
                const reply = await api(`/room-invites/${invite.id}/${action}`, 'POST');
                if (!reply.ok) return;
                await loadRoomInvites();
                if (action === 'accept') await loadConversations();
            };
            actions.appendChild(button);
        }
        row.appendChild(actions);
        list.appendChild(row);
    }
}


// Ищет пользователей по имени и показывает результаты.
async function searchUsers(query) {
    const list = $('#search-results');
    if (!query) {
        list.innerHTML = '';
        return;
    }

    const res = await api('/users?query=' + encodeURIComponent(query));
    if (!res.ok) return;

    const users = await res.json();
    list.innerHTML = '';

    if (users.length === 0) {
        list.innerHTML = '<div class="placeholder" style="padding:8px">Никого не найдено</div>';
        return;
    }

    for (const u of users) {
        const item = document.createElement('div');
        item.className = 'list-item';
        item.innerHTML = `
            <span class="avatar">${escapeHtml(u.avatar_emoji)}</span>
            <span class="label">${escapeHtml(u.display_name || u.username)}${u.account_no ? ` · #${Number(u.account_no)}` : ''}</span>
            <span class="actions"><button class="btn-accept" title="Добавить в друзья">+</button></span>
        `;
        item.querySelector('.btn-accept').onclick = () => sendFriendRequest(u.username);
        const display = (u.display_name || u.username) + (u.account_no ? ` · #${u.account_no}` : '');
        const label = BelkaDirectory.link(u.id, display, null);
        label.classList.add('label');
        item.querySelector('.label').replaceWith(label);
        list.appendChild(item);
    }
}

// Отправляет заявку в друзья.
async function sendFriendRequest(username) {
    const res = await api('/friends/requests', 'POST', { username });
    if (!res.ok) {
        BelkaUI.alert(await errorText(res), { title: 'Заявка не отправлена' });
        return;
    }
    // Обновляем результаты поиска.
    await searchUsers($('#user-search').value.trim());
}

async function acceptRequest(id) {
    const res = await api('/friends/requests/' + id + '/accept', 'POST');
    if (!res.ok) return;
    await Promise.all([loadRequests(), loadFriends()]);
}

async function declineRequest(id) {
    const res = await api('/friends/requests/' + id + '/decline', 'POST');
    if (!res.ok) return;
    await loadRequests();
}

async function removeFriend(id) {
    const res = await api('/friends/' + id, 'DELETE');
    if (!res.ok) return;
    await loadFriends();
}

// ============================================================
// Группы и сообщения
// ============================================================

function renderChatSubtitle() {
    const el = document.getElementById('chat-subtitle');
    if (!el) return;
    if (activeConversationId === null) {
        el.textContent = 'Выберите сервер, группу или личную переписку';
        return;
    }
    // Список участников группы хранится отдельно: его больше не перетирает
    // загрузка истории, выход из звонка или повторное открытие чата.
    if (activeConversationKind === 'group' && groupMembersFor === activeConversationId && groupMembers.length) {
        el.textContent = BelkaI18n.t('Участники') + ': ' + groupMembers.map((member) =>
            `${member.avatar_emoji || ''} ${member.display_name || member.username}`.trim()).join(' · ');
        return;
    }
    el.textContent = 'Сквозное шифрование';
}

function scrollToMessage(id) {
    const box = document.getElementById('messages');
    const target = box?.querySelector(`.message[data-id="${Number(id)}"]`);
    if (!target) {
        toast(BelkaI18n.t('Сообщение не загружено — загрузите более старые'));
        return;
    }
    target.scrollIntoView({ behavior: 'smooth', block: 'center' });
    target.classList.add('message-flash');
    setTimeout(() => target.classList.remove('message-flash'), 1500);
}

async function openConversation(id, label, kind = 'dm') {
    voiceChannelView = null;
    const changed = activeConversationId !== id;
    if (changed) {
        if (activeConversationId !== null) {
            chatDrafts.set(activeConversationId, {text: $('#message-input').value, reply: replyingTo});
            if (chatDrafts.size > 128) chatDrafts.delete(chatDrafts.keys().next().value);
        }
        messagesRequest?.controller.abort();
        messagesRequest = null;
        replyingTo = null;
        $('#reply-banner').classList.add('hidden');
    }
    activeConversationId = id;
    activeConversationKind = kind;
    if (id !== null) api(`/conversations/${id}/read`, 'POST', {}).then(() => {
        conversationsSig = '';
        void loadConversations();
    }).catch(() => {});
    if (kind !== 'server' && activeServerId !== null) {
        activeServerId = null;
        renderServers();
    }
    previousTextTitle = label;
    $('#chat-title').textContent = label;
    groupMembersFor = null;
    groupMembers = [];
    renderChatSubtitle();
    if (id !== null && kind === 'group') {
        const selectedId = id;
        api(`/conversations/${id}/members`).then((res) => res.ok ? res.json() : [])
            .then((members) => {
                if (activeConversationId !== selectedId || !members.length) return;
                groupMembers = members;
                groupMembersFor = selectedId;
                renderChatSubtitle();
            }).catch(() => {});
    }
    if (id !== null) $('.sidebar').classList.remove('mobile-open');
    if (changed) {
        conversationGeneration += 1;
        liveMessages.clear();
        olderMessages.clear();
        hasOlderMessages = false;
        loadedEarlier = false;
        $('#older-messages').classList.add('hidden');
        historyFloor = 0;
        $('#history-reset').classList.add('hidden');
        $('#messages').replaceChildren();
        const saved = chatDrafts.get(id);
        chatDrafts.delete(id);
        $('#message-input').value = saved?.text || '';
        replyingTo = saved?.reply || null;
        if (replyingTo) {
            $('#reply-label').textContent = replyingTo.author + ': ' + replyingTo.text;
            $('#reply-banner').classList.remove('hidden');
        }
        $('#message-status').textContent = '';
        $('#key-dialog').close();
    }

    document.querySelectorAll('#conversation-list .list-item').forEach((el) => {
        el.classList.toggle('active', Number(el.dataset.conversationId) === id);
    });

    $('#message-input').disabled = id === null;
    updateComposer();
    $('#show-keys').classList.toggle('hidden', id === null);
    $('#room-invite').classList.toggle('hidden', kind !== 'group');
    $('#room-invite').disabled = kind !== 'group';
    const blockButton = $('#block-user');
    const showBlock = kind === 'dm' && id !== null;
    blockButton.classList.toggle('hidden', !showBlock);
    if (showBlock) {
        blockButton.textContent = BelkaI18n.t('Заблокировать');
        blockButton.dataset.peer = '';
        syncDmBlockButton(id);
    }

    // Канал мог стать текущим (или перестать быть) — перерисовываем подсветку в сайдбаре.
    BelkaConsole.renderChannels();

    renderVoiceUi();
    renderCallUi();

    await loadMessages();
}

async function conversationKeys(id) {
    const res = await api(`/conversations/${id}/keys`);
    if (!res.ok) throw new Error(await errorText(res));
    return res.json();
}

async function showKeys() {
    const id = activeConversationId;
    try {
        const keys = await conversationKeys(id);
        const rows = await Promise.all(keys.map(async (member) => {
            const row = document.createElement('li');
            const fingerprint = await BelkaCrypto.fingerprint(member.crypto_public_key);
            row.textContent = `${member.avatar_emoji} ${member.username}: ${fingerprint}`;
            return row;
        }));
        if (id !== activeConversationId) return;
        $('#key-list').replaceChildren(...rows);
        if (!$('#key-dialog').open) $('#key-dialog').showModal();
    } catch (e) {
        $('#message-status').textContent = e.message;
    }
}

function setMessagesLoading(on) {
    const el = document.getElementById('messages-loading');
    if (el) el.classList.toggle('hidden', !on);
    // Пустой #messages показывает свой CSS-плейсхолдер «Выбери беседу…» из
    // .messages:empty::before — поверх него индикатор загрузки двоится.
    // На время загрузки плейсхолдер прячем (вернётся, если диалог пуст).
    document.getElementById('messages')?.classList.toggle('is-loading', on);
    const subtitle = document.getElementById('chat-subtitle');
    if (!subtitle) return;
    if (on) {
        subtitle.textContent = '';
    } else {
        renderChatSubtitle();
    }
}

async function loadMessages() {
    if (activeConversationId === null) return;
    const conversationId = activeConversationId;
    const session = cryptoSession;
    const generation = conversationGeneration;
    if (messagesRequest && !messagesRequest.controller.signal.aborted
        && messagesRequest.conversationId === conversationId
        && messagesRequest.session === session && messagesRequest.generation === generation) {
        messagesRequest.refresh = true;
        return;
    }
    messagesRequest?.controller.abort();
    const controller = new AbortController();
    const request = { controller, conversationId, session, generation, refresh: false };
    messagesRequest = request;
    const requestId = ++messageLoadId;
    const isCurrent = () => requestId === messageLoadId
        && generation === conversationGeneration && cryptoSession === session
        && messagesRequest === request;
    // Индикатор показываем только когда коробка пуста (первая загрузка диалога),
    // чтобы обновление уже открытого диалога не мигало.
    const showLoading = !document.querySelector('#messages [data-id]');
    if (showLoading) setMessagesLoading(true);
    const timeout = setTimeout(() => controller.abort(), 8000);
    try {
        const res = await fetch(`/conversations/${conversationId}/messages`, { signal: controller.signal });
        if (!res.ok) throw new Error(await errorText(res));
        const messages = await res.json();
        if (!isCurrent()) return;
        const floor = Number(res.headers.get('x-belka-history-floor') || 0);
        const weekly = res.headers.get('x-belka-weekly-history') === '1';
        if (floor > historyFloor) {
            if ($('#messages [data-id]') && Number($('#messages [data-id]').dataset.id) < floor) showHistoryNotice();
            historyFloor = floor;
            for (const id of olderMessages.keys()) if (id < floor) olderMessages.delete(id);
            loadedEarlier = false;
        }
        const history = await Promise.all(messages.filter((message) => message.id >= historyFloor)
            .map((message) => readMessage(session, message)));
        if (!isCurrent()) return;
        if (weekly) for (const message of history) olderMessages.set(message.id, message);
        const merged = weekly ? new Map(olderMessages) : new Map(history.map((message) => [message.id, message]));
        const newest = messages.at(-1)?.id || 0;
        for (const [id, message] of liveMessages) {
            if (id > newest && id >= historyFloor) merged.set(id, message);
            else if (!merged.has(id)) liveMessages.delete(id);
        }
        if (weekly && !loadedEarlier) hasOlderMessages = messages.length === 100;
        $('#older-messages').classList.toggle('hidden', !weekly || !hasOlderMessages);
        renderMessages([...merged.values()].sort((a, b) => a.id - b.id));
    } catch (e) {
        if (isCurrent()) $('#message-status').textContent = e.message;
    } finally {
        clearTimeout(timeout);
        if (isCurrent() && showLoading) setMessagesLoading(false);
        if (messagesRequest === request) {
            const refresh = isCurrent() && request.refresh;
            messagesRequest = null;
            if (refresh) void loadMessages();
        }
    }
}

function showHistoryNotice() {
    $('#history-reset').classList.remove('hidden');
    clearTimeout(historyNoticeTimer);
    historyNoticeTimer = setTimeout(() => $('#history-reset').classList.add('hidden'), 3000);
}

$('#older-messages').onclick = async () => {
    const button = $('#older-messages');
    const before = Number($('#messages [data-id]')?.dataset.id);
    const session = cryptoSession;
    const generation = conversationGeneration;
    if (!before || button.disabled) return;
    button.disabled = true;
    try {
        const res = await api(`/conversations/${activeConversationId}/messages?before=${before}`);
        if (!res.ok) throw new Error(await errorText(res));
        const rows = await res.json();
        const page = await Promise.all(rows.map((message) => readMessage(session, message)));
        if (cryptoSession !== session || conversationGeneration !== generation) return;
        const box = $('#messages');
        const offset = box.scrollHeight - box.scrollTop;
        const nodes = [];
        bulkRendering = true;
        for (const message of page) {
            if (message.id < historyFloor || box.querySelector(`[data-id="${message.id}"]`)) continue;
            olderMessages.set(message.id, message);
            nodes.push(messageElement(message));
        }
        bulkRendering = false;
        box.prepend(...nodes);
        applyMessageAuthorGrouping(box);
        box.scrollTop = Math.max(0, box.scrollHeight - offset);
        // Срезаем самые старые узлы сверх 400, чтобы длинная история
        // не распухала в RAM; карта olderMessages их отпускает тоже —
        // при необходимости догрузятся снова по кнопке выше.
        let excess = box.querySelectorAll('[data-id]').length - 400;
        while (excess > 0) {
            const first = box.querySelector('[data-id]');
            if (!first) break;
            const removedHeight = first.offsetHeight;
            olderMessages.delete(Number(first.dataset.id));
            first.remove();
            box.scrollTop = Math.max(0, box.scrollTop - removedHeight);
            excess--;
        }
        applyMessageAuthorGrouping(box);
        hasOlderMessages = rows.length === 100;
        loadedEarlier = true;
        button.classList.toggle('hidden', !hasOlderMessages);
    } catch (error) {
        if (conversationGeneration === generation) $('#message-status').textContent = error.message;
    } finally { button.disabled = false; }
};

async function readMessage(session, message) {
    if (message && message.system && message.system.kind === 'call') {
        return { ...message, text: '', system: message.system };
    }
    try {
        const text = await BelkaCrypto.decrypt(session, message);
        const envelope = parseReplyEnvelope(text);
        return envelope ? { ...message, text: envelope.text, reply: envelope.reply } : { ...message, text };
    } catch (e) {
        return { ...message, text: `Не удалось расшифровать сообщение. ${e.message}` };
    }
}

function parseReplyEnvelope(text) {
    try {
        const value = JSON.parse(text);
        if (value?.belka_reply_v1 && typeof value.text === 'string') {
            return { text: value.text, reply: value.belka_reply_v1 };
        }
    } catch (_) {}
    return null;
}

async function appendLiveMessage(message) {
    const generation = conversationGeneration;
    const session = cryptoSession;
    const decoded = await readMessage(session, message);
    if (generation !== conversationGeneration || cryptoSession !== session || message.id < historyFloor
        || message.conversation_id !== activeConversationId) return;
    const box = $('#messages');
    liveMessages.set(message.id, decoded);
    if (liveMessages.size > 100) {
        liveMessages.delete(Math.min(...liveMessages.keys()));
    }
    if (box.querySelector(`[data-id="${message.id}"]`)) return;
    const atBottom = box.scrollHeight - box.clientHeight - box.scrollTop < 50;
    box.querySelector('.placeholder')?.remove();
    const next = [...box.children].find((item) => Number(item.dataset.id) > message.id);
    box.insertBefore(messageElement(decoded), next || null);
    if (!rtcConfig.weeklyHistory && box.childElementCount > 100) box.firstElementChild.remove();
    applyMessageAuthorGrouping(box);
    if (atBottom) box.scrollTop = box.scrollHeight;
}


function formatCallDuration(total) {
    const secs = Math.max(0, Math.floor(Number(total) || 0));
    const hours = Math.floor(secs / 3600);
    const minutes = Math.floor((secs % 3600) / 60);
    const seconds = secs % 60;
    return hours > 0
        ? `${hours}:${String(minutes).padStart(2, '0')}:${String(seconds).padStart(2, '0')}`
        : `${minutes}:${String(seconds).padStart(2, '0')}`;
}

// Системное embedded-сообщение о звонке (лички и группы, не серверные каналы).
function callMessageElement(m) {
    const sys = m.system || {};
    const missed = sys.status === 'missed';
    const caller = Number(sys.caller_id) === Number(myId);
    let title;
    if (missed) {
        title = sys.group
            ? BelkaI18n.t('Пропущенный групповой звонок')
            : (caller ? BelkaI18n.t('Нет ответа') : BelkaI18n.t('Пропущенный звонок'));
    } else {
        title = sys.group ? BelkaI18n.t('Групповой звонок завершён') : BelkaI18n.t('Звонок завершён');
    }
    const duration = missed ? '' : formatCallDuration(sys.duration);
    const div = document.createElement('div');
    div.className = 'message message-system ' + (missed ? 'missed' : 'ended')
        + (bulkRendering ? ' no-anim' : '');
    if (m.id !== undefined && m.id !== null) div.dataset.id = String(m.id);
    div.dataset.userId = '0';
    div.dataset.minute = Math.floor((m.created_at || 0) / 60);
    const stamp = m.created_at > 0 ? `${formatDate(m.created_at)} ${formatTime(m.created_at)}` : '';
    div.innerHTML = `
        <div class="call-embed" role="note">
            <span class="call-embed-icon" aria-hidden="true">
                <svg viewBox="0 0 24 24" focusable="false"><use href="#i-phone"/></svg>
            </span>
            <span class="call-embed-copy">
                <strong>${escapeHtml(title)}</strong>
                ${duration ? `<small>${escapeHtml(duration)}</small>` : ''}
            </span>
            ${stamp ? `<span class="call-embed-time">${escapeHtml(stamp)}</span>` : ''}
        </div>
    `;
    return div;
}

// Создаёт DOM-элемент одного сообщения.
function messageElement(m) {
    if (m && m.system && m.system.kind === 'call') return callMessageElement(m);
    const voice = parseVoiceMarker(m.text);
    const own = m.user_id === myId;
    const div = document.createElement('div');
    div.className = 'message' + (own ? ' own' : '') + (bulkRendering ? ' no-anim' : '');
    div.dataset.id = m.id;
    div.dataset.userId = m.user_id;
    div.dataset.minute = Math.floor(m.created_at / 60);
    if (m.reply && Number(m.reply.id) > 0) div.dataset.replyTo = String(m.reply.id);
    div.innerHTML = `
        <div class="message-row">
            <span class="message-avatar">${escapeHtml(m.avatar_emoji || '')}</span>
            <div class="msg-body"><div class="bubble">${escapeHtml(voice ? 'Голосовое сообщение' : m.text)}</div></div>
        </div>
    `;
    const bubbleEl = div.querySelector('.bubble');
    if (bubbleEl && m.created_at > 0) {
        const stamp = document.createElement('span');
        stamp.className = 'message-time';
        stamp.textContent = `${formatDate(m.created_at)} ${formatTime(m.created_at)}`;
        bubbleEl.append(stamp);
    }
    if (m.reply && typeof m.reply === 'object') {
        const quote = document.createElement('div');
        quote.className = 'message-reply';
        quote.textContent = `↪ ${m.reply.author || ''}: ${m.reply.text || ''}`;
        if (Number(m.reply.id) > 0) {
            quote.dataset.replyTo = String(m.reply.id);
            quote.setAttribute('role', 'button');
            quote.tabIndex = 0;
            quote.title = BelkaI18n.t('Перейти к исходному сообщению');
            quote.onclick = () => scrollToMessage(m.reply.id);
            quote.onkeydown = (event) => {
                if (event.key === 'Enter' || event.key === ' ') {
                    event.preventDefault();
                    scrollToMessage(m.reply.id);
                }
            };
        }
        (div.querySelector('.msg-body') || div).before(quote);
    }
    // Аватарка теперь отдельным микробабblem — дублировать эмодзи в имени не надо.
    const author = BelkaDirectory.link(m.user_id, `${m.display_name || m.username}`, activeServerId, m.role_color);
    (div.querySelector('.msg-body') || div).prepend(author);
    if (voice) appendVoiceCards(div, voice, own);
    else {
        appendInviteCards(div, m.text);
        appendFileCards(div, m.text);
    }
    if (m.reactions?.length) renderMessageReactions(div, m.reactions);
    div.oncontextmenu = (event) => {
        event.preventDefault();
        void messageContextMenu(div, m);
    };
    return div;
}

async function messageContextMenu(messageEl, m) {
    const voice = parseVoiceMarker(m.text);
    const text = voice ? 'Голосовое сообщение' : m.text;
    const actions = [
        { label: BelkaI18n.t('Ответить'), value: 'reply' },
        { label: BelkaI18n.t('Копировать сообщение'), value: 'copy' },
        { label: BelkaI18n.t('Добавить реакцию'), value: 'react' },
    ];
    const own = m.user_id === myId;
    const canModerate = Boolean(myProfile?.is_admin
        || servers.find(({ id }) => id === activeServerId)?.permissions?.manage_server);
    if (own || canModerate) actions.push({ label: 'Удалить', value: 'delete', kind: 'danger' });
    if (own && voice) {
        actions.push({ label: BelkaI18n.t('Отозвать голосовое'), value: 'cancelVoice', kind: 'danger' });
    }
    const action = await BelkaUI.modal({ title: BelkaI18n.t('Сообщение'), body: escapeHtml(text), actions });
    if (action === 'reply') {
        replyingTo = { id: m.id, author: m.username, text: text.slice(0, 240) };
        const replyLabel = {
            en: 'Replying to {author}: {text}',
            zh: '回复 {author}：{text}',
            hi: '{author} को जवाब: {text}',
            ru: 'Ответ {author}: {text}',
        }[BelkaI18n.lang] || 'Replying to {author}: {text}';
        $('#reply-label').textContent = replyLabel
            .replace('{author}', replyingTo.author).replace('{text}', replyingTo.text);
        $('#reply-banner').classList.remove('hidden');
        $('#message-input').focus();
    } else if (action === 'copy') {
        try { await copyMessageText(text); toast(BelkaI18n.t('Скопировано')); }
        catch (_) { toast('Не удалось скопировать', 'error'); }
    } else if (action === 'delete') {
        await deleteMessageWithConfirm(messageEl, m);
    } else if (action === 'cancelVoice') {
        if (!voice) return;
        if (!await BelkaUI.confirm(BelkaI18n.t('Удалить голосовое у всех участников?'), { danger: true, okLabel: BelkaI18n.t('Удалить') })) return;
        const res = await api(`/voice-messages/${voice.id}`, 'DELETE');
        if (!res.ok) { toast(await errorText(res), 'error'); return; }
        messageEl.remove();
    } else if (action === 'react') {
        const emojis = ['👍', '👎', '❤️', '😂', '😮', '😢', '🙏', '🔥', '👏', '🤔'];
        // Меню остаётся доступным после выбора: можно навесить несколько
        // разных реакций подряд, пока не нажмёшь «Отмена».
        let available = [...emojis];
        const emoji = await BelkaUI.modal({
            title: BelkaI18n.t('Выберите реакцию'),
            body: (() => {
                const preview = document.createElement('div');
                preview.className = 'reaction-preview';
                preview.textContent = text;
                return preview;
            })(),
            dialogClass: 'ui-reaction-dialog',
            actions: available.map((value) => ({ label: value, value, kind: 'reaction' })),
        });
        if (!available.includes(emoji)) return;
        const res = await api(`/conversations/${activeConversationId}/messages/${m.id}/reactions`, 'POST', { emoji });
        if (!res.ok) { toast(await errorText(res), 'error'); return; }
        renderMessageReactions(messageEl, await res.json());

    }
}

async function copyMessageText(text) {
    if (navigator.clipboard?.writeText && window.isSecureContext) {
        await navigator.clipboard.writeText(text);
        return;
    }
    const field = document.createElement('textarea');
    field.value = text;
    field.setAttribute('readonly', '');
    field.style.position = 'fixed';
    field.style.opacity = '0';
    document.body.appendChild(field);
    field.select();
    const copied = document.execCommand('copy');
    field.remove();
    if (!copied) throw new Error('Clipboard access unavailable');
}

function renderMessageReactions(messageEl, reactions) {
    let bar = messageEl.querySelector('.message-reactions');
    if (!bar) {
        bar = document.createElement('div');
        bar.className = 'message-reactions';
        (messageEl.querySelector('.msg-body') || messageEl).append(bar);
    }
    bar.replaceChildren();
    for (const reaction of reactions || []) {
        const chip = document.createElement('button');
        chip.type = 'button';
        chip.className = 'reaction-chip' + (reaction.mine ? ' mine' : '');
        chip.textContent = `${reaction.emoji} ${reaction.count}`;
        chip.onclick = async () => {
            if (chip.disabled) return;
            chip.disabled = true;
            const id = Number(messageEl.dataset.id);
            try {
                const res = await api(`/conversations/${activeConversationId}/messages/${id}/reactions`, 'POST', { emoji: reaction.emoji });
                if (res.ok) renderMessageReactions(messageEl, await res.json());
            } finally {
                chip.disabled = false;
            }
        };
        bar.append(chip);
    }
    if (!bar.childElementCount) bar.remove();
}

// ПКМ по сообщению: модальное подтверждение, удаление — и с сервера
// (broadcast уберёт пузырёк у всех остальных участников).
async function deleteMessageWithConfirm(messageEl, m) {
    const own = m.user_id === myId;
    const canModerate = Boolean(myProfile?.is_admin
        || servers.find(({ id }) => id === activeServerId)?.permissions?.manage_server);
    if (!own && !canModerate) {
        await BelkaUI.alert('Удалить можно только своё сообщение. Чужие могут удалять администратор Belka и управляющий сервером.', { title: 'Сообщение' });
        return;
    }
    if (!await BelkaUI.confirm('Удалить сообщение? Оно будет удалено у всех участников на сервере.', { danger: true, okLabel: 'Удалить' })) return;
    try {
        const res = await api(`/conversations/${activeConversationId}/messages/${m.id}`, 'DELETE');
        if (!res.ok) throw new Error(await errorText(res));
        messageEl.remove();
    } catch (error) {
        toast(error.message, 'error');
    }
}

function fmtVoiceDur(sec) {
    const s = Math.max(0, Math.floor(sec));
    return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, '0')}`;
}

function parseVoiceMarker(text) {
    const raw = text.trim();
    if (!raw.startsWith('{"belka-voice"')) return null;
    try {
        const v = JSON.parse(raw);
        const id = Number(v['belka-voice']);
        return Number.isSafeInteger(id) && id > 0 ? { id, dur: Number(v.dur) || 0, key: v.key, mime: v.mime } : null;
    } catch {
        return null;
    }
}

// Голосовое сообщение: файл живёт на сервере ровно до прослушивания
// (сервер удаляет его, когда услышали все получатели; в личке — после тебя).
function appendVoiceCards(message, info, own = false) {
    (message.querySelector('.msg-body') || message).querySelector('.bubble')?.remove();
    const card = document.createElement('div');
    card.className = 'voice-card';
    card.dataset.voiceId = info.id;
    const play = document.createElement('button');
    play.type = 'button';
    play.className = 'voice-play';
    play.textContent = '▶';
    play.title = own ? 'Прослушать (можно повторять)' : 'Прослушать (сообщение удалится после прослушивания)';
    play.setAttribute('aria-label', 'Прослушать голосовое сообщение');
    const bars = document.createElement('span');
    bars.className = 'voice-bars';
    for (let i = 0; i < 14; i++) {
        const bar = document.createElement('i');
        bar.style.height = `${6 + ((info.id * (i + 7) * 13) % 16)}px`;
        bars.append(bar);
    }
    const dur = document.createElement('span');
    dur.className = 'voice-dur';
    dur.textContent = fmtVoiceDur(info.dur);
    const status = document.createElement('span');
    status.className = 'voice-status-text';
    card.append(play, bars, dur, status);
    let url = null;
    let audio = null;
    play.onclick = async () => {
        if (audio && !audio.paused) {
            audio.pause();
            play.textContent = '▶';
            return;
        }
        if (!url) {
            play.disabled = true;
            status.textContent = 'Загрузка…';
            const controller = new AbortController();
            const timeout = setTimeout(() => controller.abort(), 8000);
            try {
                const res = await fetch(`/voice-messages/${info.id}`, { signal: controller.signal });
                if (!res.ok) throw new Error('gone');
                let blob = await res.blob();
                if (info.key !== undefined) {
                    if (blob.size > 1_000_028) throw new Error('Invalid voice size');
                    const mime = ['audio/ogg', 'audio/mp4', 'audio/webm', 'audio/mpeg', 'audio/wav'].includes(info.mime)
                        ? info.mime : 'audio/webm';
                    blob = new Blob([await BelkaCrypto.openBlob('voice', info.key, await blob.arrayBuffer())], { type: mime });
                }
                clearTimeout(timeout);
                if (!blob.size || !message.isConnected) throw new Error('empty or detached');
                url = URL.createObjectURL(blob);
                audio = new Audio(url);
                audio.onended = () => {
                    if (own) {
                        // Отправитель может слушать своё сообщение сколько угодно.
                        play.textContent = '▶';
                        status.textContent = 'Прослушано';
                        return;
                    }
                    URL.revokeObjectURL(url);
                    url = null;
                    audio = null;
                    play.disabled = true;
                    play.textContent = '✓';
                    status.textContent = 'Прослушано';
                    card.classList.add('voice-played');
                    // Дослушал до конца: подтверждаем серверу — он удалит файл,
                    // голосовое и само сообщение (придёт message_deleted).
                    const currentId = Number(message.dataset.id) || 0;
                    fetch(`/voice-messages/${info.id}/listened`, {
                        method: 'POST',
                        headers: { 'Content-Type': 'application/json' },
                        body: JSON.stringify({ message_id: currentId || null }),
                    }).catch(() => {});
                    playNextVoiceAfter(currentId);
                };
                audio.onpause = () => { if (audio && !audio.ended) play.textContent = '▶'; };
                audio.onplay = () => { play.textContent = '⏸'; };
            } catch (error) {
                clearTimeout(timeout);
                // Раньше при любом сбое оставалось «Загрузка…» и кнопка
                // навсегда блокировалась. Теперь ошибка видна и повторима.
                status.textContent = error?.name === 'AbortError'
                    ? 'Не удалось загрузить голосовое'
                    : 'Голосовое недоступно';
                play.disabled = false;
                play.textContent = '▶';
                return;
            }
            play.disabled = false;
        }
        if (own && audio) audio.currentTime = 0;
        audio?.play().catch(() => {});
    };
    (message.querySelector('.msg-body') || message).append(card);
}

function appendInviteCards(message, text) {
    const codes = new Set();
    for (const match of text.matchAll(/https?:\/\/[^\s<>]+/g)) {
        let url;
        try { url = new URL(match[0]); } catch (_) { continue; }
        const code = url.pathname === '/' && url.searchParams.get('invite');
        if (typeof code !== 'string' || !/^[a-zA-Z0-9_-]{8,100}$/.test(code)) continue;
        codes.add(code);
        if (codes.size >= 2) break;
    }
    for (const code of codes) {
        api(`/invites/${encodeURIComponent(code)}`).then(async (res) => {
            if (!res.ok || !message.isConnected) return;
            const invite = await res.json();
            const card = document.createElement('div');
            card.className = 'invite-card';
            const details = document.createElement('strong');
            details.textContent = `${invite.server_name} · ${invite.member_count} участников`;
            const join = document.createElement('button');
            join.className = 'ui-button primary';
            join.type = 'button';
            join.textContent = 'Вступить';
            join.onclick = async () => {
                join.disabled = true;
                await joinServer(code, true);
                join.disabled = false;
            };
            card.append(details, join);
            (message.querySelector('.msg-body') || message).append(card);
            if (text.trim() === matchOnlyInvite(text, code)) message.querySelector('.bubble').remove();
        }).catch(() => {});
    }
}

// Карточка полученного файла — как у инвайтов: имя, предупреждение
// всегда на виду, кнопки «Открыть» (только если браузер умеет показать)
// и «Скачать». Ссылки на неизвестные сайты карточку не получают.
function appendFileCards(message, text) {
    const info = window.BelkaFiles?.card(text);
    if (!info) return;
    const card = document.createElement('div');
    card.className = 'file-card';
    const name = document.createElement('div');
    name.className = 'file-card-name';
    name.textContent = `📎 ${info.name}${info.sizeText ? ` (${info.sizeText})` : ''}`;
    const warn = document.createElement('p');
    warn.className = 'file-card-warn';
    warn.textContent = '⚠ Не открывайте файлы от незнакомых людей — они могут содержать вирусы. '
        + 'Файлообмен зависит от доступности внешних сайтов и может временно не работать.';
    const actions = document.createElement('div');
    actions.className = 'file-card-actions';
    if (info.previewable) {
        const open = document.createElement('a');
        open.href = info.url;
        open.target = '_blank';
        open.rel = 'noopener noreferrer';
        open.textContent = 'Открыть';
        actions.append(open);
    }
    const download = document.createElement('a');
    download.href = info.url;
    download.target = '_blank';
    download.rel = 'noopener noreferrer';
    download.textContent = 'Скачать';
    actions.append(download);
    card.append(name, warn, actions);
    (message.querySelector('.msg-body') || message).append(card);
}

function matchOnlyInvite(text, code) {
    const raw = text.trim();
    if (/\s/.test(raw)) return null;
    try { return new URL(raw).searchParams.get('invite') === code ? raw : null; } catch (_) { return null; }
}

function renderMessages(messages) {
    const box = $('#messages');
    const atBottom = box.scrollHeight - box.clientHeight - box.scrollTop < 50;
    // Keep the same message in view instead of restoring a raw pixel offset:
    // a re-render can change the height above it and scroll the chat backwards.
    const boxTop = box.getBoundingClientRect().top;
    let anchorId = null;
    let anchorOffset = 0;
    if (!atBottom) {
        for (const el of box.querySelectorAll('[data-id]')) {
            const rect = el.getBoundingClientRect();
            if (rect.bottom > boxTop + 1) {
                anchorId = el.dataset.id;
                anchorOffset = rect.top - boxTop;
                break;
            }
        }
    }
    box.innerHTML = '';

    if (messages.length === 0) {
        box.innerHTML = '<div class="placeholder">Сообщений пока нет — напишите первым!</div>';
        return;
    }

    // DOM не держим без предела: рендерим только последние 300 сообщений,
    // остальные догрузятся по кнопке «older» (курсор — первый id в DOM).
    // Массовая отрисовка — без анимации каждого сообщения (не дёргает компоновку).
    bulkRendering = true;
    try {
        for (const m of messages.slice(-300)) box.appendChild(messageElement(m));
    } finally {
        bulkRendering = false;
    }
    applyMessageAuthorGrouping(box);
    if (atBottom) {
        box.scrollTop = box.scrollHeight;
    } else if (anchorId !== null) {
        const anchor = box.querySelector(`[data-id="${anchorId}"]`);
        if (anchor) {
            box.scrollTop = Math.max(0, box.scrollTop
                + anchor.getBoundingClientRect().top - boxTop - anchorOffset);
        }
    }
}

function applyMessageAuthorGrouping(box) {
    let previous = null;
    for (const row of box.querySelectorAll('.message')) {
        const grouped = Boolean(previous)
            && Number(previous.dataset.id) > 0
            && Number(row.dataset.id) > 0
            && Number(previous.dataset.userId) > 0
            && Number(row.dataset.userId) > 0
            && previous.dataset.userId === row.dataset.userId
            && !row.dataset.replyTo;
        row.classList.toggle('grouped', grouped);
        previous = row;
    }
}

// Счётчик непрочитанных берётся только с сервера: локально он не копится.
let readMarkPending = 0;
function markActiveConversationRead() {
    const id = activeConversationId;
    if (id === null || document.hidden) return;
    const now = Date.now();
    if (now - readMarkPending < 700) return;
    readMarkPending = now;
    api(`/conversations/${id}/read`, 'POST', {}).then((res) => {
        if (res.ok && activeConversationId === id) {
            conversationsSig = '';
            void loadConversations();
        }
    }).catch(() => {});
}

function updateComposer() {
    const count = [...$('#message-input').value].length;
    const limit = Number(document.documentElement.dataset.messageLimit || 500);
    $('#message-count').textContent = `${count} / ${limit}`;
    $('#message-count').classList.toggle('error', count > limit);
    const muted = activeConversationId !== null && textMuteUntil > Date.now();
    $('#message-muted').classList.toggle('hidden', !muted);
    $('#message-input').classList.toggle('hidden', muted);
    $('#message-input').disabled = muted || activeConversationId === null;
    $('#message-count').classList.toggle('hidden', muted);
    $('#btn-send').classList.toggle('hidden', muted);
    $('#btn-send').disabled = muted || activeConversationId === null || count === 0 || count > limit
        || sending.has(activeConversationId);
    const attach = $('#btn-attach');
    if (attach) attach.disabled = muted || activeConversationId === null || sending.has(activeConversationId);
    const voiceBtn = $('#btn-voice');
    if (voiceBtn) {
        const voiceVisible = activeConversationId !== null && activeConversationKind === 'dm' && !muted;
        voiceBtn.classList.toggle('hidden', !voiceVisible);
        voiceBtn.disabled = muted || activeConversationId === null || sending.has(activeConversationId);
    }
}

function setMessageMute(seconds) {
    textMuteUntil = Date.now() + Math.max(0, Number(seconds) || 0) * 1000;
    clearTimeout(textMuteTimer);
    if (seconds > 0) textMuteTimer = setTimeout(updateComposer, textMuteUntil - Date.now() + 50);
    updateComposer();
}

async function refreshMessageMute() {
    const session = cryptoSession;
    const until = textMuteUntil;
    try {
        const res = await api('/message-mute');
        if (!res.ok) return;
        const status = await res.json();
        if (session === cryptoSession && until === textMuteUntil) setMessageMute(status.seconds);
    } catch (_) {}
}

async function sendMessage() {
    if (activeConversationId === null || textMuteUntil > Date.now()) return;

    const conversationId = activeConversationId;
    const input = $('#message-input');
    const draft = input.value;
    const text = draft.trim();
    const limit = Number(document.documentElement.dataset.messageLimit || 500);
    if (!text || [...draft].length > limit || sending.has(conversationId)) return;
    const session = cryptoSession;
    const isCurrent = () => activeConversationId === conversationId && cryptoSession === session;
    const sentReply = replyingTo;
    input.value = '';
    replyingTo = null;
    $('#reply-banner').classList.add('hidden');
    sending.add(conversationId);
    updateComposer();
    $('#message-status').textContent = '';
    try {
        const content = sentReply
            ? JSON.stringify({ belka_reply_v1: sentReply, text })
            : text;
        const now = Date.now();
        for (const [id, pending] of messageRetries) if (now - pending.at > 3600000) messageRetries.delete(id);
        const previous = messageRetries.get(conversationId);
        const requestId = previous?.content === content ? previous.id : messageRequestId();
        if (messageRetries.size >= 128 && !messageRetries.has(conversationId)) messageRetries.delete(messageRetries.keys().next().value);
        messageRetries.set(conversationId, {id: requestId, content, at: now});
        const message = await postEncryptedMessage(session, conversationId, content, null, requestId);
        if (messageRetries.get(conversationId)?.id === requestId) messageRetries.delete(conversationId);
        if (isCurrent()) {
            appendLiveMessage(message);
        }
    } catch (e) {
        if (isCurrent()) {
            input.value = draft + (input.value ? ' ' + input.value : '');
            if (!replyingTo && sentReply) {
                replyingTo = sentReply;
                $('#reply-banner').classList.remove('hidden');
            }
            $('#message-status').textContent = e.message;
        } else if (cryptoSession === session) {
            const next = chatDrafts.get(conversationId);
            chatDrafts.set(conversationId, {text: draft + (next?.text ? ' ' + next.text : ''), reply: next?.reply || sentReply});
        }
    } finally {
        if (cryptoSession === session) sending.delete(conversationId);
        updateComposer();
        if (conversationId === activeConversationId) markActiveConversationRead();
    }
}

$('#reply-cancel').onclick = () => {
    replyingTo = null;
    $('#reply-banner').classList.add('hidden');
};

async function syncDmBlockButton(conversationId) {
    const button = $('#block-user');
    try {
        const membersResponse = await api(`/conversations/${conversationId}/members`);
        if (!membersResponse.ok) return;
        const members = await membersResponse.json();
        const peer = members.find((member) => Number(member.user_id) !== Number(myId));
        if (!peer || activeConversationId !== conversationId || activeConversationKind !== 'dm') return;
        button.dataset.peer = String(peer.user_id);
        const profileResponse = await api(`/users/${peer.user_id}/profile`);
        const profile = profileResponse.ok ? await profileResponse.json() : {};
        const blocked = Boolean(profile.blocked_by_me);
        button.textContent = BelkaI18n.t(blocked ? 'Разблокировать' : 'Заблокировать');
        button.onclick = async () => {
            const shouldBlock = !blocked;
            if (shouldBlock && !await BelkaUI.confirm(
                BelkaI18n.t('Заблокировать этого пользователя? Дружба будет удалена; личные сообщения и новые приглашения в группы станут недоступны.'),
                { title: BelkaI18n.t('Заблокировать'), danger: true, okLabel: BelkaI18n.t('Заблокировать') },
            )) return;
            button.disabled = true;
            try {
                const result = await api(`/users/${peer.user_id}/block`, shouldBlock ? 'POST' : 'DELETE');
                if (!result.ok) throw new Error(await errorText(result));
                await syncDmBlockButton(conversationId);
                toast(BelkaI18n.t(shouldBlock ? 'Пользователь заблокирован' : 'Пользователь разблокирован'));
            } catch (error) {
                toast(error.message, 'error');
            } finally {
                button.disabled = false;
            }
        };
    } catch (error) {
        toast(error.message, 'error');
    } finally {
        if (activeConversationKind === 'dm' && activeConversationId === conversationId) {
            button.classList.remove('hidden');
        }
    }
}

async function postEncryptedMessage(session, conversationId, text, voiceId = null, requestId = messageRequestId()) {
    BelkaSounds.suppressOwn();
    const members = await conversationKeys(conversationId);
    const payload = await BelkaCrypto.encrypt(session, conversationId, text, members);
    const body = { payload, request_id: requestId };
    if (voiceId !== null) body.voice_id = voiceId;
    for (let attempt = 0; attempt < 2; attempt++) {
        if (cryptoSession !== session) throw new Error('Сеанс завершён');
        let res;
        try {
            res = await api(`/conversations/${conversationId}/messages`, 'POST', body);
        } catch (failure) {
            if (attempt === 1) throw failure;
            await new Promise(resolve => setTimeout(resolve, 600));
            continue;
        }
        if ([502, 503, 504].includes(res.status) && attempt === 0) {
            await new Promise(resolve => setTimeout(resolve, 600));
            continue;
        }
        if (res.status === 429) refreshMessageMute();
        if (!res.ok) throw new Error(await errorText(res));
        return res.json();
    }
    throw new Error('Message request failed');
}

async function sendEncryptedText(text, voiceId = null) {
    if (activeConversationId === null || textMuteUntil > Date.now()) return;
    BelkaSounds.suppressOwn();
    const conversationId = activeConversationId;
    const session = cryptoSession;
    const isCurrent = () => activeConversationId === conversationId && cryptoSession === session;
    sending.add(conversationId);
    updateComposer();
    $('#message-status').textContent = '';
    try {
        const message = await postEncryptedMessage(session, conversationId, text, voiceId);
        if (isCurrent()) appendLiveMessage(message);
        else await loadConversations();
    } catch (e) {
        if (isCurrent()) $('#message-status').textContent = e.message;
    } finally {
        sending.delete(conversationId);
        updateComposer();
        if (conversationId === activeConversationId) markActiveConversationRead();
    }
}

async function createRoom() {
    const name = await BelkaUI.prompt({ title: 'Новая группа', label: 'Название', maxlength: 64 });
    if (!name || !name.trim()) return;

    const res = await api('/rooms', 'POST', { name: name.trim() });
    if (!res.ok) {
        BelkaUI.alert(await errorText(res), { title: 'Группа не создана' });
        return;
    }

    const room = await res.json();
    await loadConversations();
    openConversation(room.id, room.name, room.kind);
}

async function inviteRoomMember() {
    if (activeConversationId === null || activeConversationKind !== 'group') return;
    const username = await BelkaUI.prompt({
        title: 'Пригласить в группу',
        label: 'Имя пользователя',
        maxlength: 32,
    });
    if (!username || !username.trim()) return;

    const res = await api(
        '/rooms/' + activeConversationId + '/members',
        'POST',
        { username: username.trim() }
    );
    if (!res.ok) {
        BelkaUI.alert(await errorText(res), { title: 'Не удалось пригласить' });
        return;
    }

    toast('Отправлено приглашение в группу!');
}

async function startDm(username) {
    const res = await api('/dm', 'POST', { username });
    if (!res.ok) {
        BelkaUI.alert(await errorText(res), { title: 'Личные сообщения' });
        return;
    }

    const dm = await res.json();
    if (activeServerId !== null) selectHome();
    await loadConversations();
    openConversation(dm.id, dm.name || username, dm.kind);
}

// ============================================================
// Вспомогательные
// ============================================================

function escapeHtml(str) {
    return String(str)
        .replace(/&/g, '&amp;')
        .replace(/</g, '&lt;')
        .replace(/>/g, '&gt;')
        .replace(/"/g, '&quot;')
        .replace(/'/g, '&#39;');
}

function formatTime(ts) {
    const d = new Date(ts * 1000);
    const hh = String(d.getHours()).padStart(2, '0');
    const mm = String(d.getMinutes()).padStart(2, '0');
    return hh + ':' + mm;
}

// Дата рядом со временем внутри бабла: 18.12.26
function formatDate(ts) {
    const d = new Date(ts * 1000);
    const dd = String(d.getDate()).padStart(2, '0');
    const mm = String(d.getMonth() + 1).padStart(2, '0');
    const yy = String(d.getFullYear()).slice(-2);
    return `${dd}.${mm}.${yy}`;
}

// ============================================================
// Патчноуты: отдельная кнопка, админ может править любую запись.
// ============================================================

async function openPatchNotes() {
    const dialog = $('#patch-dialog');
    const list = $('#patch-list');
    if (!myProfile) await loadProfile().catch(() => {});
    const admin = Boolean(myProfile?.is_admin);
    $('#patch-admin-form').classList.toggle('hidden', !admin);
    list.textContent = 'Загружаем…';
    if (!dialog.open) dialog.showModal();
    try {
        const res = await api('/patch-notes');
        if (!res.ok) throw new Error(await errorText(res));
        const notes = await res.json();
        list.replaceChildren();
        if (!notes.length) {
            list.textContent = 'Патчноутов пока нет';
            return;
        }
        for (const note of notes) {
            const article = document.createElement('article');
            article.className = 'patch-note';
            const heading = document.createElement('h3');
            heading.textContent = `${note.version || 'Обновление'}${note.title ? ` — ${note.title}` : ''}`;
            const body = document.createElement('div');
            body.className = 'patch-note-body';
            body.textContent = note.body;
            article.append(heading, body);
            if (admin) {
                const edit = document.createElement('button');
                edit.type = 'button';
                edit.className = 'secondary';
                edit.textContent = 'Изменить (админ)';
                edit.onclick = async () => {
                    const area = document.createElement('textarea');
                    area.className = 'ui-input patch-edit-area';
                    area.rows = 8;
                    area.maxLength = 20000;
                    area.value = note.body;
                    const save = document.createElement('button');
                    save.type = 'button';
                    save.className = 'primary';
                    save.textContent = 'Сохранить';
                    save.onclick = async () => {
                        const text = area.value.trim();
                        if (!text) return;
                        save.disabled = true;
                        try {
                            const res = await api(`/patch-notes/${note.id}`, 'POST', { body: text });
                            if (!res.ok) throw new Error(await errorText(res));
                            await openPatchNotes();
                        } catch (error) {
                            save.disabled = false;
                            toast(error.message, 'error');
                        }
                    };
                    article.append(area, save);
                    edit.remove();
                    area.focus();
                };
                article.append(edit);
            }
            list.append(article);
        }
    } catch (error) {
        list.textContent = error.message;
    }
}

// Закрытие нативных <dialog> кликом мимо: цель клика по бэкдропу браузеры
// отдают по-разному (target === dialog срабатывает не везде), поэтому
// сверяемся с прямоугольником диалога в pointerdown и в click:
// закрываем, только если оба события начались снаружи.
document.querySelectorAll('dialog').forEach((dialog) => {
    let downOutside = false;
    const outside = (x, y) => {
        const r = dialog.getBoundingClientRect();
        return x < r.left || x > r.right || y < r.top || y > r.bottom;
    };
    dialog.addEventListener('pointerdown', (event) => {
        downOutside = dialog.open && outside(event.clientX, event.clientY);
    });
    dialog.addEventListener('click', (event) => {
        if (downOutside && outside(event.clientX, event.clientY)) dialog.close();
        downOutside = false;
    });
});

$('#btn-patch-notes').onclick = openPatchNotes;
$('#patch-create').onclick = async () => {
    const status = $('#patch-admin-status');
    const body = $('#patch-body').value.trim();
    if (!body) { status.textContent = 'Текст пустой'; return; }
    try {
        const res = await api('/patch-notes', 'POST', {
            version: $('#patch-version').value.trim(),
            title: $('#patch-title').value.trim(),
            body,
        });
        if (!res.ok) throw new Error(await errorText(res));
        $('#patch-body').value = '';
        await openPatchNotes();
    } catch (error) {
        status.textContent = error.message;
    }
};

// ============================================================
// Инициализация
// ============================================================

$('#btn-login').onclick = () => authenticate(false);
$('#btn-register').onclick = () => authenticate(true);
$('#btn-logout').onclick = logout;
$('#settings-logout').onclick = () => { closeSettings(); logout(); };
$('#settings-delete-account').onclick = () => deleteOwnAccountFromSettings();
$('#btn-totp').onclick = showTotp;
$('#totp-form').onsubmit = submitTotp;
$('#totp-close').onclick = () => $('#totp-dialog').close();
$('#totp-dialog').onclose = () => {
    $('#totp-form').reset();
    $('#totp-code').required = false;
    $('#totp-seed').textContent = '';
};
$('#btn-send').onclick = sendMessage;
// На Yggdrasil-сборке кнопка файла вырезана из разметки: там файлообмен
// недоступен по сети, и привязки не должны падать на её отсутствии.
const attachButton = $('#btn-attach');
if (attachButton) attachButton.onclick = () => {
    if (activeConversationId === null || textMuteUntil > Date.now()) return;
    $('#message-status').textContent = '';
    $('#file-input').click();
};
$('#file-input')?.addEventListener('change', async (event) => {
    const file = event.target.files?.[0];
    event.target.value = '';
    if (!file || !window.BelkaFiles || activeConversationId === null) return;
    const status = $('#message-status');
    try {
        const uploaded = await BelkaFiles.upload(file, (text) => { status.textContent = text; });
        status.textContent = '';
        await sendEncryptedText(BelkaFiles.messageText(file, uploaded.url));
    } catch (error) {
        status.textContent = error.message;
    }
});
// ── Голосовые сообщения (только личка, до 30 секунд, Opus 32 кбит/с) ──
let voiceRecState = null;

async function startVoiceRecord() {
    const room = activeConversationId;
    const session = cryptoSession;
    if (activeConversationId === null || textMuteUntil > Date.now()
        || activeConversationKind !== 'dm' || voiceRecState) return;
    let stream = null;
    let ownStream = false;
    try {
        if (localVoiceStream?.getAudioTracks().length) {
            stream = new MediaStream(localVoiceStream.getAudioTracks());
        } else {
            stream = await navigator.mediaDevices.getUserMedia({
                audio: mediaSettings.microphone ? { deviceId: { exact: mediaSettings.microphone } } : true,
            });
            ownStream = true;
        }
    } catch {
        toast('Микрофон недоступен', 'error');
        return;
    }
    const mime = ['audio/webm;codecs=opus', 'audio/ogg;codecs=opus', 'audio/webm', 'audio/mp4']
        .find((t) => window.MediaRecorder?.isTypeSupported(t)) || '';
    let recorder;
    try {
        recorder = new MediaRecorder(stream, { mimeType: mime || undefined, audioBitsPerSecond: 32000 });
    } catch {
        if (ownStream) stream.getTracks().forEach((t) => t.stop());
        toast('Запись звука не поддерживается браузером', 'error');
        return;
    }
    const chunks = [];
    recorder.ondataavailable = (e) => { if (e.data?.size) chunks.push(e.data); };
    if (room !== activeConversationId || session !== cryptoSession) {
        if (ownStream) stream.getTracks().forEach((t) => t.stop());
        return;
    }
    const state = { recorder, chunks, stream, ownStream, room, session, startedAt: Date.now(), timer: null };
    voiceRecState = state;
    $('#voice-rec').classList.remove('hidden');
    const voiceBtn = $('#btn-voice');
    if (voiceBtn) voiceBtn.disabled = true;
    const tick = () => {
        const sec = Math.floor((Date.now() - state.startedAt) / 1000);
        $('#voice-rec-time').textContent = `${fmtVoiceDur(sec)} / 0:30`;
        if (sec >= 30) void finishVoiceRecord(true);
    };
    tick();
    state.timer = setInterval(tick, 200);
    recorder.start(250);
}

async function finishVoiceRecord(sendIt) {
    const state = voiceRecState;
    if (!state) return;
    voiceRecState = null;
    clearInterval(state.timer);
    $('#voice-rec').classList.add('hidden');
    const voiceBtn = $('#btn-voice');
    if (voiceBtn) voiceBtn.disabled = false;
    const blob = await new Promise((resolve) => {
        state.recorder.onstop = () => resolve(new Blob(state.chunks, { type: state.recorder.mimeType || 'audio/webm' }));
        if (state.recorder.state !== 'inactive') state.recorder.stop();
        else resolve(new Blob(state.chunks, { type: state.recorder.mimeType || 'audio/webm' }));
    });
    if (state.ownStream) state.stream.getTracks().forEach((t) => t.stop());
    if (!sendIt || state.session !== cryptoSession || state.room !== activeConversationId) return;
    const dur = Math.max(1, Math.min(30, Math.round((Date.now() - state.startedAt) / 1000)));
    const status = $('#message-status');
    try {
        if (!blob.size || blob.size > 1_000_000) throw new Error('Голосовое сообщение: до 1 МБ');
        const { key, packet } = await BelkaCrypto.sealBlob('voice', await blob.arrayBuffer());
        if (state.session !== cryptoSession || state.room !== activeConversationId) return;
        const up = await fetch('/voice-messages', {
            method: 'POST',
            headers: {
                'Content-Type': 'application/vnd.belka.encrypted',
                'X-Conversation-Id': String(state.room),
                'X-Duration-Secs': String(dur),
            },
            body: packet,
        });
        if (!up.ok) throw new Error(await up.text());
        const { id } = await up.json();
        if (state.session !== cryptoSession) return;
        const mime = blob.type.split(';')[0];
        const message = await postEncryptedMessage(state.session, state.room, JSON.stringify({
            'belka-voice': id, dur, key, mime,
        }), id);
        if (state.room === activeConversationId && state.session === cryptoSession) await appendLiveMessage(message);
    } catch (error) {
        status.textContent = `Голосовое не отправилось: ${error.message}`;
    }
}

$('#btn-voice')?.addEventListener('click', () => { void startVoiceRecord(); });
$('#voice-rec-cancel')?.addEventListener('click', () => { void finishVoiceRecord(false); });
$('#voice-rec-send')?.addEventListener('click', () => { void finishVoiceRecord(true); });

$('#btn-sidebar').onclick = () => $('.sidebar').classList.toggle('mobile-open');
$('#voice-leave').onclick = () => leaveVoiceChat();
function callInviteTarget() {
    const id = voiceConversationId ?? callConversationId;
    if (id === null) return null;
    return { id, serverVoice: Boolean(voiceDestination?.server || callServerId) };
}

async function sendCallInvite(friend, target) {
    if (target.serverVoice) {
        const res = await api('/call-invites', 'POST', { voice_conversation_id: target.id, to_user: friend.id });
        if (!res.ok) { toast(await errorText(res), 'error'); return; }
        toast(BelkaI18n.t('Приглашение отправлено'));
        return;
    }
    if (!sendWsCommand({ type: 'call_add', conversation_id: target.id, username: friend.username })) {
        toast('Соединение с сервером потеряно', 'error');
        return;
    }
    toast(BelkaI18n.t('Приглашение отправлено'));
}

async function openCallInvitePicker() {
    const target = callInviteTarget();
    if (!target) return;
    let friends;
    try {
        const res = await api('/friends');
        if (!res.ok) throw new Error(await errorText(res));
        friends = await res.json();
    } catch (error) { toast(error.message, 'error'); return; }
    const present = new Set([Number(myId), ...Array.from(voicePeers, Number)]);
    const eligible = (friends || []).filter((friend) => !present.has(Number(friend.id)));
    if (!eligible.length) {
        await BelkaUI.alert(friends?.length
            ? 'Все ваши друзья уже в этом звонке.'
            : 'Сначала добавьте человека в друзья.', { title: BelkaI18n.t('Пригласить в звонок') });
        return;
    }
    const body = document.createElement('div');
    body.className = 'invite-picker-list';
    for (const friend of eligible) {
        const row = document.createElement('button');
        row.type = 'button';
        row.className = 'invite-picker-row';
        row.innerHTML = `<span class="avatar">${escapeHtml(friend.avatar_emoji || '👤')}</span>
            <span class="invite-picker-name"><strong>${escapeHtml(friend.display_name || friend.username)}</strong>
            <small>@${escapeHtml(friend.username)}</small></span>`;
        row.onclick = () => {
            BelkaUI.closeTop(null);
            void sendCallInvite(friend, target);
        };
        body.appendChild(row);
    }
    await BelkaUI.modal({
        title: BelkaI18n.t('Пригласить в звонок'), body, focusInput: false,
        actions: [{ label: 'Закрыть', value: null }],
    });
}
$('#voice-invite').onclick = () => { void openCallInvitePicker(); };
$('#voice-quick-leave').onclick = () => leaveVoiceChat();
$('#voice-join-group').onclick = async () => { if (await ensureSecureContext()) startCall(); };
$('#voice-panel-mute').onclick = () => $('#voice-mute').click();
$('#voice-panel-deafen').onclick = () => $('#voice-deafen').click();
$('#voice-mute').onclick = toggleMicrophone;
$('#voice-deafen').onclick = () => {
    deafened = !deafened;
    applyMicState();
    sendVoiceControls();
    renderVoiceUi();
};
$('#voice-settings').onclick = showMediaSettings;
$('#voice-camera').onclick = () => toggleVisual('camera');
$('#voice-screen').onclick = () => toggleVisual('screen');
$('#media-microphone').onchange = (e) => {
    mediaSettings.microphone = e.target.value;
    replaceMicrophone();
};
$('#media-camera').onchange = (e) => {
    mediaSettings.camera = e.target.value;
    if (visualTracks.camera) toggleVisual('camera', true);
};
$('#media-screen-audio').onchange = (e) => {
    mediaSettings.screenAudio = e.target.value;
    $('#media-status').textContent = 'Источник будет использован при следующем запуске демонстрации.';
};
$('#media-output').onchange = (e) => {
    mediaSettings.output = e.target.value;
    for (const peer of peerConnections.values()) {
        applyAudioOutput(peer.audio);
        applyAudioOutput(peer.screenAudio);
    }
    for (const audio of BelkaRtc.remoteAudios().values()) applyAudioOutput(audio);
};
$('#media-noise').onchange = async (e) => {
    mediaSettings.noise = e.target.checked;
    try {
        await localVoiceStream?.getAudioTracks()[0]?.applyConstraints(microphoneConstraints());
    } catch {
        $('#media-status').textContent = 'Браузер не смог изменить шумоподавление.';
    }
};
$('#media-push').onchange = (e) => {
    mediaSettings.push = e.target.checked;
    setPtt(false);
    renderVoiceUi();
};
$('#voice-ptt').onpointerdown = (e) => {
    if (e.button !== 0) return;
    e.currentTarget.setPointerCapture(e.pointerId);
    setPtt(true);
};
$('#voice-ptt').onlostpointercapture = () => setPtt(false);
$('#voice-ptt').onpointerup = () => setPtt(false);
window.addEventListener('keydown', (event) => {
    if (event.code !== 'Space' || !mediaSettings.push || !localVoiceStream) return;
    if (event.target !== $('#voice-ptt') && event.target.closest('input, textarea, select, button, [contenteditable], dialog')) return;
    event.preventDefault();
    setPtt(true);
});
window.addEventListener('keyup', (event) => {
    if (event.code === 'Space' && pttHeld) setPtt(false);
});
window.addEventListener('blur', () => setPtt(false));
document.addEventListener('visibilitychange', () => {
    if (document.hidden) setPtt(false);
});
$('#room-invite').onclick = inviteRoomMember;
$('#show-keys').onclick = showKeys;
BelkaDirectory.bind();
// ============================================================
// Настройки, профиль, значок и публичные серверы
// ============================================================

let myProfile = null;

// Короткое всплывающее сообщение: браузерные alert для «готово» слишком грубы.
function toast(text, kind = 'ok') {
    let host = document.getElementById('toast-host');
    if (!host) {
        host = document.createElement('div');
        host.id = 'toast-host';
        host.className = 'toast-host';
        document.body.appendChild(host);
    }
    const item = document.createElement('div');
    item.className = 'toast toast-' + kind;
    item.textContent = text;
    host.appendChild(item);
    setTimeout(() => item.classList.add('out'), kind === 'error' ? 2800 : 2600);
    setTimeout(() => item.remove(), kind === 'error' ? 3000 : 3200);
}

// Inline errors live in several independent panels. Restart the timer only
// when that particular line changes, leaving counters and form fields alone.
const errorTimers = new WeakMap();
const transientErrors = '.error:not(.message-count), #media-status, #settings-status, #screen-share-status';
new MutationObserver((changes) => {
    const changed = new Set(changes.map(({ target }) =>
        (target.nodeType === 1 ? target : target.parentElement)?.closest(transientErrors)));
    for (const line of changed) {
        if (!line || line.childElementCount) continue;
        clearTimeout(errorTimers.get(line));
        if (line.textContent.trim()) {
            errorTimers.set(line, setTimeout(() => { line.textContent = ''; }, 3000));
        }
    }
}).observe(document.body, { childList: true, characterData: true, subtree: true });

async function loadProfile() {
    const res = await api('/me');
    if (!res.ok) return;
    myProfile = await res.json();
    presenceState = myProfile.presence_status || 'online';
    refreshStatusDot();
    renderIdentity();
    renderSettings();
    checkAdminUpdates();
}

// Всплывающее напоминание только администраторам: вышла новая версия
// (сервера или Android APK на сервере). Само исчезает через 10 секунд.
let adminUpdateChecked = false;
async function checkAdminUpdates() {
    if (adminUpdateChecked || !myProfile?.is_admin) return;
    adminUpdateChecked = true;
    try {
        const res = await api('/admin/update-check');
        if (!res.ok) return;
        const info = await res.json();
        const parts = [];
        if (info.server_update) parts.push(`Доступна новая версия сервера Belka: ${info.server_latest}`);
        if (info.apk_update) parts.push(`Доступна новая версия Android-приложения: ${info.apk_latest?.versionName || ''}`);
        if (!parts.length) return;
        const banner = document.createElement('div');
        banner.className = 'admin-update-banner';
        banner.setAttribute('role', 'status');
        for (const text of parts) {
            const line = document.createElement('div');
            line.textContent = text;
            banner.append(line);
        }
        banner.onclick = () => banner.remove();
        document.body.append(banner);
        setTimeout(() => banner.remove(), 10000);
    } catch (_) {}
}

// Обычная подпись ника: никаких значков и подсветки у ника нет,
// награды показываются только плашками во всплывающем профиле.
function identityHtml(name, emoji, badge, { escape = true } = {}) {
    const safeName = escape ? escapeHtml(name) : name;
    const safeEmoji = escape ? escapeHtml(emoji) : emoji;
    return `${safeEmoji} ${safeName}`;
}

function renderIdentity() {
    if (!myProfile) return;
    const node = $('#current-user');
    node.innerHTML = identityHtml(myProfile.display_name || myProfile.username, myProfile.avatar_emoji, myProfile.badge);
    node.title = myProfile.bio || 'Открыть профиль';
}

// Тема применяется один раз при загрузке и живёт отдельно от настроек.
// Тема и геометрия интерфейса — те же настройки, что и в Android.
const THEMES = [
    ['#110e0d', '#1a1513', '#241d1a', '#392f2a', '#f6efeb', '#c2b1a7', '#ffffff'],
    ['#0d1a13', '#14261c', '#1d3528', '#2f5340', '#d8f0e0', '#93b9a3', '#7fc99f'],
    ['#0b1420', '#121e2e', '#1a2b40', '#2b4562', '#eaf4ff', '#a8c1d8', '#a8d8ff'],
];
// Акцент запечён в тему: отдельного выбора цвета больше нет.
function applyAccent(value) {
    const n = parseInt(value.slice(1), 16);
    const brighten = (c) => Math.round(c + (255 - c) * 0.07);
    const rgb = [brighten((n >> 16) & 255), brighten((n >> 8) & 255), brighten(n & 255)];
    const hover = '#' + rgb.map((c) => c.toString(16).padStart(2, '0')).join('');
    const [red, green, blue] = value.slice(1).match(/../g).map((part) => {
        const channel = parseInt(part, 16) / 255;
        return channel <= 0.04045 ? channel / 12.92 : ((channel + 0.055) / 1.055) ** 2.4;
    });
    const style = document.documentElement.style;
    style.setProperty('--accent', value);
    style.setProperty('--accent-hover', hover);
    style.setProperty('--accent-soft', `color-mix(in srgb, ${value} 16%, var(--surface))`);
    style.setProperty('--accent-ink', 0.2126 * red + 0.7152 * green + 0.0722 * blue >= 0.179 ? '#0b0d0e' : '#f7f4f0');
}
function applyUiTheme(index) {
    const t = THEMES[Number(index)] || THEMES[0];
    const root = document.documentElement.style;
    root.setProperty('--bg', t[0]); root.setProperty('--surface', t[1]);
    root.setProperty('--raised', t[2]); root.setProperty('--border', t[3]);
    root.setProperty('--text', t[4]); root.setProperty('--text-muted', t[5]);
    root.setProperty('--bg-dark', t[0]); root.setProperty('--bg-darker', t[1]);
    root.setProperty('--bg-hover', t[2]);
    applyAccent(t[6]);
    try { localStorage.setItem('belka:accent-v2', t[6]); localStorage.removeItem('belka:accent'); } catch (_) {}
    document.querySelectorAll('.theme-swatch').forEach((b) =>
        b.classList.toggle('selected', Number(b.dataset.theme) === Number(index)));
    try { localStorage.setItem('belka:theme', String(index)); } catch (_) {}
}
function applySquare(enabled) {
    document.body.classList.toggle('square-ui', Boolean(enabled));
    const box = $('#settings-square');
    if (box) box.checked = Boolean(enabled);
    try { localStorage.setItem('belka:square', enabled ? '1' : '0'); } catch (_) {}
}
document.querySelectorAll('.theme-swatch').forEach((b) => {
    b.onclick = () => applyUiTheme(b.dataset.theme);
});
const squareBox = $('#settings-square');
if (squareBox) squareBox.onchange = () => applySquare(squareBox.checked);
applyUiTheme((() => { try { return localStorage.getItem('belka:theme') || '0'; } catch (_) { return '0'; } })());
applySquare((() => { try { return localStorage.getItem('belka:square') === '1'; } catch (_) { return false; } })());

function renderSettings() {
    if (!myProfile) return;
    const identity = $('#settings-identity');
    if (identity) {
        identity.innerHTML = `${escapeHtml(myProfile.avatar_emoji)} <strong>${escapeHtml(myProfile.display_name || myProfile.username)}</strong>`
            + ` <small class="settings-id">#${myProfile.account_no ?? myProfile.id}</small>`;
    }
    const bio = $('#settings-bio');
    if (bio) {
        bio.value = myProfile.bio || '';
        const count = [...bio.value].length;
        $('#settings-bio-count').textContent = `${count} / 100`;
    }
    const policy = $('#settings-privacy');
    if (policy) policy.value = myProfile.dm_policy || 'all';
    const presence = $('#settings-presence');
    if (presence) presence.value = myProfile.presence_status || 'online';

    const notifyPerm = $('#settings-notify-permission');
    if (notifyPerm) notifyPerm.onclick = async () => {
        if (!('Notification' in window)) return;
        await Notification.requestPermission();
        toast(Notification.permission === 'granted' ? 'Уведомления включены' : 'Уведомления запрещены');
    };
    const voiceAuto = $('#settings-voice-autoplay');
    if (voiceAuto) {
        voiceAuto.checked = voiceAutoPlay;
        voiceAuto.onchange = () => {
            voiceAutoPlay = voiceAuto.checked;
            try { localStorage.setItem('belka:voice-autoplay', voiceAutoPlay ? '1' : '0'); } catch (_) {}
        };
    }
    const nicknameInput = $('#settings-nickname');
    if (nicknameInput) nicknameInput.value = myProfile.display_name || myProfile.username;
    const nicknameSave = $('#settings-nickname-save');
    if (nicknameSave) nicknameSave.onclick = async () => {
        const nickname = nicknameInput.value.trim();
        if (nickname.length < 2) { toast('Ник слишком короткий', 'error'); return; }
        nicknameSave.disabled = true;
        try {
            const res = await api('/me/nickname', 'POST', { nickname });
            if (!res.ok) throw new Error(await errorText(res));
            myProfile.display_name = nickname;
            toast('Никнейм обновлён');
            loadProfile?.();
        } catch (error) { toast(error.message, 'error'); }
        finally { nicknameSave.disabled = false; }
    };
    const badgeState = $('#settings-badge-state');
    if (badgeState) {
        badgeState.textContent = myProfile.badge?.split('+').includes('sponsor')
            ? 'Спонсор Belka'
            : myProfile.badge?.split('+').includes('artist')
                ? 'Значок артиста выдан'
                : 'Значка нет';
    }
    const linkRow = $('#settings-link-row');
    if (linkRow) {
        linkRow.classList.toggle('hidden', !/^https?:\/\//i.test(myProfile.badge_url || ''));
        const link = $('#settings-link');
        if (link) {
            const badgeUrl = /^https?:\/\//i.test(myProfile.badge_url || '') ? myProfile.badge_url : '';
            link.textContent = badgeUrl;
            link.href = badgeUrl || '#';
        }
    }
    const adminBox = $('#btn-badge-admin');
    if (adminBox) adminBox.classList.toggle('hidden', !myProfile.is_admin);
    loadAdminLimits();
}

async function loadAdminLimits() {
    const box = $('#admin-limits-section');
    if (!box || !myProfile?.is_admin) return;
    box.classList.remove('hidden');
    try {
        const res = await api('/admin/settings');
        if (!res.ok) return;
        const s = await res.json();
        $('#adm-msg-limit').value = s.message_limit;
        $('#adm-history-limit').value = s.history_limit;
        $('#adm-text-channels').value = s.text_channels_limit;
        $('#adm-voice-channels').value = s.voice_channels_limit;
        $('#adm-voice-limit').value = s.voice_room_limit;
        $('#adm-group-limit').value = s.group_limit;
        $('#adm-voice-msg-limit').value = s.voice_message_limit ?? 10;
        $('#adm-weekly').checked = !!s.weekly_clean;
        $('#adm-autoupdate').checked = s.auto_update !== false;
        const wb = $('#adm-webrtc'); if (wb) wb.checked = s.media_transport === 'webrtc';
    } catch (_) {}
}

async function saveAdminLimits() {
    const status = $('#adm-status');
    const num = (id) => Number($(id).value);
    const body = {
        message_limit: num('#adm-msg-limit'),
        history_limit: num('#adm-history-limit'),
        weekly_clean: $('#adm-weekly').checked,
        auto_update: $('#adm-autoupdate').checked,
        media_transport: $('#adm-webrtc')?.checked ? 'webrtc' : 'websocket',
        text_channels_limit: num('#adm-text-channels'),
        voice_channels_limit: num('#adm-voice-channels'),
        voice_room_limit: num('#adm-voice-limit'),
        group_limit: num('#adm-group-limit'),
        voice_message_limit: num('#adm-voice-msg-limit'),
    };
    const res = await api('/admin/settings', 'POST', body);
    if (status) status.textContent = res.ok ? 'Лимиты сохранены' : await errorText(res);
}

async function cleanupNow() {
    if (!await BelkaUI.confirm('Очистить все сообщения во всех чатах и каналах?', { danger: true, okLabel: 'Очистить все сообщения сейчас' })) return;
    const status = $('#adm-status');
    const res = await api('/admin/cleanup-now', 'POST', {});
    if (status) status.textContent = res.ok ? 'Сообщения очищены' : await errorText(res);
    if (res.ok) loadMessages();
}

function openSettings() {
    $('#settings-drawer').classList.add('open');
    $('#settings-drawer').setAttribute('aria-hidden', 'false');
    $('#settings-backdrop').classList.add('open');
    renderSettings();
    loadProfile();
}

function closeSettings() {
    $('#settings-drawer').classList.remove('open');
    $('#settings-drawer').setAttribute('aria-hidden', 'true');
    $('#settings-backdrop').classList.remove('open');
}

async function saveProfile() {
    const bio = $('#settings-bio').value;
    const dm_policy = $('#settings-privacy').value;
    const status = $('#settings-status');
    if ([...bio].length > 100) {
        status.textContent = 'Описание длиннее 100 символов';
        return;
    }
    // Ссылки проверяет и сервер, но лучше сказать сразу, а не после запроса.
    if (/https?:\/\/|www\.|:\/\//i.test(bio)) {
        status.textContent = 'Ссылки в описании запрещены — подайте заявку на значок';
        return;
    }
    const res = await api('/profile', 'POST', { bio, dm_policy });
    if (!res.ok) {
        status.textContent = await errorText(res);
        return;
    }
    status.textContent = 'Сохранено';
    await loadProfile();
    setTimeout(() => { status.textContent = ''; }, 1800);
}

$('#settings-presence')?.addEventListener('change', async (event) => {
    const select = event.currentTarget;
    const status = select.value;
    const previous = myProfile?.presence_status || 'online';
    const res = await api('/me/presence', 'POST', { status });
    if (!res.ok) {
        select.value = previous;
        toast(await errorText(res), 'error');
        return;
    }
    if (myProfile) myProfile.presence_status = status;
    presenceState = status;
    refreshStatusDot();
    loadFriends();
    BelkaDirectory.refresh();
});

async function openBadgeRequest() {
    const url = await BelkaUI.prompt({
        title: 'Заявка на значок артиста',
        label: 'Ссылка на вашу работу (SoundCloud, DeviantArt, …)',
        placeholder: 'https://',
        maxlength: 200,
    });
    if (!url || !url.trim()) return;
    const note = await BelkaUI.prompt({
        title: 'Заметка для админов',
        label: 'Чем вы занимаетесь (необязательно)',
        maxlength: 200,
    });
    const res = await api('/badge/request', 'POST', { url: url.trim(), note: (note || '').trim() });
    if (!res.ok) {
        BelkaUI.alert(await errorText(res), { title: 'Заявка не отправлена' });
        return;
    }
    toast('Заявка отправлена админам Belka');
}

function openBadgeAdmin() {
    if (!myProfile?.is_admin) return;
    const host = document.createElement('div');
    host.className = 'badge-admin-panel';
    host.textContent = 'Загрузка заявок…';
    BelkaUI.modal({ title: 'Проверка заявок на значки', body: host,
        actions: [{ label: 'Закрыть', value: null }] });
    loadBadgeRequests(host).catch((error) => { host.textContent = error.message; });
}

async function loadBadgeRequests(host) {
    const res = await api('/badge/requests');
    if (!res.ok) { host.textContent = await errorText(res); return; }
    const list = await res.json();
    host.replaceChildren();
    if (!list.length) {
        host.innerHTML = '<p class="ui-hint">Заявок нет.</p>';
        return;
    }
    for (const item of list) {
        const row = document.createElement('div');
        row.className = 'badge-request';
        row.innerHTML = `
            <div class="badge-request-head">
                <span>${escapeHtml(item.avatar_emoji)} ${escapeHtml(item.display_name || item.username)}</span>
                <span class="badge-request-status">${({pending:'На проверке',approved:'Одобрена',declined:'Отклонена'})[item.status] || ''}</span>
            </div>
            ${item.kind === 'sponsor'
                ? `<p>Пожертвование · ${escapeHtml(item.url)}</p><p class="ui-hint">Имя: ${escapeHtml(item.note)}</p>`
                : `<a class="badge-request-link" href="${escapeHtml(item.url)}" target="_blank"
                   rel="noopener noreferrer nofollow">${escapeHtml(item.url)}</a>
                   ${item.note ? `<p class="ui-hint">${escapeHtml(item.note)}</p>` : ''}`}
        `;
        if (myProfile?.is_admin && item.status === 'pending') {
            const actions = document.createElement('div');
            actions.className = 'badge-request-actions';
            for (const [label, approve, kind] of [['Принять', true, 'primary'], ['Отклонить', false, 'danger']]) {
                const button = document.createElement('button');
                button.type = 'button';
                button.className = 'ui-button ' + kind;
                button.textContent = label;
                button.onclick = async () => {
                    for (const control of actions.children) control.disabled = true;
                    const res = await api(`/badge/requests/${item.id}/review`, 'POST', { approve });
                    if (!res.ok) {
                        for (const control of actions.children) control.disabled = false;
                        BelkaUI.alert(await errorText(res), { title: 'Ошибка' });
                        return;
                    }
                    toast(approve ? 'Значок выдан' : 'Заявка отклонена');
                    loadBadgeRequests(host);
                    loadProfile();
                };
                actions.appendChild(button);
            }
            row.appendChild(actions);
        }
        host.appendChild(row);
    }
}

// Мастерская: родные клиенты Belka по платформам. Новые платформы
// добавляются сюда же элементом массива — модалка перерисует список.
const BELKA_PLATFORMS = [
    {
        id: 'android',
        name: 'Android',
        detail: 'APK ставится как обычное приложение, обновления — из самого приложения',
        href: '/updates/android/belka.apk',
        button: 'Скачать Android-клиент',
        icon: '<svg viewBox="0 0 24 24" aria-hidden="true" fill="currentColor"><path d="M17.6 9.48 19.44 6.3a.75.75 0 0 0-1.3-.7L16.27 8.86a11.7 11.7 0 0 0-8.54 0L5.86 5.6a.75.75 0 0 0-1.3.7L6.4 9.48A10.8 10.8 0 0 0 1 18h22a10.8 10.8 0 0 0-5.4-8.52ZM7 15.25A1.25 1.25 0 1 1 8.25 14 1.25 1.25 0 0 1 7 15.25Zm10 0A1.25 1.25 0 1 1 18.25 14 1.25 1.25 0 0 1 17 15.25Z"/></svg>',
    },
    {
        id: 'desktop',
        name: 'PC',
        detail: 'Windows, macOS и Linux · релизы и исходники на GitHub',
        href: 'https://github.com/checklist2012/belka-desktop',
        button: 'Скачать клиент для ПК',
        external: true,
        icon: '<svg viewBox="0 0 24 24" aria-hidden="true" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"><rect x="2.5" y="4" width="19" height="12.5" rx="1.8"/><path d="M8.5 20h7M12 16.5V20"/></svg>',
    },
];

async function openWorkshop() {
    const body = document.createElement('div');
    body.className = 'workshop-page';
    body.innerHTML = `
        <p class="ui-hint">Родные приложения Belka: всё то же, что на сайте, — только нативным клиентом, без лишних установок и браузера.</p>
        <ul class="workshop-features">
            <li>Обе сети в одном приложении: Clearnet каждый день и Yggdrasil, когда обычный интернет недоступен (цензура, белые списки). Переключается в настройках; аккаунты на серверах разные.</li>
            <li>Звонки с камерой и демонстрацией экрана со звуком, голосовые сообщения и файлообмен.</li>
            <li>Обновления ставятся прямо из приложения (Настройки → Обновления): сервер сам отдаёт свежую версию.</li>
        </ul>
        <div class="workshop-platforms"></div>
        <p class="donation-status ui-hint workshop-version" aria-live="polite"></p>
        <p class="ui-hint">Клиент для ПК доступен для Windows, macOS и Linux — релизы и исходники на GitHub.</p>`;
    BelkaUI.modal({ title: '🔨 Мастерская Belka', body, focusInput: false, actions: [{ label: 'Закрыть', value: null }] });
    const list = body.querySelector('.workshop-platforms');
    for (const platform of BELKA_PLATFORMS) {
        const link = document.createElement('a');
        link.className = 'donation-method workshop-platform';
        link.href = platform.href;
        if (platform.external) {
            link.target = '_blank';
            link.rel = 'noopener noreferrer';
        } else {
            link.setAttribute('download', '');
        }
        link.innerHTML = `<span class="donation-icon">${platform.icon}</span>
            <span><strong></strong><small></small></span><span class="donation-arrow" aria-hidden="true">›</span>`;
        link.querySelector('strong').textContent = platform.button;
        link.querySelector('small').textContent = platform.detail;
        list.append(link);
    }
    // Актуальная версия с сервера, на котором открыт сайт (VPS или роутер).
    const versionLine = body.querySelector('.workshop-version');
    try {
        const res = await fetch('/updates/android');
        if (res.ok) {
            const info = await res.json();
            versionLine.textContent = `Сейчас на сервере Android-версия ${info.versionName || ''} (${info.versionCode || ''}).`;
        }
    } catch { /* строка версии не критична */ }
}

async function openDonation() {
    const body = document.createElement('div');
    body.className = 'donation-page';
    body.innerHTML = `
        <p class="ui-hint">Помоги нам оплачивать серверы и развивать сервис. Сумму укажешь на странице оплаты.</p>
        <div class="donation-methods"></div>
        <p class="donation-status ui-hint" aria-live="polite">Загрузка ссылки оплаты…</p>
        <p class="ui-hint">После перевода нажми «Доказать пожертвование» и пришли ссылку чека:
        после проверки администратором у твоего ника в профиле появится плашка «Спонсор».</p>
        <div class="donation-footer">
            <button class="ui-button donation-proof" type="button">Доказать пожертвование</button>
        </div>
        <div class="donation-dev">
            <p class="ui-hint">Поддержать разработчиков проекта Belka</p>
            <div class="donation-dev-row"><span>BTC</span><code>bc1qtt67fvj2r8g9u60dxnlvp9q7h4r4cctl0ar7vp</code></div>
            <div class="donation-dev-row"><span>ETH</span><code>0x09a404df79d3521e6a317d8a455416e442b0a8a9</code></div>
            <div class="donation-dev-row"><span>USDT</span><code>TBz6d1yGetZfkA9a4C1KphKYtTTjnTS5Zx</code></div>
        </div>`;
    BelkaUI.modal({ title: '❤️ Поддержать проект', body, focusInput: false, actions: [{ label: 'Закрыть', value: null }] });
    const status = body.querySelector('.donation-status');
    const methods = body.querySelector('.donation-methods');
    let settings = { url: '', links: {} };

    // Один способ оплаты: сначала общая ссылка проекта, иначе первый
    // настроенный адрес из старых полей. Сумму выбирает сам сервис оплаты.
    function effectiveChoice() {
        const { url, links } = settings;
        const choices = [
            ['Пожертвование', 'Оплата на странице сервиса', url],
            ['СБП', 'Оплата через приложение банка', links.sbp],
            ['Банковская карта РФ', 'Оплата в рублях', links.card],
            ['Международная карта', 'Оплата в EUR или USD', links.eur || links.usd],
        ];
        return choices.find((choice) => choice[2]) || ['Пожертвование', 'Недоступно', ''];
    }

    function pay(template) {
        try {
            // Сумму в модалке не выбираем: {amount} в ссылке просто убираем,
            // актуальную сумму вводят на странице платёжного сервиса.
            const url = new URL(template.replaceAll('{amount}', ''));
            if (url.protocol !== 'https:' || url.username || url.password) throw new Error();
            window.open(url.href, '_blank', 'noopener,noreferrer');
        } catch {
            status.textContent = 'Платёжная ссылка недоступна.';
        }
    }

    function renderMethod() {
        methods.replaceChildren();
        const [label, detail, template] = effectiveChoice();
        const row = document.createElement('button');
        row.type = 'button';
        row.className = 'donation-method';
        row.innerHTML = `<span class="donation-icon"><svg viewBox="0 0 24 24" aria-hidden="true"><path d="M5 19 19 5m-8 0h8v8"/></svg></span>
            <span><strong></strong><small></small></span><span class="donation-arrow" aria-hidden="true">›</span>`;
        row.querySelector('strong').textContent = label;
        row.querySelector('small').textContent = template ? detail : 'Недоступно';
        row.disabled = !template;
        row.onclick = () => pay(template);
        methods.append(row);
        status.textContent = template
            ? 'Ссылка откроется у платёжного сервиса — сумму укажешь там.'
            : 'Способ оплаты пока не настроен.';
    }
    body.querySelector('.donation-proof').onclick = async () => {
        const url = await BelkaUI.prompt({ title: 'Доказать пожертвование', label: 'Куда отправили пожертвование?', maxlength: 200 });
        if (!url?.trim()) return;
        const note = await BelkaUI.prompt({ title: 'Доказать пожертвование', label: 'С каким именем отправили?', maxlength: 200 });
        if (!note?.trim()) return;
        const reply = await api('/badge/request', 'POST', { kind: 'sponsor', url: url.trim(), note: note.trim() });
        if (reply.ok) toast('Пожертвование отправлено на проверку');
        else toast(await errorText(reply), 'error');
    };
    const res = await api('/donation');
    if (!res.ok) { status.textContent = await errorText(res); return; }
    const loaded = await res.json();
    settings = { url: loaded.url, links: loaded.links || {} };
    renderMethod();
    if (!myProfile?.is_admin) return;
    const edit = document.createElement('button');
    edit.type = 'button';
    edit.className = 'ui-button';
    edit.textContent = 'Настроить оплату';
    edit.onclick = async () => {
        const fields = document.createElement('div');
        fields.className = 'donation-config';
        const hint = document.createElement('p');
        hint.className = 'ui-hint';
        hint.textContent = 'Одна HTTPS-ссылка платёжной страницы. Сумму пожертвования пользователь укажет на странице оплаты.';
        fields.append(hint);
        const field = document.createElement('label');
        field.textContent = 'Ссылка для пожертвований';
        const input = document.createElement('input');
        input.className = 'ui-input';
        input.maxLength = 1000;
        input.value = effectiveChoice()[2] || '';
        field.append(input);
        fields.append(field);
        if (!await BelkaUI.modal({ title: edit.textContent, body: fields, actions: [
            { label: 'Отмена', value: false }, { label: 'Сохранить', value: true, kind: 'primary' },
        ] })) return;
        const url = input.value.trim();
        const links = { sbp: '', card: '', eur: '', usd: '' };
        const reply = await api('/donation', 'POST', { url, links });
        if (!reply.ok) { toast(await errorText(reply), 'error'); return; }
        settings = { url, links };
        renderMethod();
        toast('Настройки оплаты сохранены');
    };
    body.querySelector('.donation-footer').append(edit);
}

async function openPublicServers() {
    const body = document.createElement('div');
    body.className = 'public-servers';
    body.innerHTML = '<p class="ui-hint">Загрузка…</p>';
    BelkaUI.modal({
        title: 'Публичные серверы Belka',
        body,
        actions: [{ label: 'Закрыть', value: null }],
    });
    const res = await api('/public-servers');
    if (!res.ok) {
        body.innerHTML = '<p class="ui-hint">Не удалось загрузить список.</p>';
        return;
    }
    const list = await res.json();
    body.replaceChildren();
    if (!list.length) {
        body.innerHTML = '<p class="ui-hint">Пока ни одного сервера. Создайте первый!</p>';
        return;
    }
    // В Belka все серверы публичные: приватных не бывает по устройству.
    for (const server of list) {
        const row = document.createElement('div');
        row.className = 'public-server';
        row.innerHTML = `
            <div class="public-server-copy">
                <strong>${escapeHtml(server.name)}</strong>
                <small>${escapeHtml(server.owner_name)} · ${server.member_count} участников</small>
            </div>
        `;
        const button = document.createElement('button');
        button.type = 'button';
        button.className = 'ui-button ' + (server.joined ? '' : 'primary');
        button.textContent = server.joined ? 'Открыть' : 'Вступить';
        button.onclick = async () => {
            if (server.joined) {
                closePublicServers();
                const known = servers.find((entry) => entry.id === server.id);
                if (known) selectServer(known);
                else { await loadServers(); }
                return;
            }
            button.disabled = true;
            const join = await api(`/public-servers/${server.id}/join`, 'POST');
            if (!join.ok) {
                BelkaUI.alert(await errorText(join), { title: 'Не удалось вступить' });
                button.disabled = false;
                return;
            }
            await loadServers();
            const joined = servers.find((entry) => entry.id === server.id);
            closePublicServers();
            if (joined) selectServer(joined);
        };
        row.appendChild(button);
        if (myProfile?.is_admin || server.owner_id === myId) {
            const remove = document.createElement('button');
            remove.type = 'button';
            remove.className = 'ui-button danger';
            remove.textContent = 'Удалить';
            remove.onclick = async () => {
                if (!await BelkaUI.confirm(`Удалить сервер «${server.name}» и все его данные?`, { danger: true, okLabel: 'Удалить' })) return;
                const deleted = await api(`/servers/${server.id}`, 'DELETE');
                if (!deleted.ok) { toast(await errorText(deleted), 'error'); return; }
                row.remove();
                await loadServers();
                toast('Сервер удалён');
            };
            row.appendChild(remove);
            row.oncontextmenu = (event) => { event.preventDefault(); remove.click(); };
        }
        body.appendChild(row);
    }
}

function closePublicServers() {
    // Закрываем через BelkaUI, иначе промис окна не разрешается и слой
    // остаётся поверх страницы вместе с backdrop-filter.
    BelkaUI.closeAll();
}

// Счётчик на стартовой странице: сколько человек уже зарегистрировалось.
async function loadStats() {
    const node = $('#login-stats');
    if (!node) return;
    try {
        const res = await fetch('/stats');
        if (!res.ok) return;
        const stats = await res.json();
        node.textContent = `Уже в Belka: ${stats.users} · серверов: ${stats.servers} · сообщений: ${stats.messages}`;
    } catch (_) {
        node.textContent = '';
    }
}

$('#btn-home').onclick = selectHome;
$('#btn-settings').onclick = openSettings;
$('#btn-badge-admin').onclick = openBadgeAdmin;
$('#current-user').onclick = (event) => BelkaDirectory.openProfile(myId, activeServerId, event.currentTarget);
$('#btn-public-servers').onclick = openPublicServers;
$('#settings-close').onclick = closeSettings;
$('#settings-backdrop').onclick = closeSettings;
$('#settings-save').onclick = saveProfile;
$('#adm-save')?.addEventListener('click', saveAdminLimits);
$('#adm-clean-now')?.addEventListener('click', cleanupNow);
 $('#adm-check-updates')?.addEventListener('click', forceCheckUpdates);
$('#adm-install-updates')?.addEventListener('click', async () => {
    const status = $('#adm-status');
    if (status) status.textContent = 'Установка обновлений…';
    try {
        const res = await api('/admin/install-update', 'POST', {});
        const data = await res.json().catch(() => ({}));
        if (!res.ok) throw new Error(data.detail || 'Не удалось установить обновления');
        if (status) status.textContent = BelkaI18n.t('Обновление запущено');
        toast(BelkaI18n.t('Обновление запущено'), 'info');
    } catch (error) {
        if (status) status.textContent = String(error.message || error);
    }
});
// WebRTC даёт звук напрямую: выключаем релейную копию этого участника.
// Мьютинг применяется в BelkaVoice.render() вместе с остальными правилами.
document.addEventListener('belka-rtc-audio', (event) => {
    BelkaVoice.setRtcMuted(Number(event.detail.user_id), event.detail.muted);
});

async function forceCheckUpdates() {
    const status = $('#adm-status');
    if (status) status.textContent = 'Загрузка…';
    try {
        const res = await api('/admin/update-check?force=1');
        if (!res.ok) throw new Error(await errorText(res));
        const info = await res.json();
        const parts = [];
        // Подписи переводим по частям: строка целиком с подставленной версией
        // не совпадает с ключом словаря и оставалась русской.
        const tr = (key) => BelkaI18n.t(key);
        if (info.server_update) parts.push(`${tr('Новая версия сервера:')} ${info.server_latest}`);
        else parts.push(`${tr('Сервер актуален:')} ${info.server_local}`);
        if (info.apk_update) parts.push(`${tr('Новая версия Android:')} ${info.apk_latest?.versionName || ''}`);
        else if (info.apk_local) parts.push(`${tr('Android актуален:')} ${info.apk_local.versionName}`);
        parts.push(`${tr('Токен GitHub:')} ${tr(info.token ? 'настроен' : 'не задан (для приватного репозитория нужен)')}`);
        if (status) status.textContent = parts.join(' · ');
    } catch (error) {
        if (status) status.textContent = String(error?.message || error);
    }
}
$('#settings-badge-request').onclick = openBadgeRequest;
$('#settings-media').onclick = () => showMediaSettings();
document.addEventListener('visibilitychange', () => {
    if (!document.hidden) loadStats();
});
loadStats();
$('#btn-new-server').onclick = createServer;
$('#btn-donation').onclick = () => openDonation().catch((error) => toast(error.message, 'error'));
$('#btn-workshop').onclick = () => openWorkshop().catch((error) => toast(error.message, 'error'));
$('#return-to-call').onclick = async () => {
    const id = voiceConversationId;
    const destination = voiceDestination;
    if (id === null || !destination) return;
    if (destination.server !== null) {
        const server = servers.find(({ id }) => id === destination.server);
        if (server && activeServerId !== server.id) await selectServer(server);
        if (voiceConversationId === id && server && activeServerId === server.id) await BelkaConsole.joinBroadcastChannel(id);
    } else await openConversation(id, destination.title, destination.kind || 'dm');
};
$('#server-invite').onclick = createInvite;
$('#server-add-friend').onclick = inviteFriend;
$('#server-members').onclick = () => openServerConsole('members');
$('#server-settings').onclick = () => openServerConsole('overview');
$('#channel-new').onclick = () => BelkaConsole.quickAddChannel();
$('#btn-join-server').onclick = async () => {
    const value = (await BelkaUI.prompt({
        title: 'Вступить на сервер',
        label: 'Ссылка или код приглашения',
        placeholder: 'https://…/?invite=…',
        maxlength: 200,
    }))?.trim();
    if (!value) return;
    const code = URL.canParse(value) ? new URL(value).searchParams.get('invite') : value;
    if (code) joinServer(code);
};
$('#call-button').onclick = async () => {
    if (callState === 'outgoing' || callState === 'active') {
        endCall();
        return;
    }
    if (callState !== 'idle') return;
    if (await ensureSecureContext()) startCall();
};
$('#call-cancel').onclick = endCall;
$('#call-accept').onclick = acceptIncomingCall;
$('#call-decline').onclick = declineIncomingCall;
$('#https-upgrade').onclick = ensureSecureContext;
$('#incoming-https').onclick = ensureSecureContext;
syncHttpsButtons();
$('#btn-new-room').onclick = createRoom;
$('#btn-new-dm').onclick = async () => {
    const name = await BelkaUI.prompt({ title: 'Написать человеку', label: 'Имя пользователя', maxlength: 32 });
    if (name && name.trim()) startDm(name.trim());
};

$('#current-user').onclick = openSettings;
$('#login-password').addEventListener('keydown', (e) => {
    if (e.key === 'Enter' && !e.isComposing) authenticate(false);
});
$('#login-totp').addEventListener('keydown', (e) => {
    if (e.key === 'Enter' && !e.isComposing) authenticate(false);
});

document.addEventListener('visibilitychange', () => {
    if (!document.hidden && activeConversationId !== null) markActiveConversationRead();
});
$('#message-input').addEventListener('keydown', (e) => {
    if (e.key === 'Enter' && !e.isComposing && e.keyCode !== 229 && !e.repeat) {
        e.preventDefault();
        sendMessage();
    }
});
$('#message-input').addEventListener('input', updateComposer);

// Поиск друзей с небольшой задержкой (debounce), чтобы не слать
// запрос на каждую нажатую клавишу.
let searchTimer = null;
$('#user-search').addEventListener('input', (e) => {
    clearTimeout(searchTimer);
    const q = e.target.value.trim();
    searchTimer = setTimeout(() => searchUsers(q), 300);
});

// ============================================================
// Старт: восстановление сессии
// ============================================================
// Сервер узнаёт нас по HttpOnly-куке. Ключ расшифровки лежит в IndexedDB, поэтому перезагрузка
// страницы больше не выкидывает из аккаунта и не ломает чтение сообщений.

function showLogin(message = '') {
    $('#chat-screen').classList.add('hidden');
    $('#login-screen').classList.remove('hidden');
    if (message) {
        $('#login-error').textContent = message;
    }
}

async function restoreSession() {
    const res = await api('/me');
    if (!res.ok) {
        // Нет сессии — обычный экран входа, без ошибок в консоли.
        showLogin();
        return;
    }
    const me = await res.json();
    const remembered = await BelkaCrypto.recall();

    // Ключ есть и принадлежит тому же аккаунту — входим молча.
    if (remembered && remembered.session.id === me.id) {
        cryptoSession = remembered.session;
        totpEnabled = Boolean(me.totp_enabled);
        enterChat(me);
        return;
    }

    // Сессия жива, но ключ на этом устройстве не сохранён (другой браузер,
    // очищенные данные сайта). Не выкидываем человека — просим только пароль.
    $('#login-username').value = me.username;
    $('#login-password').focus();
    showLogin('Введите пароль ещё раз: ключ расшифровки не сохранён в этом браузере.');
}

(async function boot() {
    loadStats();
    // Кука помечена HttpOnly — из JS её не видно, поэтому «есть ли кука»
    // проверить нельзя. Спрашиваем сервер напрямую: /me ответит 200, если
    // сессия жива, и 401, если нет. Один лишний запрос на экране входа
    // дешевле, чем выкинуть человека из аккаунта.
    await restoreSession();
})();

// Recover a missed call_accepted event during a slow control connection.
setInterval(() => { if (cryptoSession && callState === 'outgoing') refreshCalls(); }, 3000);
