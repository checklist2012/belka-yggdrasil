'use strict';

const BelkaDirectory = (() => {
    let active = null;
    let request = 0;
    let members = [];
    let expanded = (() => {
        try { const saved = localStorage.getItem('belka:roster-expanded'); if (saved !== null) return saved === '1'; } catch (_) {}
        return !window.matchMedia?.('(max-width: 860px)').matches;
    })();

    function status(online) {
        const value = typeof online === 'string' ? online : (online ? 'online' : 'offline');
        const isOnline = value === 'online' || value === 'dnd';
        const node = document.createElement('span');
        node.className = `presence-dot${isOnline ? ' online' : ''}${value === 'dnd' ? ' dnd' : ''}`;
        node.title = value === 'dnd' ? 'Не беспокоить' : (isOnline ? 'Онлайн' : 'Офлайн');
        node.setAttribute('role', 'img');
        node.setAttribute('aria-label', node.title);
        return node;
    }

    function link(user, name, server = activeServerId, color = null) {
        const button = document.createElement('button');
        button.type = 'button';
        button.className = 'profile-link';
        button.textContent = name;
        if (color && /^#[\da-f]{6}$/i.test(color)) button.style.color = color;
        button.onclick = (event) => {
            event.stopPropagation();
            openProfile(user, server, button);
        };
        return button;
    }

    // Всплывающий профиль в духе Discord: отдельный слой без затемнения
    // и без блюра основного интерфейса. Клик мимо окна (или Escape)
    // закрывает его; второй клик по тому же нику — тоже.
    let profilePopover = null;
    let profileAnchor = null;
    let profileUser = null;
    let profileRequest = 0;

    function closeProfile() {
        profileRequest += 1;
        profilePopover?.remove();
        profilePopover = null;
        profileAnchor?.removeAttribute('aria-expanded');
        profileAnchor = null;
        profileUser = null;
    }

    function positionProfile() {
        if (!profilePopover) return;
        if (profileAnchor && !profileAnchor.isConnected) { closeProfile(); return; }
        const width = profilePopover.offsetWidth;
        const height = profilePopover.offsetHeight;
        let left = 12;
        let top = 12;
        if (profileAnchor) {
            const rect = profileAnchor.getBoundingClientRect();
            left = rect.left;
            top = rect.bottom + 8;
            if (top + height > window.innerHeight - 12) top = Math.max(12, rect.top - height - 8);
        }
        left = Math.min(Math.max(12, left), Math.max(12, window.innerWidth - width - 12));
        top = Math.min(Math.max(12, top), Math.max(12, window.innerHeight - height - 12));
        profilePopover.style.left = `${left}px`;
        profilePopover.style.top = `${top}px`;
    }

    function bindProfileDismiss() {
        document.addEventListener('pointerdown', (event) => {
            if (!profilePopover) return;
            if (profilePopover.contains(event.target) || profileAnchor?.contains(event.target)) return;
            if (document.querySelector('.ui-layer:not([hidden])')) return;
            closeProfile();
        }, true);
        document.addEventListener('keydown', (event) => {
            if (event.key === 'Escape' && profilePopover
                && !document.querySelector('.ui-layer:not([hidden])')) closeProfile();
        });
        window.addEventListener('resize', positionProfile);
        document.addEventListener('scroll', positionProfile, true);
    }
    bindProfileDismiss();

    async function openProfile(user, server, anchor = null) {
        if (profilePopover && profileUser === user) { closeProfile(); return; }
        closeProfile();
        const requestId = ++profileRequest;
        profileUser = user;
        profileAnchor = anchor?.isConnected ? anchor : null;
        const view = document.createElement('section');
        view.className = 'profile-popover';
        view.setAttribute('role', 'dialog');
        view.setAttribute('aria-label', 'Профиль пользователя');
        view.innerHTML = '<p class="profile-loading">Загрузка…</p>';
        document.body.append(view);
        profilePopover = view;
        profileAnchor?.setAttribute('aria-expanded', 'true');
        positionProfile();
        try {
            const res = await api(`/users/${user}/profile${server ? `?server=${server}` : ''}`);
            if (!res.ok) throw new Error(await errorText(res));
            const profile = await res.json();
            if (requestId !== profileRequest || !view.isConnected) return;

            const head = document.createElement('div');
            head.className = 'profile-popover-head';
            const avatar = document.createElement('span');
            avatar.className = 'profile-avatar';
            avatar.textContent = profile.avatar_emoji || '👤';
            const titles = document.createElement('div');
            titles.className = 'profile-titles';
            const name = document.createElement('h3');
            name.textContent = profile.display_name || profile.username;
            const id = document.createElement('span');
            id.className = 'profile-id';
            id.textContent = profile.account_no ? `#${profile.account_no}` : '';
            titles.append(name, id);
            head.append(avatar, titles);

            const badges = document.createElement('div');
            badges.className = 'profile-badges';
            const renderBadges = () => {
                const pills = BelkaUI.profileBadges(profile.badge, profile.is_admin);
                badges.replaceChildren(...pills);
                badges.hidden = pills.length === 0;
            };
            renderBadges();

            const field = (label, text) => {
                const block = document.createElement('div');
                block.className = 'profile-field';
                const key = document.createElement('h4');
                key.className = 'section-title profile-field-title';
                key.textContent = label;
                const value = document.createElement('p');
                value.className = 'profile-field-value';
                value.textContent = text;
                block.append(key, value);
                view.append(block);
                return value;
            };
            view.replaceChildren(head, badges);
            field('О себе', profile.bio || 'Пока ничего');
            if (profile.role) {
                const role = field('Роль на сервере', profile.role.name);
                if (/^#[\da-f]{6}$/i.test(profile.role.color)) role.style.color = profile.role.color;
            }
            field('Общие серверы', profile.shared_servers.map(({ name }) => name).join(', ') || 'Нет');
            field('Дата регистрации', new Date(profile.created_at * 1000).toLocaleDateString('ru-RU'));
            let artistLink = null;
            if (profile.badge_url && /^https?:\/\//i.test(profile.badge_url)) {
                artistLink = document.createElement('a');
                artistLink.className = 'ui-button profile-artist-link';
                artistLink.href = profile.badge_url;
                artistLink.textContent = 'Ссылка артиста';
                artistLink.target = '_blank';
                artistLink.rel = 'noopener noreferrer nofollow';
                view.append(artistLink);
            }
            if (user !== myId) {
                const dm = document.createElement('button');
                dm.type = 'button';
                dm.className = 'ui-button primary';
                dm.textContent = 'Написать';
                dm.onclick = () => { closeProfile(); startDm(profile.username); };
                view.append(dm);
            }
            if (profile.viewer_is_admin) {
                const admin = document.createElement('div');
                admin.className = 'profile-admin';
                const heading = document.createElement('strong');
                heading.textContent = 'Администрирование';
                admin.append(heading);
                const badges = (profile.badge || '').split('+').filter(Boolean);
                for (const [kind, label] of [['artist', 'Снять значок артиста'], ['sponsor', 'Снять значок спонсора'], ['tester', 'Снять значок тестера']]) {
                    if (!badges.includes(kind)) continue;
                    const button = document.createElement('button');
                    button.type = 'button';
                    button.className = 'ui-button danger';
                    button.textContent = label;
                    button.onclick = async () => {
                        if (!await BelkaUI.confirm(`Снять значок у ${profile.username}?`, { danger: true, okLabel: 'Снять' })) return;
                        button.disabled = true;
                        try {
                            const res = await api(`/admin/users/${user}/badge`, 'POST', { kind });
                            if (!res.ok) throw new Error(await errorText(res));
                            const data = await res.json().catch(() => ({}));
                            profile.badge = data.badge ?? null;
                            if (kind === 'artist') {
                                profile.badge_url = '';
                                artistLink?.remove();
                                artistLink = null;
                            }
                            button.remove();
                            renderBadges();
                            positionProfile();
                            if (user === myId) window.loadProfile?.();
                            toast(BelkaI18n.t(kind === 'artist' ? 'Значок артиста снят' : kind === 'sponsor' ? 'Значок спонсора снят' : 'Значок тестера снят'));
                        } catch (error) {
                            button.disabled = false;
                            toast(error.message, 'error');
                        }
                    };
                    admin.append(button);
                }
                if (!badges.includes('tester')) {
                    const grantTester = document.createElement('button');
                    grantTester.type = 'button';
                    grantTester.className = 'ui-button';
                    grantTester.textContent = BelkaI18n.t('Выдать значок тестера');
                    grantTester.onclick = async () => {
                        grantTester.disabled = true;
                        try {
                            const res = await api(`/admin/users/${user}/badge/grant`, 'POST', { kind: 'tester' });
                            if (!res.ok) throw new Error(await errorText(res));
                            const data = await res.json().catch(() => ({}));
                            profile.badge = data.badge ?? 'tester';
                            renderBadges();
                            positionProfile();
                            toast(BelkaI18n.t('Значок тестера выдан'));
                            if (user === myId) window.loadProfile?.();
                        } catch (error) {
                            grantTester.disabled = false;
                            toast(error.message, 'error');
                        }
                    };
                    admin.append(grantTester);
                }
                if (!profile.is_admin && user !== myId) {
                    const grant = document.createElement('button');
                    grant.type = 'button';
                    grant.className = 'ui-button danger';
                    grant.textContent = 'Сделать администратором';
                    grant.onclick = async () => {
                        const typed = await BelkaUI.prompt({
                            title: 'Сделать администратором',
                            label: `Напиши ДА_СДЕЛАТЬ_АДМИНИСТРАТОРОМ, чтобы выдать админку пользователю ${profile.username}`,
                            maxlength: 64,
                        });
                        if (typed?.trim() !== 'ДА_СДЕЛАТЬ_АДМИНИСТРАТОРОМ') return;
                        grant.disabled = true;
                        try {
                            const res = await api(`/admin/users/${user}/grant-admin`, 'POST', { confirm: typed.trim() });
                            if (!res.ok) throw new Error(await errorText(res));
                            profile.is_admin = true;
                            grant.remove();
                            renderBadges();
                            positionProfile();
                            toast(`${profile.username} теперь администратор`);
                        } catch (error) {
                            grant.disabled = false;
                            toast(error.message, 'error');
                        }
                    };
                    admin.append(grant);
                    const button = document.createElement('button');
                    button.type = 'button';
                    button.className = 'ui-button danger';
                    button.textContent = 'Удалить аккаунт';
                    button.onclick = async () => {
                        const typed = await BelkaUI.prompt({
                            title: 'Удалить аккаунт',
                            label: `Введи никнейм ${profile.username} для подтверждения`,
                            maxlength: 32,
                        });
                        if (typed?.trim() !== profile.username) return;
                        if (!await BelkaUI.confirm(`Удалить аккаунт ${profile.username} безвозвратно?`, { danger: true, okLabel: 'Удалить' })) return;
                        button.disabled = true;
                        try {
                            const res = await api(`/admin/users/${user}`, 'DELETE');
                            if (!res.ok) throw new Error(await errorText(res));
                            closeProfile();
                            toast('Аккаунт удалён');
                            window.loadConversations?.();
                            window.loadFriends?.();
                            window.loadRequests?.();
                            window.loadServers?.().catch(() => {});
                            refresh();
                        } catch (error) {
                            button.disabled = false;
                            toast(error.message, 'error');
                        }
                    };
                    admin.append(button);
                }
                view.append(admin);
            }
            if (user === myId) {
                const selfDelete = document.createElement('button');
                selfDelete.type = 'button';
                selfDelete.className = 'ui-button danger';
                selfDelete.textContent = BelkaI18n.t('Удалить мой аккаунт');
                selfDelete.onclick = async () => {
                    const password = await BelkaUI.prompt({ title: BelkaI18n.t('Удалить мой аккаунт'), label: BelkaI18n.t('Пароль аккаунта'), maxlength: 128 });
                    if (!password) return;
                    if (!await BelkaUI.confirm(BelkaI18n.t('Удалить аккаунт и все данные на сервере безвозвратно?'), { danger: true, okLabel: BelkaI18n.t('Удалить') })) return;
                    const send = async (totp) => {
                        selfDelete.disabled = true;
                        try {
                            const body = { password };
                            if (totp) body.totp_code = totp;
                            const res = await api('/me', 'DELETE', body);
                            if (!res.ok) {
                                const text = await errorText(res);
                                if (/TOTP/i.test(text)) {
                                    selfDelete.disabled = false;
                                    const code = await BelkaUI.prompt({ title: 'TOTP', label: BelkaI18n.t('Код TOTP') });
                                    if (code) await send(code);
                                    return;
                                }
                                throw new Error(text);
                            }
                            closeProfile();
                            location.reload();
                        } catch (error) {
                            selfDelete.disabled = false;
                            toast(error.message, 'error');
                        }
                    };
                    await send(null);
                };
                view.append(selfDelete);
            }
            positionProfile();
        } catch (error) {
            view.textContent = error.message;
        }
    }

    function draw() {
        const list = $('#server-roster-list');
        const rows = [...members].sort((a, b) => Number(b.online) - Number(a.online) || b.rank - a.rank);
        list.replaceChildren(...rows.map((member) => {
            const row = document.createElement('div');
            row.className = 'server-roster-person';
            const button = link(member.user_id, `${member.avatar_emoji} ${member.display_name || member.username}`, active, member.role_color);
            row.append(status(member.online && member.presence_status === 'dnd' ? 'dnd' : member.online), button);
            return row;
        }));
        $('#server-roster-title').textContent = `Участники · ${members.filter((user) => user.online).length} онлайн`;
    }

    // Статус в панели «Участники»: обновляем без запроса к серверу,
    // чтобы смена presence отображалась сразу.
    function serverPresence(user, online, status) {
        const member = members.find((item) => item.user_id === user);
        if (!member) return;
        member.online = online;
        member.presence_status = status;
        draw();
    }

    async function refresh() {
        const server = activeServerId;
        const serial = ++request;
        active = server;
        if (server === null || !expanded) return;
        try {
            const res = await api(`/servers/${server}/members`);
            if (!res.ok) return;
            const rows = await res.json();
            if (serial !== request || server !== activeServerId) return;
            members = rows.filter((member) => member.role !== 'banned');
            draw();
        } catch (_) { /* reconnect will request a fresh snapshot */ }
    }

    function sync() {
        const server = activeServerId !== null && activeConversationKind === 'server' && voiceChannelView === null;
        $('#btn-server-roster').classList.toggle('hidden', !server);
        $('#btn-server-roster').setAttribute('aria-expanded', String(server && expanded));
        $('#server-roster').classList.toggle('hidden', !server || !expanded);
        if (active !== activeServerId) {
            members = [];
            draw();
            refresh();
        }
    }

    function toggle() {
        expanded = !expanded;
        try { localStorage.setItem('belka:roster-expanded', expanded ? '1' : '0'); } catch (_) {}
        sync();
        if (expanded) refresh();
    }

    function presence(user, online, presenceStatus = null) {
        const visibleStatus = online ? (presenceStatus || 'online') : 'offline';
        const member = members.find((item) => item.user_id === user);
        if (member) {
            member.presence_status = visibleStatus;
            member.online = online;
            draw();
        }
        const dot = document.querySelector(`#friend-list [data-friend="${user}"] .presence-dot`);
        dot?.replaceWith(status(visibleStatus));
    }

    function bind() {
        $('#btn-server-roster').onclick = toggle;
        $('#server-roster-close').onclick = toggle;
    }

    return { bind, sync, refresh, link, openProfile, status, presence, serverPresence };
})();
