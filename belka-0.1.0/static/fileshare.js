'use strict';

window.BelkaFiles = (() => {
    const HOST = 'gofile.io';
    const CHUNK = 512 * 1024;
    const MAX = 100 * 1024 * 1024;
    const PREVIEW_EXT = ['png', 'jpg', 'jpeg', 'gif', 'webp', 'avif', 'svg', 'mp4', 'webm', 'mov', 'mp3', 'wav', 'ogg', 'opus', 'pdf', 'txt'];

    async function request(path, options = {}) {
        const response = await fetch(path, { ...options, signal: AbortSignal.timeout(30000), redirect: 'error' });
        if (!response.ok) throw new Error(`Вложение: HTTP ${response.status}`);
        return response;
    }

    function cancel(id) {
        return request(`/attachments/${id}`, { method: 'DELETE' }).catch(() => {});
    }

    async function upload(room, file, current, onProgress) {
        if (file.size > MAX) throw new Error('Файл: до 100 МиБ');
        const key = BelkaCrypto.newBlobKey();
        const response = await request(`/conversations/${room}/attachments`, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ size: file.size }),
        });
        const { id } = await response.json();
        if (!Number.isSafeInteger(id) || id <= 0) throw new Error('Некорректный ID вложения');
        try {
            for (let index = 0; index < Math.max(1, Math.ceil(file.size / CHUNK)); index++) {
                if (!current()) throw new Error('Диалог изменился');
                const end = Math.min(file.size, (index + 1) * CHUNK);
                const bytes = await file.slice(index * CHUNK, end).arrayBuffer();
                const { packet } = await BelkaCrypto.sealBlob(`attachment:${index}`, bytes, key);
                if (!current()) throw new Error('Диалог изменился');
                await request(`/attachments/${id}/${index}`, {
                    method: 'PUT', headers: { 'Content-Type': 'application/vnd.belka.encrypted' }, body: packet,
                });
                onProgress(Math.round(end * 100 / Math.max(1, file.size)));
            }
            return { 'belka-file-v1': id, name: file.name.slice(0, 255), size: file.size, key };
        } catch (error) {
            await cancel(id);
            throw error;
        }
    }

    async function download(info, current) {
        const parts = [];
        for (let index = 0; index < Math.max(1, Math.ceil(info.size / CHUNK)); index++) {
            if (!current()) return;
            const response = await request(`/attachments/${info.id}/${index}`);
            const packet = new Uint8Array(Math.min(CHUNK, info.size - index * CHUNK) + 28);
            const reader = response.body.getReader();
            let offset = 0;
            try {
                for (;;) {
                    const { value, done } = await reader.read();
                    if (done) break;
                    if (value.length > packet.length - offset) throw new Error('Некорректный размер вложения');
                    packet.set(value, offset);
                    offset += value.length;
                }
            } finally { await reader.cancel().catch(() => {}); }
            if (offset !== packet.length) throw new Error('Вложение загружено не полностью');
            parts.push(await BelkaCrypto.openBlob(`attachment:${index}`, info.key, packet.buffer));
        }
        if (!current()) return;
        const url = URL.createObjectURL(new Blob(parts, { type: 'application/octet-stream' }));
        const link = document.createElement('a');
        link.download = info.name;
        link.href = url;
        link.click();
        setTimeout(() => URL.revokeObjectURL(url), 30000);
    }

    function humanSize(bytes) {
        if (bytes >= 1024 ** 3) return `${(bytes / 1024 ** 3).toFixed(1)} ГБ`;
        if (bytes >= 1024 ** 2) return `${(bytes / 1024 ** 2).toFixed(1)} МБ`;
        if (bytes >= 1024) return `${Math.round(bytes / 1024)} КБ`;
        return `${bytes} Б`;
    }

    function isGofile(url) {
        let parsed;
        try { parsed = new URL(url); } catch (_) { return false; }
        return parsed.hostname === HOST || parsed.hostname.endsWith(`.${HOST}`);
    }

    function previewable(url) {
        let parsed;
        try { parsed = new URL(url); } catch (_) { return false; }
        const path = parsed.pathname.toLowerCase();
        return PREVIEW_EXT.some((ext) => path.endsWith(`.${ext}`)) || isGofile(url);
    }

    // Карточка собирается только из нашей строки «📎 Файл: …» либо из ссылки
    // на gofile. Старые сообщения с меткой продолжают отображаться нормально.
    function card(text) {
        if (text.trimStart().startsWith('{')) {
            try {
                const value = JSON.parse(text);
                const id = value?.['belka-file-v1'];
                if (Number.isSafeInteger(id) && id > 0 && Number.isSafeInteger(value.size)
                    && value.size >= 0 && value.size <= MAX && typeof value.key === 'string'
                    && typeof value.name === 'string') {
                    const name = value.name.slice(0, 255).replace(/[\\/\r\n\0]/g, '_') || 'Файл';
                    return { id, name, size: value.size, sizeText: humanSize(value.size), key: value.key };
                }
            } catch (_) {}
        }
        const match = text.match(/https?:\/\/[^\s<>]+/);
        if (!match) return null;
        const url = match[0].replace(/[.,)]+$/, '');
        const marker = text.split('\n').find((line) => line.startsWith('📎'));
        if (!marker && !isGofile(url)) return null;
        let name = '';
        let sizeText = '';
        if (marker) {
            const cleaned = marker.replace(/^📎\s*Файл:\s*/, '').replace(/^📎\s*/, '');
            const open = cleaned.indexOf(' (');
            if (open > 0 && cleaned.endsWith(')')) {
                name = cleaned.slice(0, open);
                sizeText = cleaned.slice(open + 2, -1);
            } else {
                name = cleaned;
            }
        }
        if (!name) {
            try { name = decodeURIComponent(new URL(url).pathname.split('/').filter(Boolean).pop() || 'Файл'); }
            catch (_) { name = 'Файл'; }
        }
        return { url, name, sizeText, previewable: previewable(url) };
    }

    return { upload, cancel, download, card, humanSize };
})();
