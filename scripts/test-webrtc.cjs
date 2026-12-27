'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const path = require('node:path');
const source = fs.readFileSync(path.join(__dirname, '../belka-0.1.0/static/webrtc.js'), 'utf8');

test('streamless native tracks, actual packet fallback, mic replacement and cleanup', async () => {
    const peers = [];
    const timers = new Map();
    const events = [];
    const signals = [];
    let now = 0, timerId = 0, packets = 0;
    class Stream {
        constructor(tracks = []) { this.tracks = tracks; }
        getAudioTracks() { return this.tracks; }
    }
    class Connection {
        constructor() { peers.push(this); this.connectionState = 'connected'; }
        addTransceiver(track) {
            this.sender = { track, replaceTrack: async (newTrack) => { this.sender.track = newTrack; } };
            return { sender: this.sender };
        }
        async setRemoteDescription(sdp) { this.remoteDescription = sdp; }
        async createAnswer() { return { type: 'answer', sdp: 'answer' }; }
        async setLocalDescription(sdp) { this.localDescription = sdp; }
        async getStats() { return new Map([[1, { type: 'inbound-rtp', kind: 'audio', packetsReceived: packets }]]); }
        close() { this.connectionState = 'closed'; }
    }
    const ctx = vm.createContext({
        RTCPeerConnection: Connection, MediaStream: Stream, rtcConfig: {},
        Audio: class {
            constructor() { this.dataset = {}; this.paused = true; }
            async play() { this.paused = false; }
            pause() { this.paused = true; }
            remove() {}
        },
        document: { body: { append() {} }, dispatchEvent(event) { events.push(event.detail.muted); } },
        CustomEvent: class { constructor(type, data) { this.detail = data.detail; } },
        applyAudioOutput() {},
        BelkaVoice: { render() { for (const audio of rtc.remoteAudios().values()) audio.play(); } },
        setInterval(fn) { timers.set(++timerId, fn); return timerId; },
        clearInterval(id) { timers.delete(id); },
        setTimeout() { return 0; }, clearTimeout() {},
        performance: { now: () => now }, console,
    });
    const rtc = vm.runInContext(source + '\nBelkaRtc;', ctx);
    const mic = { kind: 'audio' };
    const local = new Stream([mic]);
    rtc.start(7, local, 1, (signal) => signals.push(signal));
    await rtc.onSignal({ conversation_id: 7, from_user: 1, signal: { rtc: {} } });
    assert.equal(peers.length, 0, 'self signaling must not create a peer');
    await rtc.onSignal({ conversation_id: 7, from_user: 2, signal: { rtc: {
        sdp: { type: 'offer', sdp: 'offer' }, caps: { send: true, recv: true },
    } } });
    const peer = peers[0];
    const remoteTrack = { kind: 'audio', muted: false };
    peer.ontrack({ track: remoteTrack, streams: [] });
    assert.equal(rtc.remoteAudios().get(2).srcObject.getAudioTracks()[0], remoteTrack);
    const tick = [...timers.values()][0];
    await tick();
    assert.equal(events.includes(true), false, 'no RTP must not mute relay');
    packets = 5; now = 300; await tick();
    assert.equal(events.at(-1), true, 'active RTP suppresses relay');
    now = 2000; await tick();
    assert.equal(events.at(-1), false, 'stalled RTP restores relay');
    const nextMic = { kind: 'audio' };
    local.tracks = [nextMic];
    await rtc.syncMicrophone();
    assert.equal(peer.sender.track, nextMic);
    assert.equal(signals.at(-1).signal.rtc.caps.send, true);
    rtc.stop();
    assert.equal(timers.size, 0);
    assert.equal(rtc.remoteAudios().size, 0);
});
