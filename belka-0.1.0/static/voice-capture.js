'use strict';

// Integrate each device sample over the output interval, without rounding away
// fractional sample positions (e.g. at 44.1 kHz).
class BelkaCapture extends AudioWorkletProcessor {
    constructor(options) {
        super();
        this.softNoise = options?.processorOptions?.softNoise === true;
        this.noiseGain = 1;
        this.normalize = options?.processorOptions?.normalize === true;
        this.voiceGain = 1;
        this.appliedGain = 1;
        this.noiseFloor = 16;
        this.lastRms = 0;
        this.stationaryFrames = 0;
        this.frame = new Int16Array(480);
        this.offset = 0;
        this.remaining = sampleRate;
        this.integral = 0;
    }

    // A speech-sensitive leveler, separate from the noise attenuator.
    // 20 ms frames remain continuous: never gate transmission or change pitch.
    processLevel() {
        let energy = 0;
        for (const sample of this.frame) energy += sample * sample;
        const rms = Math.sqrt(energy / 480);
        // Track the quiet floor, not the speech envelope; don't normalize silence.
        // Stable low-level ambience becomes the floor, not a forever-boosted
        // talker. Speech modulation releases the stationary detector.
        this.stationaryFrames = rms < 200 && Math.abs(rms - this.lastRms) < Math.max(12, rms * 0.1)
            ? Math.min(50, this.stationaryFrames + 1) : 0;
        this.lastRms = rms;
        if (rms < this.noiseFloor * 1.8 || rms < 8 || this.stationaryFrames >= 15) {
            this.noiseFloor += (Math.max(4, Math.min(140, rms)) - this.noiseFloor) * 0.04;
        }
        const onset = Math.max(12, this.noiseFloor * 1.6);
        const t = Math.max(0, Math.min(1, (rms - onset) / Math.max(15, this.noiseFloor * 2)));
        const speech = t * t * (3 - 2 * t);
        const wantedNoise = this.softNoise ? (0.18 + 0.82 * speech) : 1;
        const nextNoise = this.noiseGain + (wantedNoise - this.noiseGain) * (wantedNoise > this.noiseGain ? 0.4 : 0.04);
        let wanted = 1;
        if (this.normalize && speech > 0) {
            wanted = Math.max(0.35, Math.min(16, 2600 / Math.max(1, rms)));
        }
        this.voiceGain += (wanted - this.voiceGain) * (wanted > this.voiceGain ? 0.2 : 0.35);
        const nextGain = this.normalize ? 1 + (this.voiceGain - 1) * speech : 1;
        for (let i = 0; i < 480; i++) {
            const alpha = (i + 1) / 480;
            const noise = this.noiseGain + (nextNoise - this.noiseGain) * alpha;
            const boost = this.appliedGain + (nextGain - this.appliedGain) * alpha;
            let value = this.frame[i] * noise * boost;
            // Smooth peak limiter, rather than wrapping PCM16 or hard clipping.
            const magnitude = Math.abs(value);
            if (magnitude > 24000) {
                const excess = magnitude - 24000;
                value = Math.sign(value) * (24000 + 6000 * excess / (6000 + excess));
            }
            this.frame[i] = Math.round(value);
        }
        this.noiseGain = nextNoise;
        this.appliedGain = nextGain;
    }

    process(inputs) {
        const samples = inputs[0]?.[0];
        if (!samples) return true;
        for (const sample of samples) {
            let weight = 24000;
            while (weight > 0) {
                const used = Math.min(weight, this.remaining);
                this.integral += sample * used;
                weight -= used;
                this.remaining -= used;
                if (this.remaining) continue;
                const value = this.integral / sampleRate;
                this.frame[this.offset++] = Math.max(-1, Math.min(1, value)) * 32767;
                this.remaining = sampleRate;
                this.integral = 0;
                if (this.offset === this.frame.length) {
                    if (this.normalize || this.softNoise) this.processLevel();
                    this.port.postMessage(this.frame.buffer, [this.frame.buffer]);
                    this.frame = new Int16Array(480);
                    this.offset = 0;
                }
            }
        }
        return true;
    }
}

registerProcessor('belka-capture', BelkaCapture);

// One continuous device-rate playback clock, independent of packet arrival.
// A bounded FIFO absorbs jitter. Never change playback rate to catch up.
class BelkaPlayback extends AudioWorkletProcessor {
    constructor() {
        super();
        this.ring = new Float32Array(5760);
        this.read = 0;
        this.count = 0;
        this.phase = 0;
        this.primed = false;
        this.waited = 0;
        this.gain = 0;
        this.last = 0;
        this.clock = 0;
        this.lastArrival = null;
        this.target = 3;
        this.stableFrames = 0;
        this.port.onmessage = ({ data }) => {
            if (data?.reset) {
                this.count = this.read = this.phase = this.waited = 0;
                this.primed = false;
                this.gain = this.last = 0;
                this.lastArrival = null;
                this.target = 3;
                this.stableFrames = 0;
                return;
            }
            const pcm = new Int16Array(data);
            if (pcm.length !== 480) return;
            if (this.lastArrival !== null) {
                const gap = (this.clock - this.lastArrival) * 1000 / sampleRate;
                if (gap > 500) {
                    this.target = 3;
                    this.count = this.read = this.phase = this.waited = 0;
                    this.primed = false;
                    this.stableFrames = 0;
                } else if (gap > 45) {
                    this.target = Math.max(this.target, Math.min(10, Math.floor(gap/20)+2));
                    this.stableFrames = 0;
                } else if (gap <= 28) {
                    if (++this.stableFrames >= 50) {
                        this.target = Math.max(3, this.target - 1);
                        this.stableFrames = 0;
                    }
                } else this.stableFrames = 0;
            }
            this.lastArrival = this.clock;
            if (this.count + pcm.length > this.ring.length) {
                // Drop only whole old frames, not a variable resampling rate.
                this.read = (this.read + 480) % this.ring.length;
                this.count -= 480;
                this.gain = 0;
            }
            for (const value of pcm) {
                this.ring[(this.read + this.count++) % this.ring.length] = value / 32768;
            }
        };
    }

    process(_, outputs) {
        const channel = outputs[0][0];
        if (!channel) return true;
        const step = 24000 / sampleRate;
        const ramp = 1 / (sampleRate * 0.008);
        this.clock += channel.length;
        for (let i = 0; i < channel.length; i++) {
            if (!this.primed && this.count > 0) {
                this.waited++;
                if (this.count >= 480 * this.target || this.waited >= sampleRate * this.target * 0.02) {
                    this.primed = true;
                    this.waited = 0;
                }
            }
            if (this.primed && this.count >= Math.max(2, Math.ceil(step))) {
                const a = this.ring[this.read];
                const b = this.ring[(this.read + 1) % this.ring.length];
                this.last = a + (b - a) * this.phase;
                this.phase += step;
                const used = Math.floor(this.phase);
                this.phase -= used;
                this.read = (this.read + used) % this.ring.length;
                this.count -= used;
                this.gain = Math.min(1, this.gain + ramp);
            } else {
                this.primed = false;
                if (!this.count) this.waited = 0;
                this.gain = Math.max(0, this.gain - ramp);
            }
            channel[i] = this.last * this.gain;
        }
        return true;
    }
}
registerProcessor('belka-playback', BelkaPlayback);
