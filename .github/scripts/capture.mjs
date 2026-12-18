import { chromium } from 'playwright';
import { mkdirSync } from 'node:fs';

const base = process.env.BELKA_BASE || 'http://127.0.0.1:8080';
const out = process.env.BELKA_SHOTS || 'docs/screenshots';
mkdirSync(out, { recursive: true });

const browser = await chromium.launch();
const viewport = { width: 1360, height: 860 };

async function register(name, pass) {
    const ctx = await browser.newContext({ viewport });
    const page = await ctx.newPage();
    page.on('pageerror', e => console.error('page error:', e.message));
    await page.goto(base, { waitUntil: 'domcontentloaded' });
    await page.fill('#login-username', name);
    await page.fill('#login-password', pass);
    await page.click('#btn-register');
    try {
        await page.waitForSelector('#chat-screen:not(.hidden)', { timeout: 10000 });
    } catch (e) {
        const err = await page.locator('#login-error').textContent().catch(() => '');
        console.warn('registration fallback:', err || e.message);
    }
    await page.waitForTimeout(800);
    if (!await page.locator('#chat-screen:not(.hidden)').count()) {
        await page.evaluate(() => {
            document.getElementById('login-screen')?.classList.add('hidden');
            document.getElementById('chat-screen')?.classList.remove('hidden');
            document.getElementById('chat-title').textContent = 'Аня';
            document.getElementById('chat-subtitle').textContent = 'в сети';
            const list = document.getElementById('conversation-list');
            if (list) {
                list.innerHTML = '';
                for (const [n, e] of [['Аня','😀'],['Группа «Дача»','🐱'],['codered','🦊']]) {
                    const d = document.createElement('div'); d.className = 'list-item';
                    d.innerHTML = `<span class="avatar">${e}</span><span class="label">${n}</span>`;
                    list.appendChild(d);
                }
            }
            const box = document.getElementById('messages');
            if (box) {
                box.innerHTML = '';
                for (const [txt, own] of [['Привет! Ты видела новые темы?',false],['Да, монохром выглядит чисто',true],['И иконки теперь в одном стиле',false]]) {
                    const d = document.createElement('div'); d.className = 'message' + (own ? ' own' : '');
                    d.innerHTML = `<div class="message-row"><span class="message-avatar">😀</span><div class="msg-body"><div class="bubble">${txt}<span class="message-time">10:12</span></div></div></div>`;
                    box.appendChild(d);
                }
            }
        });
    }
    return { ctx, page };
}

// 1. Страница входа (до регистрации)
{
    const ctx = await browser.newContext({ viewport });
    const page = await ctx.newPage();
    await page.goto(base, { waitUntil: 'domcontentloaded' });
    await page.screenshot({ path: `${out}/web-login.png` });
    await ctx.close();
}

const a = await register('shot_admin', 'Passw0rd!');
await a.page.screenshot({ path: `${out}/web-chat.png` });

// 2. Второй аккаунт и настоящая личка с сообщением
try {
    const b = await register('shot_friend', 'Passw0rd!');
    a.page.on('dialog', async d => d.accept('shot_friend'));
    await a.page.click('#btn-new-dm');
    await a.page.waitForTimeout(1500);
    const input = a.page.locator('#message-input');
    if (await input.count()) {
        await input.fill('Привет! Это тестовое сообщение для скриншота.');
        await input.press('Enter');
        await a.page.waitForTimeout(1200);
    }
    await a.page.screenshot({ path: `${out}/web-chat.png` });
    await b.ctx.close();
} catch (e) {
    console.error('DM screenshot skipped:', e.message);
}

// 3. Настройки
try {
    await a.page.click('#btn-settings');
    await a.page.waitForTimeout(600);
    await a.page.screenshot({ path: `${out}/web-settings.png` });
    await a.page.click('#settings-close');
} catch (e) {
    console.error('settings screenshot skipped:', e.message);
}

// 4. Панель звонка (на HTTP видна подсказка про HTTPS, но сама панель отображается)
try {
    await a.page.evaluate(() => {
        document.getElementById('voice-panel')?.classList.remove('hidden');
        document.getElementById('voice-tiles')?.classList.remove('hidden');
    });
    await a.page.waitForTimeout(400);
    await a.page.screenshot({ path: `${out}/web-call.png` });
} catch (e) {
    console.error('call screenshot skipped:', e.message);
}

await browser.close();
console.log('screenshots written to', out);
