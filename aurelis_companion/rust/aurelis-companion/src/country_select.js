const populateCountrySelect = (() => {
    const names = typeof Intl.DisplayNames === 'function'
        ? new Intl.DisplayNames(['en-GB'], { type: 'region', fallback: 'none' })
        : null;
    const countries = new Map();
    const letters = 'ABCDEFGHIJKLMNOPQRSTUVWXYZ';
    for (const first of letters) {
        for (const second of letters) {
            const code = first + second;
            if (code === 'UK' || code === 'ZZ') continue;
            const name = names ? names.of(code) : code;
            if (name) countries.set(code, name);
        }
    }
    const ordered = [...countries].sort((a, b) => a[1].localeCompare(b[1]));
    return (select, emptyLabel, selected = '') => {
        const code = selected === 'UK' ? 'GB' : selected === 'UNKNOWN' ? '' : selected;
        select.replaceChildren(new Option(emptyLabel, ''),
            ...ordered.map(([value, name]) => new Option(name + ' (' + value + ')', value)));
        if (code && !countries.has(code)) select.add(new Option(code, code));
        select.value = code;
    };
})();
