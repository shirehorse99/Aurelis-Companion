// "To sort": the channels that are new to the house and the ones in no group, in one list, to be moved
// several at a time. The Channels page (lineup_tv.js) draws it in place of a group and lends it `page`:
// how it makes elements, what its groups are called, and how it saves.
const makeToSort = (page) => {
  const { el } = page;
  const SHOWN = 300;
  const ticked = new Set();
  let rows = [], find = "", country = "", to = "", last = null;

  const day = (ms) => new Date(ms).toLocaleDateString("en-GB", { day: "numeric", month: "short" });
  const channels = (n) => n + (n === 1 ? " channel" : " channels");
  const countryName = (code) => (code === "UNKNOWN" ? "No country" : code);
  const hay = (r) => (r.name + " " + r.country + " " + (r.provider || "") + " " + page.placeName(r.group, r.folder)).toLowerCase();
  const matching = () => rows.filter((r) => !find || hay(r).includes(find.toLowerCase()));

  function set(next) {
    rows = next;
    const here = new Set(rows.map((r) => r.id));
    for (const id of ticked) if (!here.has(id)) ticked.delete(id);
    // Everything that was found has been dealt with: on to the rest.
    if (!matching().length) find = "";
  }

  // Where they went is chosen afresh each time: left standing, it would take the next ones there too.
  async function act(action, fields) {
    if (!await page.save("ui/to_sort", Object.assign({ action, ids: [...ticked] }, fields))) return;
    to = country = "";
    draw();
  }

  // Folders belong to a country, so they are offered once it is known: the one chosen, or the one that
  // everything ticked is in.
  function folderCountry() {
    if (country) return country;
    const of = new Set(rows.filter((r) => ticked.has(r.id)).map((r) => r.country));
    return of.size === 1 ? [...of][0] : null;
  }

  function row(r) {
    const meta = [
      r.newSinceMs ? el("span", { class: "badge done", text: "New, " + day(r.newSinceMs) }) : null,
      r.ungrouped ? el("span", { class: "badge pending", text: r.country === "UNKNOWN" ? "No country" : "In no group" }) : null,
      r.group === "OTHERS" ? null : el("span", { text: "Now in " + page.placeName(r.group, r.folder) }),
      r.provider ? el("button", { type: "button", class: "linkish", title: "List only " + r.provider, onclick: () => { find = r.provider; draw(); } }, "From " + r.provider) : null,
    ];
    const tick = page.editor ? el("input", { type: "checkbox", checked: ticked.has(r.id), "aria-label": "Tick " + r.name }) : null;
    // Shift picks everything from the last one ticked to this one.
    if (tick) tick.addEventListener("click", (e) => {
      const list = matching().slice(0, SHOWN).map((x) => x.id);
      const [a, b] = [list.indexOf(last), list.indexOf(r.id)];
      const ids = e.shiftKey && a >= 0 ? list.slice(Math.min(a, b), Math.max(a, b) + 1) : [r.id];
      for (const id of ids) tick.checked ? ticked.add(id) : ticked.delete(id);
      last = r.id;
      if (ids.length > 1) drawList(); else drawTools();
    });
    return el("li", { class: "tv-row" }, el("label", { class: "sort-pick" }, tick,
      el("span", { class: "sort-cc", text: r.country === "UNKNOWN" ? "–" : r.country }),
      r.logo ? el("img", { class: "ch-logo", src: r.logo, alt: "", loading: "lazy", referrerpolicy: "no-referrer" }) : el("span", { class: "ch-logo" }),
      el("span", { class: "sort-name", text: r.name })), el("span", { class: "ch-meta" }, ...meta));
  }

  const box = (id) => document.getElementById(id);

  function drawList() {
    const list = matching(), shown = list.slice(0, SHOWN);
    const out = [];
    for (const [title, wanted] of [["New", true], ["In no group", false]]) {
      const all = list.filter((r) => !!r.newSinceMs === wanted).length;
      if (all) out.push(el("li", { class: "sort-head" }, el("h3", { text: title }), el("span", { class: "count", text: String(all) })));
      out.push(...shown.filter((r) => !!r.newSinceMs === wanted).map(row));
    }
    if (list.length > shown.length) out.push(el("li", { class: "job-meta empty-note", text: (list.length - shown.length) + " more. Find something in them above, or sort these first." }));
    if (!list.length) out.push(el("li", { class: "job-meta empty-note", text: rows.length ? "No channel on this list matches."
      : "Nothing to sort. New channels are listed here when a television finds them, and so is any channel that Aurelis cannot put in a group." }));
    box("sort-list").replaceChildren(...out);
    drawTools();
  }

  function drawTools() {
    if (!page.editor) return;
    const shown = matching().slice(0, SHOWN), on = shown.filter((r) => ticked.has(r.id)).length;
    const all = box("sort-all");
    all.checked = shown.length > 0 && on === shown.length;
    all.indeterminate = on > 0 && on < shown.length;
    all.disabled = !shown.length;
    box("sort-all-text").textContent = ticked.size ? ticked.size + " ticked" : "Tick all " + shown.length;
    const where = box("sort-to");
    where.replaceChildren(el("option", { value: "", text: country ? "Keep the group" : "Move to…" }), ...page.moveOptions(folderCountry()));
    if (![...where.options].some((o) => o.value === to)) to = "";
    where.value = to;
    box("sort-move").disabled = !ticked.size || !(to || country);
    box("sort-leave").disabled = !ticked.size;
  }

  function draw() {
    const search = el("input", { type: "search", id: "sort-find", placeholder: "Find in this list", "aria-label": "Find in this list", value: find });
    search.addEventListener("input", () => { find = search.value.trim(); drawList(); });
    const news = rows.filter((r) => r.newSinceMs).length;
    const head = el("div", { class: "tv-head" },
      el("div", { class: "tab-status" }, el("h2", { text: "To sort" }),
        el("div", { class: "tab-facts" }, el("span", { text: news + " new, " + (rows.length - news) + " in no group" }))),
      el("div", { class: "tab-tools" }, search));
    if (page.editor) {
      const all = el("input", { type: "checkbox", id: "sort-all" });
      all.addEventListener("change", () => {
        for (const r of matching().slice(0, SHOWN)) all.checked ? ticked.add(r.id) : ticked.delete(r.id);
        drawList();
      });
      const cc = el("select", { "aria-label": "Country to move to" });
      populateCountrySelect(cc, "Keep the country", country);
      cc.addEventListener("change", () => { country = cc.value; drawTools(); });
      const where = el("select", { id: "sort-to", "aria-label": "Group to move to" });
      where.addEventListener("change", () => { to = where.value; drawTools(); });
      head.append(el("div", { class: "sort-tools" },
        el("label", { class: "sort-all" }, all, el("span", { id: "sort-all-text" })),
        where, cc,
        el("button", { type: "button", id: "sort-move", class: "btn-save", onclick: () => act("move", { moveToGroup: to, countryCode: country }) }, "Move"),
        el("button", { type: "button", id: "sort-leave", class: "quiet", title: "They are right where they are: take them off this list", onclick: () => {
          if (ticked.size < 2 || confirm("Take " + channels(ticked.size) + " off this list? They stay in the groups they are in now.")) act("leave");
        } }, "Leave where they are")));
    }
    box("sort-view").replaceChildren(head, el("ul", { id: "sort-list", class: "tv-list" }),
      el("p", { class: "job-meta hint", text: "Only this page shows this list. Until you move a channel, the televisions keep it where they put it." }));
    drawList();
  }

  return { set, draw };
};
