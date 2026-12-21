'use strict';

const BelkaCrypto = (() => {
    const encoder = new TextEncoder();
    const decoder = new TextDecoder('utf-8', { fatal: true });
    const curve = { name: 'ECDH', namedCurve: 'P-256' };
    const aes = { name: 'AES-GCM', length: 256 };
    const random = (length) => crypto.getRandomValues(new Uint8Array(length));
    const encode = (buffer) => {
        const bytes = new Uint8Array(buffer);
        let binary = '';
        for (let i = 0; i < bytes.length; i += 8192) {
            binary += String.fromCharCode(...bytes.subarray(i, i + 8192));
        }
        return btoa(binary);
    };
    const decode = (base64) => Uint8Array.from(atob(base64), (char) => char.charCodeAt(0));
    const context = (...values) => encoder.encode(JSON.stringify(['Belka v1', ...values]));

    async function passwordBits(password, salt) {
        const key = await crypto.subtle.importKey('raw', encoder.encode(password), 'PBKDF2', false, ['deriveBits']);
        return crypto.subtle.deriveBits({
            name: 'PBKDF2', hash: 'SHA-256', iterations: 600_000, salt,
        }, key, 256);
    }

    async function credentials(username, password, register) {
        const login_secret = encode(await passwordBits(password, context('login', username)));
        if (!register) return { username, login_secret };

        const pair = await crypto.subtle.generateKey(curve, true, ['deriveBits']);
        const publicKey = encode(await crypto.subtle.exportKey('raw', pair.publicKey));
        const privateKey = await crypto.subtle.exportKey('pkcs8', pair.privateKey);
        const salt = encode(random(16));
        const iv = random(12);
        const key = await storageKey(password, username, salt);
        const wrapped = await seal(key, iv, privateKey, 'identity', username, publicKey);
        return {
            username,
            login_secret,
            crypto_public_key: publicKey,
            private_key_wrapped: encode(wrapped),
            key_salt: salt,
            key_iv: encode(iv),
        };
    }

    async function storageKey(password, username, salt) {
        const bits = await passwordBits(password, context('storage', username, salt));
        return crypto.subtle.importKey('raw', bits, aes, false, ['encrypt', 'decrypt']);
    }

    function seal(key, iv, data, ...aad) {
        return crypto.subtle.encrypt({ name: 'AES-GCM', iv, additionalData: context(...aad) }, key, data);
    }

    function open(key, iv, data, ...aad) {
        return crypto.subtle.decrypt({ name: 'AES-GCM', iv, additionalData: context(...aad) }, key, data);
    }

    async function unlock(account, password) {
        const { id, username, crypto_public_key: publicKey } = account;
        const storage = await storageKey(password, username, account.key_salt);
        const bytes = await open(
            storage, decode(account.key_iv), decode(account.private_key_wrapped),
            'identity', username, publicKey,
        );
        const identity = await crypto.subtle.importKey('pkcs8', bytes, curve, false, ['deriveBits']);
        new Uint8Array(bytes).fill(0);
        return { id, username, publicKey, identity, pairs: new Map() };
    }

    function pairKey(session, peer) {
        const { user_id: id, username, crypto_public_key: publicKey } = peer;
        if (id === session.id && (username !== session.username || publicKey !== session.publicKey)) {
            throw new Error('Сервер вернул другой ключ вашего аккаунта.');
        }
        const pin = 'belka:key:' + JSON.stringify([session.username, username]);
        const previous = localStorage.getItem(pin);
        if (previous !== null && previous !== JSON.stringify([id, publicKey])) {
            throw new Error(`Ключ пользователя ${username} изменился. Сверьте его отпечаток.`);
        }
        const pairId = JSON.stringify([pin, id, publicKey]);
        if (!session.pairs.has(pairId)) {
            const pending = (async () => {
                const remote = await crypto.subtle.importKey('raw', decode(publicKey), curve, false, []);
                const secret = await crypto.subtle.deriveBits({ name: 'ECDH', public: remote }, session.identity, 256);
                const material = await crypto.subtle.importKey('raw', secret, 'HKDF', false, ['deriveKey']);
                const key = await crypto.subtle.deriveKey({
                    name: 'HKDF', hash: 'SHA-256', salt: context('pair'),
                    info: context(Math.min(id, session.id), Math.max(id, session.id)),
                }, material, aes, false, ['encrypt', 'decrypt']);
                const current = localStorage.getItem(pin);
                if (current !== null && current !== JSON.stringify([id, publicKey])) {
                    throw new Error(`Ключ пользователя ${username} изменился.`);
                }
                localStorage.setItem(pin, JSON.stringify([id, publicKey]));
                return key;
            })();
            session.pairs.set(pairId, pending);
            pending.catch(() => session.pairs.delete(pairId));
        }
        return session.pairs.get(pairId);
    }

    async function fingerprint(publicKey) {
        const hash = new Uint8Array(await crypto.subtle.digest('SHA-256', decode(publicKey)));
        return Array.from(hash, (byte) => byte.toString(16).padStart(2, '0')).join('').match(/.{4}/g).join(' ');
    }

    async function encrypt(session, conversationId, text, members, purpose = 'message') {
        if (!members.some((member) => member.user_id === session.id)) {
            throw new Error('Ваш ключ отсутствует в списке участников.');
        }
        const bytes = random(32);
        const key = await crypto.subtle.importKey('raw', bytes, aes, false, ['encrypt']);
        const iv = random(12);
        const aad = purpose === 'message'
            ? [conversationId, session.id, encode(iv)]
            : [conversationId, session.id, encode(iv), purpose];
        const ciphertext = await seal(key, iv, encoder.encode(text), 'message', ...aad);
        try {
            const envelopes = await Promise.all(members.map(async (member) => {
                const nonce = random(12);
                const pair = await pairKey(session, member);
                const wrapped = await seal(pair, nonce, bytes, 'envelope', ...aad, member.user_id);
                return { user_id: member.user_id, iv: encode(nonce), wrapped_key: encode(wrapped) };
            }));
            return { version: 1, iv: encode(iv), ciphertext: encode(ciphertext), envelopes };
        } finally {
            bytes.fill(0);
        }
    }

    async function decrypt(session, message, purpose = 'message') {
        const { payload, conversation_id, user_id } = message;
        const envelope = payload.envelopes.find((item) => item.user_id === session.id);
        if (!envelope) return 'Сообщение недоступно: для вас нет ключа.';
        if (payload.version !== 1) throw new Error('Неизвестная версия шифрования');
        const pair = await pairKey(session, message);
        const aad = purpose === 'message'
            ? [conversation_id, user_id, payload.iv]
            : [conversation_id, user_id, payload.iv, purpose];
        const bytes = await open(pair, decode(envelope.iv), decode(envelope.wrapped_key), 'envelope', ...aad, session.id);
        const key = await crypto.subtle.importKey('raw', bytes, aes, false, ['decrypt']);
        const text = decoder.decode(await open(key, decode(payload.iv), decode(payload.ciphertext), 'message', ...aad));
        if (purpose === 'message' && [...text].length > Number(document.documentElement.dataset.messageLimit || 500)) {
            throw new Error('Сообщение превышает лимит');
        }
        return text;
    }


    /* ── Сохранение сессии между перезагрузками ───────────────────
       Раньше токен лежал в sessionStorage и стирался на каждом старте,
       а ключ расшифровки умирал вместе со вкладкой. Здесь ключ уходит в
       IndexedDB как CryptoKey: браузер хранит только его, без сырых байт
       и без пароля. Экспортировать такой ключ нельзя (extractable=false),
       поэтому восстановление сессии не ослабляет шифрование. */

    const DB_NAME = 'belka';
    const DB_STORE = 'identity';

    function openDb() {
        return new Promise((resolve, reject) => {
            const request = indexedDB.open(DB_NAME, 1);
            request.onupgradeneeded = () => {
                const db = request.result;
                if (!db.objectStoreNames.contains(DB_STORE)) db.createObjectStore(DB_STORE);
            };
            request.onsuccess = () => resolve(request.result);
            request.onerror = () => reject(request.error);
        });
    }

    function idb(operation) {
        return openDb().then((db) => new Promise((resolve, reject) => {
            const tx = db.transaction(DB_STORE, operation.mode);
            const store = tx.objectStore(DB_STORE);
            const request = operation.run(store);
            request.onsuccess = () => resolve(request.result);
            request.onerror = () => reject(request.error);
            tx.oncomplete = () => db.close();
        }));
    }

    // Кладём только то, что нужно, чтобы после перезагрузки собрать сессию
    // заново: сам ключ (CryptoKey) и обёртку на случай, если придётся
    // просить пароль повторно на другом устройстве.
    async function remember(account, session) {
        const record = {
            id: account.id,
            username: account.username,
            publicKey: account.crypto_public_key,
            identity: session.identity,
            wrapped: {
                id: account.id,
                username: account.username,
                crypto_public_key: account.crypto_public_key,
                private_key_wrapped: account.private_key_wrapped,
                key_salt: account.key_salt,
                key_iv: account.key_iv,
            },
        };
        return idb({ mode: 'readwrite', run: (store) => store.put(record, 'session') });
    }

    async function recall() {
        let record;
        try {
            record = await idb({ mode: 'readonly', run: (store) => store.get('session') });
        } catch (_) {
            return null;
        }
        if (!record || !record.identity || !record.id) return null;
        return {
            account: record.wrapped,
            session: {
                id: record.id,
                username: record.username,
                publicKey: record.publicKey,
                identity: record.identity,
                pairs: new Map(),
            },
        };
    }

    async function forget() {
        try {
            await idb({ mode: 'readwrite', run: (store) => store.delete('session') });
        } catch (_) { /* приватный режим — не беда, просто не запомнили */ }
    }

    function sealMedia(key, room, from, to, kind, data) {
        const iv = random(12);
        return seal(key, iv, data, 'call-media', room, from, to, kind).then((ciphertext) => ({ iv, ciphertext }));
    }

    function openMedia(key, room, from, to, kind, packet) {
        return open(key, packet.subarray(9, 21), packet.subarray(21), 'call-media', room, from, to, kind);
    }

    function newBlobKey() {
        const raw = random(32);
        try { return encode(raw); }
        finally { raw.fill(0); }
    }

    async function sealBlob(kind, bytes, encodedKey = newBlobKey()) {
        const raw = decode(encodedKey);
        const iv = random(12);
        try {
            const key = await crypto.subtle.importKey('raw', raw, aes, false, ['encrypt']);
            const ciphertext = await seal(key, iv, bytes, 'blob-v1', kind);
            return { key: encodedKey, packet: new Blob([iv, ciphertext]) };
        } finally { raw.fill(0); }
    }

    async function openBlob(kind, encodedKey, packet) {
        const raw = decode(encodedKey);
        try {
            if (raw.length !== 32 || packet.byteLength < 28) throw new Error('Invalid encrypted file');
            const key = await crypto.subtle.importKey('raw', raw, aes, false, ['decrypt']);
            return await open(key, new Uint8Array(packet, 0, 12), new Uint8Array(packet, 12), 'blob-v1', kind);
        } finally { raw.fill(0); }
    }

    return { credentials, unlock, fingerprint, encrypt, decrypt, remember, recall, forget, pairKey, sealMedia, openMedia, newBlobKey, sealBlob, openBlob };
})();
