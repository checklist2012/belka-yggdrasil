'use strict';

// Файлы отправляются только через GoFile — один публичный файлообменник
// без регистрации. Belka не хранит файлы у себя и не шифрует их: пользователь
// видит предупреждение ещё до выбора файла.
window.BelkaFiles = (() => {
    const HOST = 'gofile.io';
    const API = 'https://api.gofile.io/servers';
    const PREVIEW_EXT = ['png', 'jpg', 'jpeg', 'gif', 'webp', 'avif', 'svg', 'mp4', 'webm', 'mov', 'mp3', 'wav', 'ogg', 'opus', 'pdf', 'txt'];

    // Проверяем доступность одним быстрым запросом. Если сети нет, сразу
    // отдаём понятную ошибку вместо долгого ожидания заливки.
    async function gofileAvailable(timeout = 4000) {
        const controller = new AbortController();
        const timer = setTimeout(() => controller.abort(), timeout);
        try {
            await fetch(API, { method: 'HEAD', mode: 'no-cors', signal: controller.signal, cache: 'no-store' });
            return true;
        } catch (_) {
            return false;
        } finally {
            clearTimeout(timer);
        }
    }

    function xhrUpload(url, body, onProgress) {
        return new Promise((resolve, reject) => {
            const xhr = new XMLHttpRequest();
            xhr.open('POST', url);
            xhr.timeout = 600_000;
            xhr.upload.onprogress = (event) => {
                if (event.lengthComputable && onProgress) onProgress(event.loaded / event.total);
            };
            xhr.onload = () => {
                if (xhr.status >= 200 && xhr.status < 300) resolve(xhr.responseText);
                else reject(new Error(xhr.responseText.slice(0, 160) || `Сервер ответил ${xhr.status}`));
            };
            xhr.onerror = () => reject(new Error('Сеть не дала залить файл'));
            xhr.ontimeout = () => reject(new Error('Заливка заняла слишком долго'));
            xhr.send(body);
        });
    }

    async function uploadGofile(file, onProgress) {
        const reply = await (await fetch(API, { signal: AbortSignal.timeout(4000) })).json();
        const server = reply?.data?.servers?.[0]?.name;
        if (!server) throw new Error('GoFile не дал сервер загрузки');
        const form = new FormData();
        form.append('file', file, file.name);
        const text = await xhrUpload(`https://${server}.gofile.io/contents/uploadfile`, form, onProgress);
        const result = JSON.parse(text);
        if (!result?.data?.downloadPage) throw new Error('GoFile не вернул ссылку');
        return result.data.downloadPage;
    }

    async function upload(file, onStatus) {
        onStatus?.('Заливаем на gofile…');
        if (!await gofileAvailable()) {
            throw new Error('GoFile недоступен из этой сети. Попробуй позже или с другого интернета.');
        }
        // Статус обновляем только при смене процента: onprogress у XHR стреляет очень часто.
        let lastPct = -1;
        const url = await uploadGofile(file, (fraction) => {
            const pct = Math.round(fraction * 100);
            if (pct !== lastPct) {
                lastPct = pct;
                onStatus?.(`Заливаем на gofile… ${pct}%`);
            }
        });
        return { url, provider: 'gofile' };
    }

    function humanSize(bytes) {
        if (bytes >= 1024 ** 3) return `${(bytes / 1024 ** 3).toFixed(1)} ГБ`;
        if (bytes >= 1024 ** 2) return `${(bytes / 1024 ** 2).toFixed(1)} МБ`;
        if (bytes >= 1024) return `${Math.round(bytes / 1024)} КБ`;
        return `${bytes} Б`;
    }

    function messageText(file, url) {
        return `📎 Файл: ${file.name} (${humanSize(file.size)})\n${url}`;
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

    return { upload, messageText, card, humanSize };
})();
