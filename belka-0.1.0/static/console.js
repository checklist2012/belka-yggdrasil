// ============================================================
// Belka — консоль сервера: каналы, роли, участники
// ============================================================
// Отдельный файл, а не ещё сотня строк в app.js: здесь всё, что относится к
// серверу как к настройке — список каналов в сайдбаре, роли с правами и
// цветом, назначение роли человеку. Переписка, звонки и сообщения остаются в
// app.js; он дёргает этот модуль из renderServers() и selectServer().
//
// Почему права читаются из ответа /servers, а не считаются здесь по текстовой
// роли: «Администратор» — обычная запись в server_roles, владелец может снять
// с неё manage_roles. Клиент, который рисует кнопки по слову 'admin', после
// такой правки показывал бы кнопки, которые сервер отвергнет с 403.

'use strict';

const BelkaConsole = (() => {
    const { escapeText } = BelkaUI;

    // Пары «ключ права — название — подсказка». Порядок важен: сверху то, что
    // даёт власть над сервером, снизу обычные возможности. Человек, который
    // правит роль, читает сверху вниз и сначала видит опасное.
    const PERMISSION_LIST = [
        ['manage_server', 'Управлять сервером', 'Менять настройки сервера'],
        ['manage_roles', 'Управлять ролями', 'Создавать роли и выдавать их'],
        ['manage_channels', 'Управлять каналами', 'Создавать и удалять каналы'],
        ['invite', 'Приглашать', 'Создавать ссылки-приглашения'],
        ['kick', 'Выгонять', 'Убирать человека с сервера'],
        ['ban', 'Блокировать', 'Запрещать вход и снимать блокировку'],
        ['send_messages', 'Писать', 'Отправлять сообщения в каналы'],
        ['join_voice', 'Заходить в голос', 'Слушать и говорить в голосовых каналах'],
    ];

    // Пределы каналов задаёт администратор экземпляра (сервер отдаёт их в
    // /rtc-config); фолбэк 4/2 — дефолты сервера. Сервер всё равно проверит
    // и ответит 409 при создании сверх лимита.
    const chanLimits = () => ({
        text: Number(typeof rtcConfig !== 'undefined' ? rtcConfig?.textChannelsLimit : 0) > 0 ? Number(rtcConfig.textChannelsLimit) : 4,
        voice: Number(typeof rtcConfig !== 'undefined' ? rtcConfig?.voiceChannelsLimit : 0) > 0 ? Number(rtcConfig.voiceChannelsLimit) : 2,
    });

    // Кэш списка каналов. Ключ — id сервера, чтобы переключение между
    // серверами не показывало каналы предыдущего.
    const cache = { serverId: null, channels: [] };
    let channelsGen = 0;

    // ── Мелкие помощники ─────────────────────────────────────

    function activeServer() {
        return servers.find((item) => item.id === activeServerId) || null;
    }

    function permissions() {
        return activeServer()?.permissions || {};
    }

    function node(tag, className, text) {
        const element = document.createElement(tag);
        if (className) element.className = className;
        if (text !== undefined) element.textContent = text;
        return element;
    }

    function statusLine(text, kind = '') {
        const line = node('p', 'console-status' + (kind ? ' ' + kind : ''), text);
        line.setAttribute('role', 'status');
        return line;
    }

    function colorDot(color) {
        const dot = node('span', 'role-dot');
        // Пустой цвет — не ошибка: роль без цвета существует и должна
        // выглядеть нейтрально, а не как сломанная картинка.
        dot.style.background = color || 'var(--text-muted)';
        return dot;
    }

    // ── Каналы в сайдбаре ────────────────────────────────────

    async function loadChannels(server) {
        const gen = ++channelsGen;
        const res = await api(`/servers/${server.id}/channels`);
        if (!res.ok) {
            // Тихо: панель останется с прошлым списком, а причина видна в
            // общем статусе соединения. Кричать в тост на каждый реконнект
            // хуже, чем показать пустой список.
            return;
        }
        const list = await res.json();
        if (gen !== channelsGen || activeServerId !== server.id) return;
        cache.serverId = server.id;
        cache.channels = list;
        renderChannels();
    }

    function renderChannels() {
        const box = document.getElementById('channel-list');
        const server = activeServer();
        if (!box || !server) return;
        if (cache.serverId !== server.id) {
            box.replaceChildren();
            return;
        }

        const rows = cache.channels.map((channel) => {
            const voice = channel.kind === 'voice';
            const button = node('button', 'channel' + (voice ? ' channel-voice' : ' channel-text'));
            button.type = 'button';
            button.dataset.channelId = String(channel.id);

            // Подсветка: для текстового канала — открытая беседа, для
            // голосового — тот, в который человек реально вошёл.
            const current = voice
                ? voiceConversationId === channel.id
                : activeConversationId === channel.id;
            button.classList.toggle('active', current);
            button.setAttribute('aria-current', current ? 'true' : 'false');

            const icon = node('span', 'channel-icon', voice ? (current ? '🔊' : '🔈') : '#');
            icon.setAttribute('aria-hidden', 'true');
            const name = node('span', 'channel-name', channel.name || 'без названия');
            button.append(icon, name);
            button.title = voice ? `Голосовой канал «${channel.name}»` : `Текстовый канал «${channel.name}»`;

            // Повторный клик по голосовому каналу — выход из него. Иначе
            // выключить микрофон можно только найдя ту же кнопку в шапке, и
            // человек с непривычки остаётся «в эфире».
            button.onclick = () => {
                if (voice) toggleVoice(channel);
                else openText(channel);
            };
            button.oncontextmenu = (event) => {
                event.preventDefault();
                const srv = activeServer();
                const prm = permissions();
                const canDelete = srv && (srv.owner_id === myId || prm.manage_server || prm.manage_channels);
                if (!canDelete) {
                    toast('Удалять каналы может владелец сервера или администратор', 'error');
                    return;
                }
                deleteConversationWithConfirm(channel.id, channel.name || 'без названия', voice ? 'голосовой канал' : 'текстовый канал');
            };
            if (!voice) return button;
            const people = channel.voice_members || [];
            button.append(node('span', 'voice-count', `${people.length}/${rtcConfig.voiceCapacity || 8}`));
            const group = node('div', 'voice-channel-entry');
            group.append(button);
            for (const member of people) {
                const row = node('div', 'voice-person');
                const avatar = node('span', 'voice-avatar', member.avatar_emoji || '👤');
                avatar.classList.toggle('speaking', member.speaking);
                const nick = BelkaDirectory.link(member.user_id, member.display_name || member.username, server.id);
                nick.classList.add('voice-person-name');
                row.append(avatar, nick);
                const indicator = BelkaVoice.muteIcon(member);
                if (indicator) row.append(indicator);
                if (voiceConversationId === channel.id && member.user_id !== myId) row.oncontextmenu = (event) => {
                    event.preventDefault();
                    BelkaVoice.participantMenu(member);
                };
                if (member.user_id !== myId && permissions().kick) {
                    const mute = node('button', 'mini', member.admin_muted ? 'Снять мут' : 'Мут');
                    mute.type = 'button';
                    mute.onclick = async () => {
                        const res = await api(`/voice/${channel.id}/mute/${member.user_id}`, 'POST', { muted: !member.admin_muted });
                        if (!res.ok) toast(await errorText(res), 'error');
                    };
                    row.append(mute);
                }
                group.append(row);
            }
            return group;
        });

        box.replaceChildren(...rows);
        syncButtons();
    }

    function openText(channel) {
        openConversation(channel.id, `# ${channel.name}`, 'server');
    }

    async function toggleVoice(channel) {
        if (voiceConversationId === channel.id) {
            openVoiceChannel(channel);
            return;
        }
        if (callState !== 'idle' || voiceJoining) {
            toast('Сначала завершите текущий вызов или подключение.');
            return;
        }
        if (voiceConversationId !== null) leaveVoiceChat();
        if (await joinVoiceChat(channel.id)) openVoiceChannel(channel);
        // joinVoiceChat меняет voiceConversationId асинхронно; перерисовываем
        // после завершения, а не по оптимистичному клику.
        renderChannels();
    }

    function openVoiceChannel(channel) {
        voiceChannelView = channel.id;
        document.querySelector('#chat-title').textContent = `🔊 ${channel.name}`;
        document.querySelector('#chat-subtitle').textContent = 'Голосовой канал';
        document.querySelector('.sidebar').classList.remove('mobile-open');
        renderVoiceUi();
    }

    // Кнопки, которые зависят от прав: настройки сервера, приглашение, новый
    // канал. Одна функция на всех — чтобы не было трёх разных представлений о
    // том, кто здесь «админ».
    function syncButtons() {
        const perms = permissions();
        const server = activeServer();
        const settings = document.getElementById('server-settings');
        const members = document.getElementById('server-members');
        const invite = document.getElementById('server-invite');
        const inviteFriend = document.getElementById('server-add-friend');
        const add = document.getElementById('channel-new');
        if (members) members.classList.toggle('hidden', !server);
        if (settings) {
            settings.classList.toggle('hidden', !server || !(
                perms.manage_server || perms.manage_roles || perms.manage_channels
                || perms.kick || perms.ban
            ));
        }
        if (invite) {
            invite.classList.toggle('hidden', !server || !perms.invite);
        }
        if (inviteFriend) inviteFriend.classList.toggle('hidden', !server || !perms.invite);
        if (add) {
            const manager = Boolean(perms.manage_channels);
            add.classList.toggle('hidden', !manager);
            add.disabled = !manager;
        }
    }

    // Вызывается из renderServers(): показать каналы активного сервера и, если
    // он сменился, подтянуть свежий список.
    function showServer(server) {
        if (!server) {
            cache.serverId = null;
            cache.channels = [];
            renderChannels();
            syncButtons();
            return;
        }
        if (cache.serverId !== server.id) {
            cache.serverId = server.id;
            cache.channels = [];
            channelsGen += 1; // ответы по старому серверу больше не нужны
        }
        renderChannels();
        loadChannels(server).catch(() => {});
    }

    // Вызывается из selectServer(): загрузить каналы и открыть первый
    // текстовый. Раньше в сайдбаре была одна кнопка «# general», и сервер с
    // четырьмя каналами выглядел как сервер с одним.
    async function openServer(server) {
        if (!server) return;
        cache.serverId = server.id;
        cache.channels = [];
        renderChannels();
        await loadChannels(server).catch(() => {});
        if (activeServerId !== server.id) return;
        const first = cache.channels.find((channel) => channel.kind !== 'voice');
        if (first) {
            openConversation(first.id, `# ${first.name}`, 'server');
        } else {
            // Сервер без текстовых каналов — законное состояние после удаления
            // последнего. Показываем пустую сцену, а не чужую беседу.
            openConversation(null, server.name, 'server');
        }
    }

    // ── Окно настроек сервера ────────────────────────────────

    const TABS = [
        ['members', 'Участники'],
        ['roles', 'Роли'],
        ['channels', 'Каналы'],
    ];

    async function open(tab = 'members') {
        const server = activeServer();
        if (!server) return;

        const body = node('div', 'console');
        const tabs = node('div', 'console-tabs');
        tabs.setAttribute('role', 'tablist');
        const pane = node('div', 'console-pane');
        pane.setAttribute('role', 'tabpanel');

        const available = server.permissions?.manage_server
            ? [['overview', 'Общие'], ...TABS] : TABS;
        const buttons = available.map(([id, label]) => {
            const button = node('button', 'console-tab', label);
            button.type = 'button';
            button.setAttribute('role', 'tab');
            button.onclick = () => select(id);
            return button;
        });
        tabs.append(...buttons);
        body.append(tabs, pane);

        let current = 'members';

        async function select(id) {
            current = id;
            buttons.forEach((button, index) => {
                const on = available[index][0] === id;
                button.classList.toggle('active', on);
                button.setAttribute('aria-selected', String(on));
            });
            await draw();
        }

        async function draw() {
            const content = node('div');
            content.append(statusLine('Загрузка…'));
            pane.replaceChildren(content);
            try {
                if (current === 'overview') drawOverview(content, server);
                else if (current === 'members') await drawMembers(content, server);
                else if (current === 'roles') await drawRoles(content, server);
                else await drawChannelsTab(content, server);
            } catch (error) {
                content.replaceChildren(statusLine(error.message, 'error'));
            }
        }

        BelkaUI.modal({
            title: `Сервер «${server.name}»`,
            body,
            actions: [{ label: 'Закрыть', value: null, kind: 'primary' }],
        });
        await select(available.some(([id]) => id === tab) ? tab : 'roles');
    }

    function drawOverview(pane, server) {
        const form = node('form', 'console-form');
        const label = node('label', 'ui-label', 'Название сервера');
        const input = node('input', 'ui-input');
        input.value = activeServer()?.name ?? server.name;
        input.minLength = 2;
        input.maxLength = 48;
        input.required = true;
        label.append(input);
        const save = node('button', 'ui-button primary', 'Сохранить название');
        const status = statusLine('');
        form.append(label, save, status);
        if (server.owner_id !== myId) {
            const leave = node('button', 'ui-button danger', 'Покинуть сервер');
            leave.type = 'button';
            leave.onclick = () => {
                BelkaUI.closeTop();
                if (typeof openServerLeaveModal === 'function') openServerLeaveModal(activeServer() || server);
            };
            form.append(leave);
        }
        if (server.owner_id === myId) {
            const remove = node('button', 'ui-button danger', 'Удалить сервер');
            remove.type = 'button';
            remove.onclick = async () => {
                if (!await BelkaUI.confirm(`Удалить «${server.name}» и его историю?`, { danger: true, okLabel: 'Удалить' })) return;
                const res = await api(`/servers/${server.id}`, 'DELETE');
                if (!res.ok) { status.textContent = await errorText(res); return; }
                BelkaUI.closeTop();
                await loadServers();
            };
            form.append(remove);
        }
        form.onsubmit = async (event) => {
            event.preventDefault();
            save.disabled = true;
            try {
                const res = await api(`/servers/${server.id}`, 'POST', { name: input.value.trim() });
                if (!res.ok) throw new Error(await errorText(res));
                await loadServers();
                status.textContent = 'Название сохранено';
            } catch (error) {
                status.textContent = error.message;
            } finally {
                save.disabled = false;
            }
        };
        pane.replaceChildren(form);
    }

    // ── Участники ────────────────────────────────────────────

    async function fetchMembers(server) {
        const res = await api(`/servers/${server.id}/members`);
        if (!res.ok) throw new Error(await errorText(res));
        return res.json();
    }

    async function fetchRoles(server) {
        const res = await api(`/servers/${server.id}/roles`);
        if (!res.ok) throw new Error(await errorText(res));
        return res.json();
    }

    function canGrant(perms, desired) {
        return PERMISSION_LIST.every(([key]) => !desired?.[key] || perms[key]);
    }

    async function drawMembers(pane, server) {
        const [members, roles] = await Promise.all([fetchMembers(server), fetchRoles(server)]);
        const perms = permissions();
        const mine = members.find((member) => member.user_id === myId);
        const myRank = mine?.rank ?? 0;
        const iAmOwner = mine?.rank === 1000;

        const list = node('ul', 'console-list');
        const status = statusLine('');

        for (const member of members) {
            const row = node('li', 'console-row');
            const who = node('div', 'member-who');
            const nick = BelkaDirectory.link(member.user_id, `${member.avatar_emoji} ${member.display_name || member.username}`, server.id, member.role_color);
            nick.classList.add('member-name');
            // Ник красим цветом роли — тем же, что и в сообщениях. Так
            // настройка перестаёт быть абстрактной: видно, кого как видно.
            if (member.role_color) nick.style.color = member.role_color;
            who.append(nick);
            if (member.role === 'banned') who.append(node('span', 'member-tag', 'заблокирован'));
            row.append(who);

            const actions = node('div', 'console-row-actions');

            // Роль выше своей менять нельзя, и роль владельца — тоже: сервер
            // откажет, и предлагать то, что заведомо упадёт, нечестно.
            const locked = member.role === 'owner' || (!iAmOwner && member.rank >= myRank);
            if (perms.manage_roles && !locked && member.user_id !== myId && member.role !== 'banned') {
                const select = document.createElement('select');
                select.className = 'role-select';
                select.setAttribute('aria-label', `Роль ${member.display_name || member.username}`);
                const none = document.createElement('option');
                none.value = '';
                none.textContent = 'Без роли';
                select.append(none);
                for (const role of roles) {
                    if (role.rank >= myRank || !canGrant(perms, role.permissions)) continue;
                    const option = document.createElement('option');
                    option.value = String(role.id);
                    option.textContent = role.name;
                    option.selected = member.role_id === role.id;
                    select.append(option);
                }
                select.onchange = async () => {
                    select.disabled = true;
                    try {
                        const res = await api(
                            `/servers/${server.id}/members/${member.user_id}/role`,
                            'POST',
                            { role_id: select.value ? Number(select.value) : null },
                        );
                        if (!res.ok) throw new Error(await errorText(res));
                        toast(`${member.display_name || member.username}: роль обновлена`);
                        await loadServers();
                        await drawMembers(pane, server);
                    } catch (error) {
                        status.textContent = error.message;
                        select.disabled = false;
                    }
                };
                actions.append(select);
            } else if (member.role_name) {
                actions.append(node('span', 'member-role', member.role_name));
            }

            const moderate = (action, label, kind) => {
                const button = node('button', 'mini' + (kind ? ' ' + kind : ''), label);
                button.type = 'button';
                button.onclick = async () => {
                    if (!(await BelkaUI.confirm(`${label}: ${member.display_name || member.username}?`, { danger: true }))) return;
                    button.disabled = true;
                    try {
                        const res = await api(
                            `/servers/${server.id}/members/${member.user_id}`,
                            'POST',
                            { action },
                        );
                        if (!res.ok) throw new Error(await errorText(res));
                        await loadServers();
                        await drawMembers(pane, server);
                    } catch (error) {
                        status.textContent = error.message;
                        button.disabled = false;
                    }
                };
                actions.append(button);
            };

            const self = member.user_id === myId;
            const canTouch = !self && (iAmOwner || member.rank < myRank);
            if (member.role === 'banned') {
                if (perms.ban && canTouch) moderate('unban', 'Разблокировать');
            } else if (member.role !== 'owner' && canTouch) {
                if (perms.kick) moderate('kick', 'Выгнать');
                if (perms.ban) moderate('ban', 'Блок');
            }

            row.append(actions);
            list.append(row);
        }

        pane.replaceChildren(list, status);
    }

    // ── Роли ─────────────────────────────────────────────────

    async function drawRoles(pane, server) {
        const [roles, members] = await Promise.all([fetchRoles(server), fetchMembers(server)]);
        const perms = permissions();
        const myRank = members.find((member) => member.user_id === myId)?.rank ?? 0;
        const canEdit = Boolean(perms.manage_roles && myRank > 0);

        const list = node('ul', 'console-list');
        const status = statusLine('');

        for (const role of roles) {
            const owner = role.rank >= 1000;
            const row = node('li', 'console-row role-row');

            const line = node('div', 'member-who');
            line.append(colorDot(role.color), node('span', 'member-name', role.name));
            if (owner) line.append(node('span', 'member-tag', 'владелец'));
            const granted = PERMISSION_LIST
                .filter(([key]) => role.permissions?.[key])
                .map(([, title]) => (typeof BelkaI18n !== 'undefined' ? BelkaI18n.t(title) : title).toLowerCase());
            line.append(node('span', 'role-perms', granted.length ? granted.join(' · ') : (typeof BelkaI18n !== 'undefined' ? BelkaI18n.t('без прав') : 'без прав')));
            row.append(line);

            const actions = node('div', 'console-row-actions');
            if (canEdit && !owner && role.rank < myRank) {
                const edit = node('button', 'mini', 'Изменить');
                edit.type = 'button';
                edit.onclick = () => editRole(server, role, () => drawRoles(pane, server));
                const remove = node('button', 'mini danger', 'Удалить');
                remove.type = 'button';
                remove.onclick = async () => {
                    if (!(await BelkaUI.confirm(`Удалить роль «${role.name}»? Люди с этой ролью останутся на сервере без неё.`, { danger: true }))) return;
                    try {
                        const res = await api(`/servers/${server.id}/roles/${role.id}`, 'DELETE');
                        if (!res.ok) throw new Error(await errorText(res));
                        await drawRoles(pane, server);
                    } catch (error) {
                        status.textContent = error.message;
                    }
                };
                actions.append(edit, remove);
            }
            row.append(actions);
            list.append(row);
        }

        const footer = node('div', 'console-footer');
        if (canEdit) {
            const add = node('button', 'secondary', '+ Новая роль');
            add.type = 'button';
            add.onclick = () => editRole(server, null, () => drawRoles(pane, server));
            footer.append(add);
        } else {
            footer.append(node('p', 'console-hint', 'Права ролей может менять только тот, у кого есть «Управлять ролями».'));
        }

        pane.replaceChildren(list, footer, status);
    }

    // Редактор роли. Один и тот же для создания и правки: у сервера это
    // update_role с частичным набором полей, и разница только в методе.
    function editRole(server, role, done) {
        const form = document.createElement('form');
        form.className = 'role-form';

        const nameField = node('div', 'console-field');
        const nameLabel = node('label', 'ui-label', 'Название');
        const nameInput = document.createElement('input');
        nameInput.className = 'ui-input';
        nameInput.name = 'name';
        nameInput.maxLength = 32;
        nameInput.required = true;
        nameInput.value = role?.name || '';
        nameInput.placeholder = 'Например, «Модератор»';
        nameLabel.append(nameInput);
        nameField.append(nameLabel);

        // Цвет: input[type=color] не умеет «без цвета», поэтому рядом поле
        // текстом. Пустая строка = роли без цвета, это допустимо на сервере.
        const colorField = node('div', 'console-field');
        const colorLabel = node('label', 'ui-label', 'Цвет');
        const colorRow = node('div', 'color-row');
        const colorInput = document.createElement('input');
        colorInput.type = 'color';
        colorInput.value = /^#[0-9a-f]{6}$/i.test(role?.color || '') ? role.color : '#99aab5';
        const colorText = document.createElement('input');
        colorText.className = 'ui-input';
        colorText.name = 'color';
        colorText.maxLength = 7;
        colorText.placeholder = '#99aab5 или пусто';
        colorText.value = role?.color || '';
        colorInput.oninput = () => { colorText.value = colorInput.value; };
        colorText.oninput = () => {
            if (/^#[0-9a-f]{6}$/i.test(colorText.value)) colorInput.value = colorText.value;
        };
        colorRow.append(colorInput, colorText);
        colorLabel.append(colorRow);
        colorField.append(colorLabel);

        const rankField = node('div', 'console-field');
        const rankLabel = node('label', 'ui-label', 'Ранг (чем больше, тем выше роль)');
        const rankInput = document.createElement('input');
        rankInput.className = 'ui-input';
        rankInput.type = 'number';
        rankInput.min = '0';
        rankInput.max = '99';
        rankInput.value = String(role?.rank ?? 1);
        rankLabel.append(rankInput);
        rankField.append(rankLabel);

        const permsBox = node('fieldset', 'permission-box');
        permsBox.append(node('legend', 'ui-label', 'Права'));
        const boxes = new Map();
        for (const [key, title, hint] of PERMISSION_LIST) {
            const line = node('label', 'permission');
            const box = document.createElement('input');
            box.type = 'checkbox';
            box.checked = Boolean(role?.permissions?.[key]);
            boxes.set(key, box);
            const text = node('span', 'permission-text');
            text.append(node('strong', '', title), node('small', '', hint));
            line.append(box, text);
            permsBox.append(line);
        }

        form.append(nameField, colorField, rankField, permsBox);

        BelkaUI.modal({
            title: role ? `Роль «${role.name}»` : 'Новая роль',
            body: form,
            actions: [
                { label: 'Отмена', value: null },
                { label: 'Сохранить', value: 'save', kind: 'primary' },
            ],
        }).then(async (value) => {
            if (value !== 'save') return;
            const name = nameInput.value.trim();
            if (!name) {
                toast('У роли должно быть название', 'error');
                return;
            }
            const body = {
                name,
                color: colorText.value.trim(),
                rank: Number(rankInput.value) || 0,
                permissions: Object.fromEntries([...boxes].map(([key, box]) => [key, box.checked])),
            };
            try {
                const res = role
                    ? await api(`/servers/${server.id}/roles/${role.id}`, 'POST', body)
                    : await api(`/servers/${server.id}/roles`, 'POST', body);
                if (!res.ok) throw new Error(await errorText(res));
                toast(role ? 'Роль обновлена' : 'Роль создана');
                done();
            } catch (error) {
                // Окно уже закрыто, поэтому причина — тостом: держать модалку
                // открытой ради одной ошибки значит потерять введённое.
                toast(error.message, 'error');
            }
        });
    }

    // ── Каналы: вкладка настроек ─────────────────────────────

    async function drawChannelsTab(pane, server) {
        await loadChannels(server);
        const perms = permissions();
        const canEdit = Boolean(perms.manage_channels);
        const channels = cache.channels;

        const list = node('ul', 'console-list');
        const status = statusLine('');
        const counts = {
            text: channels.filter((channel) => channel.kind !== 'voice').length,
            voice: channels.filter((channel) => channel.kind === 'voice').length,
        };

        for (const channel of channels) {
            const voice = channel.kind === 'voice';
            const row = node('li', 'console-row');
            const line = node('div', 'member-who');
            line.append(
                node('span', 'channel-icon', voice ? '🔈' : '#'),
                node('span', 'member-name', channel.name),
                node('span', 'member-tag', voice ? 'голосовой' : 'текстовый'),
            );
            row.append(line);
            if (canEdit) {
                const actions = node('div', 'console-row-actions');
                const remove = node('button', 'mini danger', 'Удалить');
                remove.type = 'button';
                remove.onclick = async () => {
                    if (!(await BelkaUI.confirm(
                        `Удалить канал «${channel.name}»? Переписка в нём удалится вместе с каналом.`,
                        { danger: true },
                    ))) return;
                    try {
                        const res = await api(`/servers/${server.id}/channels/${channel.id}`, 'DELETE');
                        if (!res.ok) throw new Error(await errorText(res));
                        await loadChannels(server);
                        await drawChannelsTab(pane, server);
                    } catch (error) {
                        status.textContent = error.message;
                    }
                };
                actions.append(remove);
                row.append(actions);
            }
            list.append(row);
        }

        const footer = node('div', 'console-footer');
        footer.append(node(
            'p',
            'console-hint',
            `Текстовых ${counts.text} из ${chanLimits().text}, голосовых ${counts.voice} из ${chanLimits().voice}.`,
        ));

        if (canEdit) {
            const form = document.createElement('form');
            form.className = 'channel-form';
            const nameInput = document.createElement('input');
            nameInput.className = 'ui-input';
            nameInput.placeholder = 'Название канала';
            nameInput.maxLength = 32;
            const kindSelect = document.createElement('select');
            kindSelect.className = 'role-select';
            for (const [value, label] of [['text', 'Текстовый'], ['voice', 'Голосовой']]) {
                const option = document.createElement('option');
                option.value = value;
                option.textContent = label;
                kindSelect.append(option);
            }
            const add = node('button', 'secondary', 'Создать');
            add.type = 'submit';

            form.onsubmit = async (event) => {
                event.preventDefault();
                const name = nameInput.value.trim();
                if (!name) return;
                add.disabled = true;
                try {
                    const res = await api(`/servers/${server.id}/channels`, 'POST', {
                        name,
                        kind: kindSelect.value,
                    });
                    if (!res.ok) throw new Error(await errorText(res));
                    await loadChannels(server);
                    await drawChannelsTab(pane, server);
                } catch (error) {
                    status.textContent = error.message;
                    add.disabled = false;
                }
            };
            form.append(nameInput, kindSelect, add);
            footer.append(form);
        }

        pane.replaceChildren(list, footer, status);
    }

    // Быстрое создание канала из сайдбара: то же окно, но без списка —
    // человек, который просто хочет канал, не должен искать настройки.
    async function quickAddChannel() {
        const server = activeServer();
        if (!server) return;
        const name = await BelkaUI.prompt({
            title: 'Новый канал',
            label: 'Название (голосовой канал добавится отдельной кнопкой в настройках)',
            maxlength: 32,
        });
        if (name === null) return;
        const trimmed = name.trim();
        if (!trimmed) return;
        try {
            const res = await api(`/servers/${server.id}/channels`, 'POST', { name: trimmed, kind: 'text' });
            if (!res.ok) throw new Error(await errorText(res));
            await loadChannels(server);
        } catch (error) {
            toast(error.message, 'error');
        }
    }

    // Пришло событие по WebSocket: список каналов устарел. Перезагружаем
    // только если это про наш сервер — иначе тратим запрос впустую.
    function onEvent(event) {
        const data = event?.data || {};
        if (data.server_id !== undefined && data.server_id !== activeServerId) return;
        const server = activeServer();
        if (!server) return;
        if (event.type === 'voice_presence') {
            const channel = cache.channels.find((item) => item.id === data.conversation_id);
            if (channel) {
                channel.voice_members = data.members;
                renderChannels();
            }
            return;
        }
        if (event.type === 'channel_created' || event.type === 'channel_deleted') {
            loadChannels(server).catch(() => {});
        } else if (event.type === 'member_role_changed') {
            // Роль поменяли — мог поменяться цвет в сообщениях и наши права.
            loadServers().catch(() => {});
        }
    }

    function joinBroadcastChannel(id) {
        const channel = cache.channels.find((item) => item.id === id && item.kind === 'voice');
        if (channel) return toggleVoice(channel);
    }

    return { showServer, openServer, renderChannels, syncButtons, open, quickAddChannel, onEvent, joinBroadcastChannel };
})();
