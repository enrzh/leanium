// Filter the existing sections in place. Keep ordinary preference drafts in the
// shared submission. Never put the query in a URL or markup.
(() => {
    const byId = id => document.getElementById(id);
    const filter = byId('filter');
    const buttons = document.querySelectorAll('nav button');
    const sections = Array.from(document.querySelectorAll('section'), node => ({
        node,
        group: node.getAttribute('data-category'),
        // Separate forms must be inert while hidden. In the shared form
        // only the destructive choice must be excluded from a visible Save.
        controls: Array.from(node.querySelectorAll(node.getAttribute('data-category') === 'general'
            ? '[name=forget-translations]' : 'input, select, button, textarea')).filter(c => !c.disabled),
        visible: true,
        text: (node.getAttribute('data-keywords') + ' ' + node.textContent).toLowerCase()
    }));

    function show(group) {
        const query = filter.value.trim().toLowerCase();
        let any = false;
        let save = false;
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
            any = any || match;
            save = save || (match && section.group === 'general');
        }
        for (const button of buttons) {
            const active = !query && button.getAttribute('data-group') === group;
            button.className = active ? 'selected' : '';
            button.setAttribute('aria-pressed', String(active));
        }
        byId('save').disabled = !save;
        byId('preferences').style.display = save ? 'block' : 'none';
        byId('empty').style.display = any ? 'none' : 'block';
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
    show('all');
    byId('tools').className = 'ready';
})();
