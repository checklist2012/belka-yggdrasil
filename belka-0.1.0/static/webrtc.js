'use strict';
// Belka WebRTC (экспериментально). Сигналинг идёт через уже существующий
// серверный канал voice_signal — новый протокол на сервере не нужен.
// При недоступности WebRTC звонок остаётся на websocket-релее.
const BelkaRtc = (() => {
    let localStream = null;
    let room = null;
    let myId = null;
    let send = null;
    const peers = new Map(); // user_id -> RTCPeerConnection
    const candidates = new Map(); // user_id -> IceCandidateInit[] (до SDP)
    const remotes = new Map(); // user_id -> HTMLAudioElement
    const caps = new Map(); // user_id -> {send, recv} из сигналинга
    const watchdogs = new Map(); // user_id -> timer перепуска offer

    const mediaConstraints = { audio: true, video: false };

    function iceServers() {
        const rows = Array.isArray(rtcConfig?.iceServers) ? rtcConfig.iceServers : [];
        return rows.map((row) => ({
            urls: Array.isArray(row.urls) ? row.urls : [row.urls],
            username: row.username || '',
            credential: row.credential || row.credentialLongTerm || '',
        })).filter((s) => s.urls.length);
    }

    function signal(target, data) {
        if (!send || !room || !target) return;
        const body = {
            ...data,
            // Клиент обязан сообщить, передаёт ли он звук через RTC. Android
            // пока только принимает RTC, поэтому его флаг send=false и WS-релей
            // у него не заглушается (иначе микrophone просто пропадает).
            caps: { send: Boolean(localStream?.getAudioTracks().length), recv: true },
        };
        send({ type: 'voice_signal', conversation_id: room, target_user: target, signal: { rtc: body } });
    }

    // Копия из websocket-релея заглушается только когда_webRTC реально
    // приносит звук. Одно состояние 'connected' этому не доказательство.
    function relay(id, muted) {
        document.dispatchEvent(new CustomEvent('belka-rtc-audio', {
            detail: { user_id: id, muted },
        }));
    }

    function clearWatchdog(id) {
        const timer = watchdogs.get(id);
        if (timer) clearTimeout(timer);
        watchdogs.delete(id);
    }

    // Сигнал мог быть выброшен сервером во время reconnecting пира. Без
    // повторного offer соединение навсегда остаётся в have-local-offer.
    function watchOffer(id, connection) {
        clearWatchdog(id);
        watchdogs.set(id, setTimeout(() => {
            if (peers.get(id) !== connection || connection.connectionState === 'connected') return;
            try {
                connection.restartIce();
                connection.createOffer({ iceRestart: true }).then((sdp) => {
                    if (peers.get(id) !== connection) return;
                    return connection.setLocalDescription(sdp).then(() => {
                        signal(id, { sdp });
                        watchOffer(id, connection);
                    });
                }).catch(() => {});
            } catch (_) {}
        }, 5000));
    }

    function offer(id, connection) {
        if (!(myId > id) || connection.localDescription) return;
        connection.createOffer(mediaConstraints).then((sdp) => {
            if (peers.get(id) !== connection) return;
            return connection.setLocalDescription(sdp).then(() => {
                signal(id, { sdp });
                watchOffer(id, connection);
            });
        }).catch((error) => console.error('BelkaRtc offer:', error));
    }

    function ensurePeer(id, initiator) {
        let connection = peers.get(id);
        if (!connection) {
            connection = new RTCPeerConnection({ iceServers: iceServers() });
            peers.set(id, connection);
            connection.onicecandidate = (event) => {
                if (event.candidate) signal(id, { ice: event.candidate.toJSON() });
            };
            connection.ontrack = (event) => {
                if (event.track?.kind !== 'audio') return;
                let audio = remotes.get(id);
                if (!audio) {
                    audio = new Audio();
                    audio.autoplay = true;
                    audio.dataset.belkaRtc = String(id);
                    audio.play().catch(() => {});
                    remotes.set(id, audio);
                    document.body.append(audio);
                }
                if (audio.srcObject !== event.streams[0]) audio.srcObject = event.streams[0];
                audio.play().catch(() => {});
                const canSend = caps.get(id)?.send === true;
                relay(id, canSend && !event.track.muted);
            };
            connection.onconnectionstatechange = () => {
                const state = connection.connectionState;
                if (state === 'connected') {
                    clearWatchdog(id);
                    // Не глушим релей здесь: WebRTC может быть «connected»
                    // без единого RTP-пакета (пир не шлёт звук /协定 потерян).
                    return;
                }
                if (state === 'failed' || state === 'closed' || state === 'disconnected') {
                    relay(id, false);
                    if (state !== 'disconnected') {
                        clearWatchdog(id);
                        connection.close();
                        peers.delete(id);
                        remotes.get(id)?.remove();
                        remotes.delete(id);
                    }
                }
            };
            if (localStream) {
                for (const track of localStream.getAudioTracks()) connection.addTrack(track, localStream);
            } else {
                connection.addTransceiver('audio', { direction: 'recvonly' });
            }
        }
        if (initiator) offer(id, connection);
        return connection;
    }

    async function onSignal(data) {
        const from = data.from_user;
        const body = data.signal?.rtc;
        if (!from || !body) return;
        if (body.caps) caps.set(from, body.caps);
        const connection = ensurePeer(from, false);
        try {
            if (body.sdp) {
                await connection.setRemoteDescription(body.sdp);
                clearWatchdog(from);
                const pending = candidates.get(from) || [];
                for (const candidate of pending) {
                    try { await connection.addIceCandidate(candidate); } catch (_) {}
                }
                candidates.delete(from);
                if (body.sdp.type === 'offer') {
                    const answer = await connection.createAnswer(mediaConstraints);
                    await connection.setLocalDescription(answer);
                    signal(from, { sdp: answer });
                }
            } else if (body.ice) {
                // ICE может прийти раньше SDP — буферизуем.
                if (!connection.remoteDescription) {
                    const list = candidates.get(from) || [];
                    list.push(body.ice);
                    candidates.set(from, list);
                } else {
                    await connection.addIceCandidate(body.ice);
                }
            }
        } catch (error) {
            console.error('BelkaRtc signal:', error);
        }
    }

    return {
        supported: () => typeof RTCPeerConnection !== 'undefined',
        start(conversationId, stream, userId, sendFn) {
            if (!this.supported()) return false;
            room = conversationId;
            localStream = stream;
            myId = userId;
            send = sendFn;
            return true;
        },
        onRoster(ids) {
            if (!room) return;
            for (const id of ids) if (Number(id) !== Number(myId)) ensurePeer(Number(id), true);
        },
        onSignal,
        remove(id) {
            const connection = peers.get(Number(id));
            clearWatchdog(Number(id));
            if (connection) connection.close();
            peers.delete(Number(id));
            candidates.delete(Number(id));
            caps.delete(Number(id));
            const audio = remotes.get(Number(id));
            if (audio) { audio.pause(); audio.srcObject = null; audio.remove(); }
            remotes.delete(Number(id));
            relay(Number(id), false);
        },
        remoteAudios() {
            const out = new Map();
            for (const [id, audio] of remotes) out.set(id, audio);
            return out;
        },
        stop() {
            for (const id of [...peers.keys()]) this.remove(id);
            room = null; localStream = null; send = null;
        },
    };
})();
