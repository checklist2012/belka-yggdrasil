'use strict';

// Integrate each device sample over the output interval, without rounding away
// fractional sample positions (e.g. at 44.1 kHz).
class BelkaCapture extends AudioWorkletProcessor {
    constructor() {
        super();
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
