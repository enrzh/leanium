// Filter and edit in place. Never put the search query in a URL or markup.
(() => {
    const byId = id => document.getElementById(id);
    const filter = byId('filter');
    const buttons = document.querySelectorAll('nav button');
    const headings = document.querySelectorAll('.group');
    let shown = 'all';
    const sections = Array.from(document.querySelectorAll('section'), node => ({
        node,
        group: node.getAttribute('data-category'),
        controls: Array.from(node.querySelectorAll('input, select, button, textarea')).filter(c => !c.disabled),
        visible: true,
        text: (node.getAttribute('data-keywords') + ' ' + node.textContent).toLowerCase()
    }));

    function show(group) {
        const query = filter.value.trim().toLowerCase();
        const there = new Set();
        shown = group;
        for (const section of sections) {
            const match = (group === 'all' || group === section.group) && section.text.includes(query);
            if (section.visible !== match) {
                section.visible = match;
                for (const control of section.controls) {
                    if (!match && (control.name === 'forget-translations' || control.name === 'clear-passwords')) {
                        control.checked = false;
                    }
                    control.disabled = !match;
                }
            }
            section.node.style.display = match ? 'block' : 'none';
            if (match) there.add(section.group);
        }
        for (const button of buttons) {
            const active = !query && button.getAttribute('data-group') === group;
            button.className = active ? 'selected' : '';
            button.setAttribute('aria-pressed', String(active));
        }
        // With one part alone its name is in the list beside it already.
        for (const heading of headings) {
            heading.style.display = group === 'all' && there.has(heading.getAttribute('data-heading')) ? 'block' : 'none';
        }
        byId('empty').style.display = there.size > 0 ? 'none' : 'block';
        byId('clear').style.display = filter.value ? 'inline-block' : 'none';
    }

    function clear() {
        filter.value = '';
        show('all');
        filter.focus();
    }
    filter.addEventListener('input', () => {
        show('all');
        window.scrollTo(0, 0);
    });
    filter.addEventListener('keydown', event => {
        if (event.key === 'Escape' && filter.value) {
            event.preventDefault();
            clear();
        }
    });
    byId('clear').addEventListener('click', clear);
    for (const button of buttons) {
        button.addEventListener('click', () => {
            filter.value = '';
            show(button.getAttribute('data-group'));
            window.scrollTo(0, 0);
        });
    }
    // What a button does makes the page anew. It comes back at the part where the user is.
    function keepPlace(form) {
        if (shown === 'all' || form.elements.section || form.id === 'preferences' || form.id === 'edit' || form.querySelector('[name=default-browser]')) return;
        const place = document.createElement('input');
        place.type = 'hidden';
        place.name = 'section';
        place.value = shown;
        form.appendChild(place);
    }
    document.addEventListener('submit', event => keepPlace(event.target), true);
    byId('forget').addEventListener('click', () => keepPlace(byId('forget-rules')), true);
    const start = document.documentElement.getAttribute('data-start');
    show(start && document.querySelector('nav [data-group=' + start + ']') ? start : 'all');
    byId('tools').className = 'ready';

    // The window takes the files itself. This only says that it will.
    const drop = byId('ext-drop');
    if (drop) {
        let over = 0;
        const mark = on => { drop.className = on ? 'over' : ''; };
        const files = event => Array.from(event.dataTransfer ? event.dataTransfer.types : []).includes('Files');
        document.addEventListener('dragenter', event => { if (files(event)) { over++; mark(true); } });
        document.addEventListener('dragleave', () => { over = Math.max(0, over - 1); if (over === 0) mark(false); });
        document.addEventListener('dragover', event => { if (files(event)) event.preventDefault(); });
        document.addEventListener('drop', event => { event.preventDefault(); over = 0; mark(false); });
    }
})();

