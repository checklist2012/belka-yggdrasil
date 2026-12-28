const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const path = require('node:path');
const src = fs.readFileSync(path.join(__dirname, '../belka-0.1.0/static/voice-capture.js'), 'utf8');
function processors(rate) {
    const registered = {};
    class AudioWorkletProcessor {
        constructor() { this.frames = []; this.port = {postMessage: (data) => this.frames.push(data)}; }
    }
    vm.runInNewContext(src, { AudioWorkletProcessor, sampleRate: rate,
        registerProcessor: (name, ctor) => registered[name] = ctor,
        Int16Array, Float32Array });
    return registered;
}
for (const rate of [44100, 48000, 96000]) {
    test('capture exact 24 kHz cadence at '+rate, () => {
        const { 'belka-capture': Capture } = processors(rate);
        const capture = new Capture();
        for (let at=0; at<rate*2; at+=128) {
            const count = Math.min(128, rate*2-at);
            const samples = Float32Array.from({ length: count }, (_,i) => 0.3*Math.sin(2*Math.PI*440*(at+i)/rate));
            assert.equal(capture.process([[samples]]), true);
        }
        assert.equal(capture.frames.length, 100);
        const pcm = capture.frames.flatMap(frame => [...new Int16Array(frame)]);
        let crossings=0;
        for (let i=1;i<pcm.length;i++) if(pcm[i-1]<0 && pcm[i]>=0) crossings++;
        assert.ok(Math.abs(crossings-880)<=1);
    });
    test('playback fixed pitch and bounded queue at '+rate, () => {
        const { 'belka-playback': Playback } = processors(rate);
        const playback = new Playback();
        let sent=0, played=0, crossings=0, previous=0;
        const frame = () => {
            const pcm = Int16Array.from({length:480}, (_,i)=>Math.round(10000*Math.sin(2*Math.PI*440*(sent*480+i)/24000)));
            sent++;
            playback.port.onmessage({data: pcm.buffer});
        };
        frame(); frame(); frame(); frame();
        for (let at=0;at<rate*2;at+=128) {
            while (sent < 4+Math.floor(at*50/rate)) frame();
            const out = new Float32Array(Math.min(128, rate*2-at));
            playback.process([], [[out]]);
            for (const x of out) {
                if (previous<0 && x>=0) crossings++;
                previous=x;
                played++;
            }
            assert.ok(playback.count>=0 && playback.count<=5760);
        }
        assert.equal(played,rate*2);
        assert.ok(Math.abs(crossings-880)<=2, 'observed crossings: '+crossings);
        // Freeze arrivals: queue eventually empties, output fades to zero.
        const out = new Float32Array(rate);
        playback.process([], [[out]]);
        assert.equal(Math.max(...out.slice(-100).map(Math.abs)),0);
        for(let i=0;i<100;i++) frame();
        assert.ok(playback.count<=5760);
    });
}

test('microphone leveler boosts quiet speech, does not lift steady ambience and limits peaks', () => {
    const { 'belka-capture': Capture } = processors(24000);
    const mic = new Capture({processorOptions:{normalize:true,softNoise:true}});
    function frame(rms) {
        const input = Float32Array.from({length:480}, (_,i) => (i%2 ? -rms : rms)/32767);
        mic.process([[input]]);
        const pcm = new Int16Array(mic.frames.at(-1));
        return Math.sqrt(pcm.reduce((sum,v)=>sum+v*v,0)/480);
    }
    for (let i=0;i<80;i++) assert.ok(frame(20)<=20);
    let voice;
    for (let i=0;i<50;i++) voice=frame(350);
    assert.ok(voice>2350 && voice<2850, 'voice RMS '+voice);
    let quiet;
    for (let i=0;i<120;i++) quiet=frame(130);
    assert.ok(quiet<=130, 'steady noise RMS '+quiet);
    assert.ok(frame(32767)<30000, 'peak limiter');
    for(let i=0;i<60;i++) quiet=frame(20);
    assert.ok(quiet<=20);
    assert.equal(mic.frames.length,311);
});

test('screen audio remains at the original level; no microphone normalization', () => {
    const { 'belka-capture': Capture } = processors(24000);
    const capture = new Capture({processorOptions:{normalize:false,softNoise:false}});
    for(let i=0;i<50;i++) capture.process([[new Float32Array(480).fill(0.01)]]);
    assert.equal(capture.frames.length,50);
    assert.equal(new Int16Array(capture.frames.at(-1))[0],327);
});

test('adaptive playout absorbs jitter, expires stale frames and never changes sample clock', () => {
    const { 'belka-playback': Playback } = processors(48000);
    const playback = new Playback();
    const frame = () => playback.port.onmessage({data:new Int16Array(480).fill(1000).buffer});
    frame();frame();frame();
    playback.process([], [[new Float32Array(4800)]]);
    frame();
    assert.ok(playback.target > 3, 'target grows during jitter');
    playback.process([], [[new Float32Array(48000)]]);
    frame();
    assert.equal(playback.target,3);
    playback.port.onmessage({data:{reset:true}});
    assert.equal(playback.count,0);
    const output=new Float32Array(960);
    playback.process([],[[output]]);
    assert.ok(output.every(x=>x===0));
});
