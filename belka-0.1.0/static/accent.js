'use strict';

(() => {
    const input = document.getElementById('settings-accent');
    function apply(value) {
        if (!/^#[a-f0-9]{6}$/i.test(value)) value = '#ffffff';
        const [red, green, blue] = value.slice(1).match(/../g).map((part) => {
            const channel = parseInt(part, 16) / 255;
            return channel <= 0.04045 ? channel / 12.92 : ((channel + 0.055) / 1.055) ** 2.4;
        });
        const luminance = 0.2126 * red + 0.7152 * green + 0.0722 * blue;
        const style = document.documentElement.style;
        input.value = value;
        style.setProperty('--accent', value);
        style.setProperty('--accent-hover', value);
        style.setProperty('--accent-ink', luminance >= 0.179 ? '#000000' : '#ffffff');
    }
    try { apply(localStorage.getItem('belka:accent')); } catch (_) { apply(null); }
    input.addEventListener('input', () => {
        apply(input.value);
        try { localStorage.setItem('belka:accent', input.value); } catch (_) {}
    });
})();