// The window accepts a single field from its own page, after user activation.
// Leave the live inputs alone, including the selection and any marked text.
(() => {
    const byId = id => document.getElementById(id);
    const german = document.documentElement.lang === 'de';
    const preferences = byId('preferences');
    const deletion = preferences.querySelector('[name=forget-translations]');
    const confirm = byId('forget');
    preferences.addEventListener('submit', event => event.preventDefault());
    confirm.addEventListener('click', () => {
        if (deletion.checked && !deletion.disabled) byId('forget-rules').submit();
    });

    function send(name, value) {
        const field = byId('setting');
        field.name = name;
        field.value = value;
        byId('edit').submit();
    }

    function identityChanged(control) {
        const identity = document.querySelector('.identity');
        let restart = byId('restart');
        if (!restart) {
            restart = document.createElement('span');
            restart.id = 'restart';
            identity.appendChild(restart);
        }
        restart.textContent = identity.getAttribute('data-active') === control.value ? '' :
            (german ? ' Neue Kennung nach Neustart: ' : ' After restart: ') + control.selectedOptions[0].textContent;
    }

    const lists = byId('lists');
    function listActions() {
        const enabled = lists.querySelector('[name=blocker][type=checkbox]').checked;
        const chosen = Array.from(lists.querySelectorAll('input[type=checkbox]')).some(c => c.name !== 'blocker' && c.checked);
        const look = byId('refresh-lists');
        look.style.display = enabled && (chosen || look.hasAttribute('data-custom')) ? 'block' : 'none';
    }

    for (const control of document.querySelectorAll('#preferences select, #preferences input[type=checkbox], #lists input[type=checkbox], input[type=checkbox][name=updates]')) {
        if (control === deletion) continue;
        control.addEventListener('change', () => {
            if (control.disabled) return;
            send(control.name, control.type === 'checkbox' ? (control.checked ? 'on' : 'off') : control.value);
            if (control.name === 'user-agent') identityChanged(control);
            if (lists.contains(control)) listActions();
            if (control.name === 'updates' && byId('check-updates')) {
                const check = byId('check-updates');
                check.style.display = control.checked ? 'block' : 'none';
                check.querySelector('button').textContent = german ? 'Jetzt prüfen' : 'Look now';
            }
        });
    }

    function address(value) {
        try {
            const url = new URL(value);
            if (!url.username && !url.password && !/\s/.test(value)) return url;
        } catch {
            return null;
        }
    }

    function valid(name, value) {
        if (!value) return true;
        const url = address(value);
        if (!url || value.length > 4096) return false;
        if (name === 'start-page' && url.protocol === 'about:') return !!url.pathname;
        return /^https?:\/\//i.test(value) && !!url.hostname && (name !== 'search' || value.includes('%s'));
    }

    const list = document.querySelector('[name=filter-add]');
    list.form.addEventListener('submit', event => {
        const value = list.value.trim();
        const url = address(value);
        if (url && url.protocol === 'https:' && value.length <= 2048) return;
        event.preventDefault();
        list.setAttribute('aria-invalid', 'true');
        byId('list-error').textContent = german ? 'HTTPS-Adresse eingeben.' : 'Enter an HTTPS address.';
        list.focus();
    });
    list.addEventListener('input', () => {
        list.removeAttribute('aria-invalid');
        byId('list-error').textContent = '';
    });

    for (const name of ['search', 'start-page']) {
        const field = preferences.querySelector('[name=' + name + ']');
        const error = byId(name + '-error');
        let composing = false;
        function edit() {
            if (composing || field.disabled) return;
            const value = field.value.trim();
            const ok = valid(name, value);
            field.setAttribute('aria-invalid', String(!ok));
            error.textContent = ok ? '' : name === 'search'
                ? (german ? 'Webadresse mit %s eingeben.' : 'Enter a web address with %s.')
                : (german ? 'Webadresse oder about:-Seite eingeben.' : 'Enter a web address or an about: page.');
            send(ok ? name : 'cancel', ok ? value : name);
        }
        field.addEventListener('compositionstart', () => { composing = true; });
        field.addEventListener('compositionend', () => { composing = false; edit(); });
        field.addEventListener('input', event => { if (!event.isComposing) edit(); });
        field.addEventListener('blur', () => { if (!composing) send('flush', name); });
        field.addEventListener('keydown', event => {
            if (event.key === 'Enter' && !composing) {
                event.preventDefault();
                send('flush', name);
            }
        });
    }
    // A click fills the field in, as if it had been typed.
    const chips = document.querySelectorAll('[data-search]');
    const engine = preferences.querySelector('[name=search]');
    const mark = () => { for (const chip of chips) chip.setAttribute('aria-pressed', String(chip.getAttribute('data-search') === engine.value.trim())); };
    for (const chip of chips) {
        chip.addEventListener('click', () => {
            engine.value = chip.getAttribute('data-search');
            engine.dispatchEvent(new Event('input', { bubbles: true }));
            send('flush', 'search');
        });
    }
    engine.addEventListener('input', mark);
    mark();
    // Ask this page before leaving so queued input precedes the close decision.
    window.addEventListener('beforeunload', () => {
        if (preferences.contains(document.activeElement)) document.activeElement.blur();
    });
})();
