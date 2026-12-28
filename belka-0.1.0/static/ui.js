// ============================================================
// Belka UI: внутренние окна, уведомления и значки
// ============================================================
// Раньше интерфейс звал prompt/alert/confirm, и браузер рисовал системные
// модалки поверх страницы: они ломают стиль, блокируют поток и на телефоне
// выглядят как ошибка сайта. Здесь та же тройка, но своими средствами.
//
// Окна живут в стеке. Раньше был счётчик openCount, и любой путь, который
// закрывал окно в обход промиса (например, список серверов), оставлял счётчик
// больше нуля: слой с backdrop-filter оставался поверх страницы, и весь
// интерфейс становился размытым и некликабельным. Теперь состояние слоя
// выводится из длины стека, а закрытие всегда разрешает промис — «застрять»
// физически нечему.

const BelkaUI = (() => {
    let layer = null;
    const stack = [];

    function ensureLayer() {
        if (layer && layer.isConnected) return layer;
        layer = document.createElement('div');
        layer.className = 'ui-layer';
        layer.hidden = true;
        layer.addEventListener('pointerdown', (event) => {
            // Клик мимо окна закрывает только верхнее.
            if (event.target === layer) closeTop(null);
        });
        document.body.appendChild(layer);
        return layer;
    }

    // Единственное место, которое решает, виден ли слой.
    function sync() {
        const node = ensureLayer();
        const open = stack.length > 0;
        // Плавающая кнопка «Вернуться в звонок» перекрывала пункты меню
        // сообщения (в частности отзыв голосового) — прячем её под модалкой.
        document.body.classList.toggle('ui-modal-open', open);
        node.hidden = !open;
        document.body.classList.toggle('ui-blocked', open);
        if (!open) node.replaceChildren();
        // Показываем только верхнее окно, остальные держим скрытыми.
        for (let i = 0; i < stack.length; i += 1) {
            stack[i].dialog.hidden = i !== stack.length - 1;
        }
    }

    function closeTop(value) {
        const entry = stack[stack.length - 1];
        if (entry) entry.finish(value);
    }

    // Закрыть всё разом. Нужно тем местам, которые раньше прятали слой руками.
    function closeAll(value = null) {
        while (stack.length) closeTop(value);
    }

    document.addEventListener('keydown', (event) => {
        if (event.key !== 'Escape' || !stack.length) return;
        const top = stack[stack.length - 1];
        if (!top.dismissable) return;
        event.preventDefault();
        top.finish(null);
    });

    // Одно окно: заголовок, содержимое и действия. Возвращает промис,
    // который резолвится значением нажатой кнопки.
    function modal({ title = '', body = '', actions = [], dismissable = true, focusInput = true, dialogClass = '' }) {
        const root = ensureLayer();
        root.hidden = false;

        const dialog = document.createElement('div');
        dialog.className = 'ui-dialog';
        if (dialogClass) dialog.classList.add(...dialogClass.split(/\s+/).filter(Boolean));
        dialog.setAttribute('role', 'dialog');
        dialog.setAttribute('aria-modal', 'true');
        if (title) dialog.setAttribute('aria-label', title);

        if (title) {
            const heading = document.createElement('h2');
            heading.className = 'ui-title';
            heading.textContent = title;
            dialog.appendChild(heading);
        }

        const content = document.createElement('div');
        content.className = 'ui-body';
        if (typeof body === 'string') content.innerHTML = body;
        else content.appendChild(body);
        dialog.appendChild(content);

        const row = document.createElement('div');
        row.className = 'ui-actions';
        dialog.appendChild(row);

        return new Promise((resolve) => {
            let settled = false;
            const entry = {
                dialog,
                dismissable,
                finish(value) {
                    if (settled) return;
                    settled = true;
                    const index = stack.indexOf(entry);
                    if (index >= 0) stack.splice(index, 1);
                    dialog.remove();
                    sync();
                    resolve(value);
                },
            };

            for (const action of actions) {
                const button = document.createElement('button');
                button.type = 'button';
                button.className = 'ui-button' + (action.kind ? ' ' + action.kind : '');
                button.textContent = action.label;
                button.onclick = () => entry.finish(action.value);
                row.appendChild(button);
            }

            stack.push(entry);
            root.appendChild(dialog);
            sync();

            const input = focusInput ? dialog.querySelector('input, textarea') : null;
            const focusable = input || dialog.querySelector('.ui-button.primary') || dialog.querySelector('.ui-button');
            if (!focusInput) {
                dialog.tabIndex = -1;
                dialog.focus({ preventScroll: true });
            } else if (focusable) focusable.focus();
            input?.select?.();
        });
    }

    function alert(message, { title = 'Belka' } = {}) {
        return modal({
            title,
            body: `<p class="ui-text">${escapeText(message)}</p>`,
            actions: [{ label: 'Понятно', value: true, kind: 'primary' }],
        });
    }

    function confirm(message, { title = 'Подтверждение', danger = false, okLabel = 'Да' } = {}) {
        return modal({
            title,
            body: `<p class="ui-text">${escapeText(message)}</p>`,
            actions: [
                { label: 'Отмена', value: false },
                { label: okLabel, value: true, kind: danger ? 'danger' : 'primary' },
            ],
        }).then((value) => value === true);
    }

    // Ввод строки. Возвращаем null при отмене, чтобы вызывающий код мог
    // отличить «отменили» от «ввели пустое».
    function prompt({
        title = 'Belka', label = '', value = '', placeholder = '',
        multiline = false, maxlength = 0, inputType = 'text',
    } = {}) {
        const wrapper = document.createElement('div');
        wrapper.className = 'ui-field';
        if (label) {
            const caption = document.createElement('label');
            caption.className = 'ui-label';
            caption.textContent = label;
            wrapper.appendChild(caption);
        }
        const input = document.createElement(multiline ? 'textarea' : 'input');
        if (!multiline) {
            input.type = inputType;
            if (inputType === 'password') input.autocomplete = 'current-password';
        }
        input.className = 'ui-input';
        input.value = value;
        input.placeholder = placeholder;
        if (maxlength) input.maxLength = maxlength;
        wrapper.appendChild(input);

        const counter = document.createElement('span');
        counter.className = 'ui-counter';
        wrapper.appendChild(counter);
        const syncCounter = () => {
            const length = [...input.value].length;
            counter.textContent = maxlength ? `${length} / ${maxlength}` : '';
            counter.classList.toggle('over', Boolean(maxlength) && length > maxlength);
        };
        input.addEventListener('input', syncCounter);
        syncCounter();

        return modal({
            title,
            body: wrapper,
            actions: [
                { label: 'Отмена', value: null },
                { label: 'Готово', value: '__submit__', kind: 'primary' },
            ],
        }).then((result) => {
            if (result !== '__submit__') return null;
            return input.value;
        });
    }

    function escapeText(text) {
        return String(text ?? '').replace(/[&<>"']/g, (symbol) => ({
            '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;',
        })[symbol]);
    }

    // ── Значки профиля ──────────────────────────────────────────
    // У ника значков больше нет: ни эмодзи, ни свечения, ни градиента.
    // Виды наград показываются только отдельными плашками внутри
    // всплывающего профиля пользователя (см. .profile-badge).
    const BADGES = {
        artist: { icon: '🎵', label: 'Артист' },
        sponsor: { icon: '💱', label: 'Спонсор' },
        admin: { icon: '🛡️', label: 'Администратор' },
        tester: { icon: '🧪', label: 'Тестер' },
    };

    function badgeKinds(kinds) {
        return (kinds || '').split('+').filter(Boolean);
    }

    function profileBadges(badge, isAdmin = false) {
        const kinds = badgeKinds(badge);
        if (isAdmin && !kinds.includes('admin')) kinds.push('admin');
        return kinds.filter((kind) => BADGES[kind]).map((kind) => {
            const pill = document.createElement('span');
            pill.className = `profile-badge profile-badge-${kind}`;
            const label = document.createElement('span');
            label.textContent = BADGES[kind].label;
            pill.append(document.createTextNode(BADGES[kind].icon + ' '), label);
            return pill;
        });
    }

    return { modal, alert, confirm, prompt, profileBadges, escapeText, closeAll, closeTop };
})();
