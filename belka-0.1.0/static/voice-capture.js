'use strict';

// Integrate each device sample over the output interval, without rounding away
// fractional sample positions (e.g. at 44.1 kHz).
class BelkaCapture extends AudioWorkletProcessor {
    constructor(options) {
        super();
        this.softNoise = options?.processorOptions?.softNoise === true;
        this.noiseGain = 1;
        this.frame = new Int16Array(480);
        this.offset = 0;
        this.remaining = sampleRate;
        this.integral = 0;
    }

    process(inputs) {
        const samples = inputs[0][0];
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
                    if (this.softNoise) {
                        let energy = 0;
                        for (const sample of this.frame) energy += sample * sample;
                        const target = Math.max(0.18, Math.min(1, Math.sqrt(energy / 480) / 220));
                        const next = this.noiseGain + (target - this.noiseGain) * (target > this.noiseGain ? 0.4 : 0.04);
                        for (let i = 0; i < 480; i++) this.frame[i] *= this.noiseGain + (next - this.noiseGain) * (i + 1) / 480;
                        this.noiseGain = next;
                    }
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
        this.gain = 0;
        this.last = 0;
        this.port.onmessage = ({ data }) => {
            const pcm = new Int16Array(data);
            if (pcm.length !== 480) return;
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
        const ramp = 1 / (sampleRate * 0.005);
        for (let i = 0; i < channel.length; i++) {
            if (!this.primed && this.count >= 1440) this.primed = true;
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
                this.gain = Math.max(0, this.gain - ramp);
            }
            channel[i] = this.last * this.gain;
        }
        return true;
    }
}
registerProcessor('belka-playback', BelkaPlayback);
