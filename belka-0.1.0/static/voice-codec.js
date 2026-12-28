// Independent IMA ADPCM packets. Full 24 kHz by default; 12 kHz compressed transition mode.
const BelkaVoiceCodec = (() => {
    const steps = [7,8,9,10,11,12,13,14,16,17,19,21,23,25,28,31,34,37,41,45,50,55,60,66,73,80,88,97,107,118,130,143,157,173,190,209,230,253,279,307,337,371,408,449,494,544,598,658,724,796,876,963,1060,1166,1282,1411,1552,1707,1878,2066,2272,2499,2749,3024,3327,3660,4026,4428,4871,5358,5894,6484,7132,7845,8630,9493,10442,11487,12635,13899,15289,16818,18500,20350,22385,24623,27086,29794,32767], changes = [-1,-1,-1,-1,2,4,6,8];
    const clamp = (v, lo, hi) => Math.min(hi, Math.max(lo, v));
    function advance(state, code) {
        const step = steps[state.index];
        const diff = (step >> 3) + ((code & 4) ? step : 0) + ((code & 2) ? step >> 1 : 0) + ((code & 1) ? step >> 2 : 0);
        state.predictor = clamp(state.predictor + ((code & 8) ? -diff : diff), -32768, 32767);
        state.index = clamp(state.index + changes[code & 7], 0, 88);
    }
    function encode(pcm, kind, highQuality = true) {
        const src = new Int16Array(pcm), n = kind === 0 && !highQuality ? 240 : 480;
        const sample = i => n === 240 ? Math.trunc((src[2*i] + src[2*i+1])/2) : src[i];
        const out = new Uint8Array(4 + Math.ceil((n-1)/2));
        const first = sample(0);
        let maxDiff = 0;
        for (let i=1;i<8;i++) maxDiff = Math.max(maxDiff, Math.abs(sample(i)-sample(i-1)));
        let index = 0;
        while (index < 88 && steps[index] < maxDiff/2) index++;
        new DataView(out.buffer).setInt16(0, first, true);
        out[2] = index;
        const state = { predictor: first, index };
        for (let i=1;i<n;i++) {
            let code = 0, delta = sample(i)-state.predictor, step = steps[state.index];
            if (delta < 0) { code = 8; delta = -delta; }
            if (delta >= step) { code |= 4; delta -= step; }
            if (delta >= (step >> 1)) { code |= 2; delta -= step >> 1; }
            if (delta >= (step >> 2)) code |= 1;
            advance(state, code);
            out[4+((i-1)>>1)] |= code << (((i-1)&1)*4);
        }
        return out.buffer;
    }
    function decode(data, kind) {
        const bytes = new Uint8Array(data), n = kind === 0 && bytes.length === 124 ? 240 : 480;
        if (bytes.length !== 4 + Math.ceil((n-1)/2) || bytes[2] > 88 || bytes[3] !== 0) return null;
        const state = { predictor: new DataView(data).getInt16(0,true), index: bytes[2] };
        const src = new Int16Array(n); src[0] = state.predictor;
        for (let i=1;i<n;i++) {
            advance(state, (bytes[4+((i-1)>>1)] >> (((i-1)&1)*4)) & 15);
            src[i] = state.predictor;
        }
        if (n === 480) return src.buffer;
        const pcm = new Int16Array(480);
        for (let i=0;i<n;i++) { pcm[2*i]=src[i]; pcm[2*i+1]=Math.trunc((src[i]+src[Math.min(i+1,n-1)])/2); }
        return pcm.buffer;
    }
    return { encode, decode };
})();
