'use strict';

(() => {
    const input = document.getElementById('settings-accent');
    const SWATCHES = [
        '#ffffff', '#c7d2fe', '#7dd3fc', '#86efac',
        '#fcd34d', '#ffb4a2', '#f9a8d4', '#c4b5fd',
        '#fca5a5', '#5eead4', '#bef264', '#ffb000',
    ];
    function brighten(value, amount = 0.16) {
        const n = parseInt(value.slice(1), 16);
        const mix = (c) => Math.round(c + (255 - c) * amount);
        return '#' + [mix((n >> 16) & 255), mix((n >> 8) & 255), mix(n & 255)]
            .map((c) => c.toString(16).padStart(2, '0')).join('');
    }
    function apply(value) {
        if (!/^#[a-f0-9]{6}$/i.test(value)) value = '#ffffff';
        const [red, green, blue] = value.slice(1).match(/../g).map((part) => {
            const channel = parseInt(part, 16) / 255;
            return channel <= 0.04045 ? channel / 12.92 : ((channel + 0.055) / 1.055) ** 2.4;
        });
        const luminance = 0.2126 * red + 0.7152 * green + 0.0722 * blue;
        const style = document.documentElement.style;
        if (input) input.value = value;
        style.setProperty('--accent', value);
        // Кнопки не должны быть тусклыми: hover и вторичный фон светлее акцента.
        style.setProperty('--accent-hover', brighten(value));
        style.setProperty('--accent-soft', `color-mix(in srgb, ${value} 18%, var(--surface))`);
        style.setProperty('--accent-ink', luminance >= 0.179 ? '#000000' : '#ffffff');
        document.querySelectorAll('.accent-swatch').forEach((button) => {
            button.classList.toggle('selected', button.dataset.color.toLowerCase() === value.toLowerCase());
        });
    }
    const grid = document.getElementById('accent-swatches');
    if (grid) {
        for (const color of SWATCHES) {
            const button = document.createElement('button');
            button.type = 'button';
            button.className = 'accent-swatch';
            button.dataset.color = color;
            button.title = color;
            button.style.background = color;
            button.onclick = () => {
                apply(color);
                try { localStorage.setItem('belka:accent', color); } catch (_) {}
            };
            grid.append(button);
        }
    }
    try { apply(localStorage.getItem('belka:accent')); } catch (_) { apply(null); }
    input?.addEventListener('input', () => {
        apply(input.value);
        try { localStorage.setItem('belka:accent', input.value); } catch (_) {}
    });
})();
