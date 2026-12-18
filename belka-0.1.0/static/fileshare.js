'use strict';

// Отправка файлов через внешние файлообменники без регистрации.
// Провайдеры пингуются параллельно, самый быстрый доступный пробуем
// первым: доступность в России у всех разная, и жёстко зашитый один
// сервис ломал бы отправку целиком при его блокировке.
window.BelkaFiles = (() => {
    // Приоритет: GoFile первым (если отвечает), дальше фолбэки по скорости пробы.
    // tmpfiles/catbox/litterbox убраны: их доступность/политики нестабильны.
    const PROBES = [
        ['gofile', 'https://api.gofile.io/servers'],
        ['filebin', 'https://filebin.net/'],
    ];
    const KNOWN_HOSTS = ['gofile.io', 'filebin.net', 'wormhole.app', 'upload.disroot.org', 'send.vis.ee'];
    const PREVIEW_EXT = ['png', 'jpg', 'jpeg', 'gif', 'webp', 'avif', 'svg', 'mp4', 'webm', 'mov', 'mp3', 'wav', 'ogg', 'opus', 'pdf', 'txt'];

    async function ping(url, timeout = 4000) {
        const started = performance.now();
        const controller = new AbortController();
        const timer = setTimeout(() => controller.abort(), timeout);
        try {
            await fetch(url, { method: 'HEAD', mode: 'no-cors', signal: controller.signal, cache: 'no-store' });
            return performance.now() - started;
        } catch (_) {
            return null;
        } finally {
            clearTimeout(timer);
        }
    }

    async function reachableProviders() {
        const results = await Promise.all(PROBES.map(async ([name, url]) => {
            const latency = await ping(url);
            return latency === null ? null : [name, latency];
        }));
        const byLatency = results.filter(Boolean).sort((a, b) => a[1] - b[1]).map(([name]) => name);
        // GoFile — основной: если отвечает, пробуем его первым независимо от пинга.
        return byLatency.includes('gofile')
            ? ['gofile', ...byLatency.filter((name) => name !== 'gofile')]
            : byLatency;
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

    function formWith(file, fields, fileField) {
        const form = new FormData();
        for (const [key, value] of fields) form.append(key, value);
        form.append(fileField, file, file.name);
        return form;
    }

    async function uploadGofile(file, onProgress) {
        const servers = await (await fetch('https://api.gofile.io/servers', { signal: AbortSignal.timeout(4000) })).json();
        const server = servers?.data?.servers?.[0]?.name;
        if (!server) throw new Error('GoFile не дал сервер загрузки');
        const text = await xhrUpload(`https://${server}.gofile.io/contents/uploadfile`, formWith(file, [], 'file'), onProgress);
        const reply = JSON.parse(text);
        if (!reply?.data?.downloadPage) throw new Error('GoFile не вернул ссылку');
        return reply.data.downloadPage;
    }

    async function uploadFilebin(file, onProgress) {
        const url = `https://filebin.net/${encodeURIComponent(file.name)}`;
        const text = await new Promise((resolve, reject) => {
            const xhr = new XMLHttpRequest();
            xhr.open('PUT', url);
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
            xhr.send(file);
        });
        const found = text.match(/https:\/\/[^\s"']+/);
        return found ? found[0] : url;
    }

    const UPLOADERS = {
        gofile: uploadGofile,
        filebin: uploadFilebin,
    };

    async function upload(file, onStatus) {
        const ordered = await reachableProviders();
        if (!ordered.length) {
            throw new Error('Файлообменники недоступны из этой сети. Попробуй позже или с другого интернета.');
        }
        let lastError = null;
        for (const provider of ordered) {
            try {
                onStatus?.(`Заливаем на ${provider}…`);
                // Прогресс сообщаем только при смене процента: onprogress у XHR
                // стреляет очень часто, а статус обновляет DOM/state на каждый чих.
                let lastPct = -1;
                const url = await UPLOADERS[provider](file, (fraction) => {
                    const pct = Math.round(fraction * 100);
                    if (pct !== lastPct) {
                        lastPct = pct;
                        onStatus?.(`Заливаем на ${provider}… ${pct}%`);
                    }
                });
                return { url, provider };
            } catch (error) {
                lastError = error;
            }
        }
        throw new Error(lastError?.message || 'Не удалось залить файл ни на один сервис');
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

    function previewable(url) {
        let parsed;
        try { parsed = new URL(url); } catch (_) { return false; }
        const path = parsed.pathname.toLowerCase();
        if (PREVIEW_EXT.some((ext) => path.endsWith(`.${ext}`))) return true;
        // Лендинг файлообменника сам показывает превью.
        return KNOWN_HOSTS.includes(parsed.hostname);
    }

    function card(text) {
        const match = text.match(/https?:\/\/[^\s<>]+/);
        if (!match) return null;
        const url = match[0].replace(/[.,)]+$/, '');
        let parsed;
        try { parsed = new URL(url); } catch (_) { return null; }
        const marker = text.split('\n').find((line) => line.startsWith('📎'));
        if (!marker && !KNOWN_HOSTS.includes(parsed.hostname)) return null;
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
            try { name = decodeURIComponent(parsed.pathname.split('/').filter(Boolean).pop() || 'Файл'); } catch (_) { name = parsed.pathname.split('/').filter(Boolean).pop() || 'Файл'; }
        }
        return { url, name, sizeText, previewable: previewable(url) };
    }

    return { upload, messageText, card, humanSize };
})();
