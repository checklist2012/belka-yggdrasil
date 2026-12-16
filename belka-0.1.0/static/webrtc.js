'use strict';
// Belka WebRTC (экспериментально). Сигналинг идёт через уже существующий
// серверный канал voice_signal — новый протокол на сервере не нужен.
// При недоступности WebRTC вызывающая сторона остаётся на websocket-релее.
const BelkaRtc = (() => {
    let pc = null;
    let localStream = null;
    let room = null;
    let myId = null;
    let send = null;
    let remote = null;
    const peers = new Map(); // user_id -> RTCPeerConnection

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
        send({ type: 'voice_signal', conversation_id: room, target_user: target, signal: { rtc: data } });
    }

    function ensurePeer(id, initiator) {
        if (peers.has(id)) return peers.get(id);
        const connection = new RTCPeerConnection({ iceServers: iceServers() });
        peers.set(id, connection);
        connection.onicecandidate = (event) => {
            if (event.candidate) signal(id, { ice: event.candidate.toJSON() });
        };
        connection.ontrack = (event) => {
            if (!remote) {
                remote = new Audio();
                remote.autoplay = true;
                document.body.append(remote);
            }
            if (remote.srcObject !== event.streams[0]) remote.srcObject = event.streams[0];
            remote.play().catch(() => {});
        };
        connection.onconnectionstatechange = () => {
            if (connection.connectionState === 'failed' || connection.connectionState === 'closed') {
                connection.close();
                peers.delete(id);
            }
        };
        if (localStream) {
            for (const track of localStream.getAudioTracks()) connection.addTrack(track, localStream);
        } else {
            // Приём-only: FAA ещё не дал микрофон, но звук ПК уже может идти.
            connection.addTransceiver('audio', { direction: 'recvonly' });
        }
        if (initiator && myId > id) {
            connection.createOffer(mediaConstraints).then((offer) => {
                return connection.setLocalDescription(offer).then(() => signal(id, { sdp: offer }));
            }).catch((error) => console.error('BelkaRtc offer:', error));
        }
        return connection;
    }

    async function onSignal(data) {
        const from = data.from_user;
        const body = data.signal?.rtc;
        if (!from || !body) return;
        const connection = ensurePeer(from, false);
        try {
            if (body.sdp) {
                await connection.setRemoteDescription(body.sdp);
                if (body.sdp.type === 'offer') {
                    const answer = await connection.createAnswer(mediaConstraints);
                    await connection.setLocalDescription(answer);
                    signal(from, { sdp: answer });
                }
            } else if (body.ice) {
                await connection.addIceCandidate(body.ice);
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
        stop() {
            for (const connection of peers.values()) connection.close();
            peers.clear();
            if (remote) { remote.pause(); remote.srcObject = null; remote.remove(); remote = null; }
            room = null; localStream = null; send = null;
        },
    };
})();
