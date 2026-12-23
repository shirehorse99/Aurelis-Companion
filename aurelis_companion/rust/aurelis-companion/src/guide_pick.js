"use strict";
// Choosing which TV guide a channel shows: a button that says what it is on now, and a searchable
// list of every guide channel the Companion holds, each with what it is showing, the likeliest first.
// Shared by the Channels page and the Spreadsheet. Nothing here saves; the page's own `save` does.
const GuidePick = (() => {
  const SHOWN = 80;
  const COMMON = new Set(["hd", "fhd", "uhd", "sd", "4k", "uk", "the", "tv", "channel"]);
  const NUMBERS = { one: "1", two: "2", three: "3", four: "4", five: "5" };
  let loading = null, list = null, skipped = [], open = null;
  const buttons = new Set();

  const make = (tag, cls, text) => {
    const n = document.createElement(tag);
    if (cls) n.className = cls;
    if (text !== undefined) n.textContent = text;
    return n;
  };
  const words = (s) => (s.toLowerCase().replace(/&/g, " and ").match(/[a-z0-9]+/g) || [])
    .map((w) => NUMBERS[w] || w).filter((w) => !COMMON.has(w));
  const clock = (ms) => new Date(ms).toLocaleTimeString("en-GB", { hour: "2-digit", minute: "2-digit" });
  const day = (ms) => new Date(ms).toLocaleDateString("en-GB", { weekday: "short", day: "numeric", month: "short" });

  function load() {
    if (!loading) {
      loading = fetch("ui/guide_channels", { credentials: "same-origin" })
        .then((r) => (r.ok ? r.json() : Promise.reject(new Error("HTTP " + r.status))))
        .then((d) => {
          skipped = d.skipped || [];
          list = d.channels.map((c) => {
            const w = words(c.name);
            return Object.assign(c, { words: w, joined: w.join(""), hay: (c.name + " " + c.id + " " + c.guides.join(" ")).toLowerCase() });
          });
          buttons.forEach((b) => (b.isConnected ? b.fill() : buttons.delete(b)));
        });
      loading.catch(() => { loading = null; });
    }
    return loading;
  }

  const byId = (id) => list && id ? list.find((c) => c.id === id) || list.find((c) => c.id.toLowerCase() === id.toLowerCase()) : null;

  /** What a guide channel has, in words. An unread guide is never called empty. */
  function holds(c) {
    if (c.n === undefined) return "";
    if (!c.n) return "No programmes in this guide";
    if (c.now && c.now.from <= Date.now()) return "Now: " + c.now.title + ", until " + clock(c.now.to);
    if (c.now) return "From " + clock(c.now.from) + ": " + c.now.title;
    return "Listed until " + day(c.until);
  }

  /** 0 to 100: how like the channel's own name a guide channel's is. A different number is a different channel. */
  function likeness(c, mine, joined) {
    if (!mine.length || !c.words.length) return 0;
    if (c.joined === joined) return 100;
    const digits = (w) => w.filter((x) => /\d/.test(x)).join(" ");
    const both = mine.filter((w) => c.words.includes(w)).length;
    let s = 80 * both / new Set([...mine, ...c.words]).size;
    if (joined.length > 3 && (c.joined.startsWith(joined) || joined.startsWith(c.joined))) s = Math.max(s, 60);
    if (digits(mine) !== digits(c.words)) s /= 3;
    return s;
  }

  function pick(name, query) {
    const mine = words(name), joined = mine.join("");
    const asked = query.toLowerCase().split(/\s+/).filter(Boolean);
    const scored = list.filter((c) => asked.every((q) => c.hay.includes(q)))
      .map((c) => ({ c, s: likeness(c, mine, joined), empty: c.n === 0 }));
    scored.sort((a, b) => {
      const close = (b.s >= 40) - (a.s >= 40);
      if (!asked.length && close) return close;
      return a.empty - b.empty || b.s - a.s || a.c.name.localeCompare(b.c.name);
    });
    return scored;
  }

  function close(back) {
    if (!open) return;
    const { panel, button } = open;
    open = null;
    panel.remove();
    button.setAttribute("aria-expanded", "false");
    if (back) button.focus();
  }

  function place(panel, button) {
    const r = button.getBoundingClientRect();
    const width = Math.min(Math.max(r.width, 380), innerWidth - 16);
    panel.style.width = width + "px";
    panel.style.left = Math.max(8, Math.min(r.left, innerWidth - width - 8)) + "px";
    const below = innerHeight - r.bottom - 12, above = r.top - 12;
    const up = below < 300 && above > below;
    panel.style.maxHeight = Math.max(220, Math.min(460, up ? above : below)) + "px";
    panel.style.bottom = up ? innerHeight - r.top + 4 + "px" : "";
    panel.style.top = up ? "" : r.bottom + 4 + "px";
  }

  function show(button, spec) {
    close();
    const panel = make("div", "guide-panel");
    const find = make("input");
    Object.assign(find, { type: "search", placeholder: "Search TV guide channels", autocomplete: "off", spellcheck: false });
    find.setAttribute("aria-label", "Search TV guide channels");
    find.setAttribute("role", "combobox");
    find.setAttribute("aria-controls", "guide-options");
    find.setAttribute("aria-expanded", "true");
    const options = make("div", "guide-options");
    options.id = "guide-options";
    options.setAttribute("role", "listbox");
    panel.append(find, options);
    document.body.append(panel);
    open = { panel, button };
    button.setAttribute("aria-expanded", "true");
    place(panel, button);
    let at = -1;

    const mark = (i) => {
      const all = [...options.querySelectorAll(".guide-option")];
      if (!all.length) return;
      at = Math.max(0, Math.min(i, all.length - 1));
      all.forEach((o, k) => o.classList.toggle("at", k === at));
      find.setAttribute("aria-activedescendant", all[at].id);
      // The list alone is scrolled: `scrollIntoView` moves the page behind it as well.
      const o = all[at], top = o.offsetTop - options.offsetTop, end = top + o.offsetHeight;
      if (at === 0) options.scrollTop = 0;
      else if (top < options.scrollTop) options.scrollTop = top;
      else if (end > options.scrollTop + options.clientHeight) options.scrollTop = end - options.clientHeight;
    };
    const choose = (id) => {
      close(true);
      if (id === (spec.current || "")) return;
      spec.save(id);
    };
    const option = (id, title, side, line, bad) => {
      const o = make("div", "guide-option" + (bad ? " none" : ""));
      o.id = "guide-option-" + options.children.length;
      o.setAttribute("role", "option");
      o.setAttribute("aria-selected", String(id === (spec.current || "")));
      const top = make("div", "guide-option-top");
      top.append(make("strong", "", title));
      if (side) top.append(make("span", "", side));
      o.append(top);
      if (line) o.append(make("small", "", line));
      o.addEventListener("click", () => choose(id));
      options.append(o);
    };
    const draw = () => {
      options.replaceChildren();
      at = -1;
      const query = find.value.trim();
      if (!query) {
        const own = byId(spec.automatic);
        option("", "Automatic", "", own ? "Aurelis matched " + own.name + " · " + own.guides[0] : "Aurelis matches the guide by the channel's own details");
      }
      const found = pick(spec.name, query);
      let close = !query && found.some((f) => f.s >= 40);
      if (close) options.append(make("div", "guide-head", "Closest to " + spec.name));
      for (const { c, s } of found.slice(0, SHOWN)) {
        if (close && s < 40) { close = false; options.append(make("div", "guide-head", "Every guide channel")); }
        option(c.id, c.name, c.guides.join(", "), [holds(c), c.name.toLowerCase() === c.id.toLowerCase() ? "" : c.id].filter(Boolean).join(" · "), c.n === 0);
      }
      if (found.length > SHOWN) options.append(make("div", "guide-note", (found.length - SHOWN).toLocaleString("en-GB") + " more: type part of a name to narrow the list."));
      if (!found.length) options.append(make("div", "guide-note", list.length ? "No guide channel matches." : "The Companion holds no TV guides yet."));
      skipped.forEach((s) => options.append(make("div", "guide-note", s.guide + " is not in this list: " + s.why)));
      const now = [...options.querySelectorAll(".guide-option")].findIndex((o) => o.getAttribute("aria-selected") === "true");
      mark(query ? 0 : Math.max(0, now));
    };
    options.append(make("div", "guide-note", "Loading the guide channels…"));
    load().then(() => { if (open && open.panel === panel) draw(); }, (e) => {
      options.replaceChildren(make("div", "guide-note", "The guide channels could not be loaded (" + e.message + "). Close this and try again."));
    });
    find.addEventListener("input", (e) => {
      e.stopPropagation(); // the Spreadsheet counts typing as an edit not yet saved
      if (list) draw();
    });
    find.addEventListener("keydown", (e) => {
      const step = { ArrowDown: 1, ArrowUp: -1, PageDown: 8, PageUp: -8 }[e.key];
      if (step) { e.preventDefault(); mark(at + step); }
      else if (e.key === "Enter") { e.preventDefault(); const o = options.querySelector(".guide-option.at"); if (o) o.click(); }
      else if (e.key === "Escape") { e.preventDefault(); close(true); }
      else if (e.key === "Tab") close();
    });
    find.focus({ preventScroll: true });
  }

  document.addEventListener("pointerdown", (e) => {
    if (open && !open.panel.contains(e.target) && !open.button.contains(e.target)) close();
  });
  /** Keeps the list beside its button while the page moves, until the button has left the screen. */
  function follow(e) {
    if (!open || (e.target instanceof Node && open.panel.contains(e.target))) return;
    const r = open.button.getBoundingClientRect();
    if (!open.button.isConnected || r.bottom < 0 || r.top > innerHeight) close();
    else place(open.panel, open.button);
  }
  addEventListener("resize", follow);
  addEventListener("scroll", follow, true);

  /** `spec`: `{name, current, automatic, save(id)}`. `current` is "" while the match is automatic. */
  function button(spec) {
    const b = make("button", "guide-button");
    b.type = "button";
    b.setAttribute("aria-haspopup", "listbox");
    b.setAttribute("aria-expanded", "false");
    b.setAttribute("aria-label", "TV guide for " + spec.name);
    b.fill = () => {
      const id = spec.current || "", c = byId(id || spec.automatic);
      const title = id ? (c ? c.name + " · " + c.guides[0] : id) : "Automatic" + (c ? " · " + c.name : "");
      const line = c ? holds(c) : id && list ? "No guide held here has this channel" : "";
      b.replaceChildren(make("span", "", title));
      if (line) b.append(make("small", "", line));
      b.classList.toggle("none", !!id && !!list && (!c || c.n === 0));
    };
    b.fill();
    b.addEventListener("click", () => (open && open.button === b ? close(true) : show(b, spec)));
    buttons.add(b);
    if (spec.current || spec.automatic) load().catch(() => { /* said when the list is opened */ });
    return b;
  }

  return { button };
})();
