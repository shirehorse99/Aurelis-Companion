//! Sports Extra dedicated page with drag-and-drop folder management

use crate::lineup::{dial_country, matches_category_filter, LineupStore};
use crate::state::PageView;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashMap;

#[derive(Serialize)]
struct FolderData {
    name: String,
    country_code: String,
    assigned_country: Option<String>,
    channels: Vec<ChannelData>,
    next_number: i32,
}

#[derive(Serialize)]
struct ChannelData {
    id: String,
    name: String,
    channel_number: Option<i32>,
    sports_extra_group: Option<String>,
    country_code: Option<String>,
}

const PRODUCT_NAME: &str = "Aurelis Companion";

pub fn render(_view: &PageView, store: &LineupStore, _editor: bool, category: &str) -> String {
    let channels = store.get_channels();
    let groups = store.household_groups();
    let dial_label = crate::lineup::dial_label_of_key(category).unwrap_or_else(|| "Sports Extra".into());
    let title = groups.category(category).map(|c| c.name.clone())
        .unwrap_or_else(|| crate::lineup::group_label(category).to_owned());

    let mut folders: HashMap<(String, String), FolderData> = HashMap::new();
    let mut unassigned: Vec<ChannelData> = Vec::new();

    for ch in channels.into_iter().filter(|ch| !crate::lineup::is_reported_adult(ch) && crate::lineup::dial_group_category(ch) == dial_label) {
        let folder_name = ch.sports_extra_group.as_deref().map(|f| f.trim()).filter(|f| !f.is_empty());
        let country_code = dial_country(ch.country_code.as_deref());

        let cd = ChannelData {
            id: ch.id.clone(),
            name: ch.name.clone(),
            channel_number: ch.channel_number,
            sports_extra_group: ch.sports_extra_group.clone(),
            country_code: Some(country_code.clone()),
        };

        if let Some(folder) = folder_name {
            let key = (folder.to_string(), country_code.clone());
            let entry = folders.entry(key).or_insert_with(|| FolderData {
                name: folder.to_string(),
                country_code: country_code.clone(),
                assigned_country: groups.folder_country(category, folder).map(str::to_owned),
                channels: Vec::new(),
                next_number: 1101,
            });
            entry.channels.push(cd);
        } else {
            unassigned.push(cd);
        }
    }

    for folder in groups.folders.iter().filter(|folder| folder.category == category && !crate::lineup::is_adult_group(&folder.path)) {
        if folder.country.is_none() && folders.keys().any(|(name, _)| name == &folder.path) {
            continue;
        }
        let country = folder.country.clone().unwrap_or_default();
        folders.entry((folder.path.clone(), country.clone())).or_insert_with(|| FolderData {
            name: folder.path.clone(),
            country_code: country,
            assigned_country: folder.country.clone(),
            channels: Vec::new(),
            next_number: 1101,
        });
    }

    for folder in folders.values_mut() {
        folder.channels.sort_by_key(|c| c.channel_number.unwrap_or(99999));
        if let Some(max) = folder.channels.iter().filter_map(|c| c.channel_number).max() {
            folder.next_number = (max + 1).max(1101);
        }
    }

    let mut folders_vec: Vec<FolderData> = folders.into_values().collect();
    folders_vec.sort_by(|a, b| a.country_code.cmp(&b.country_code)
        .then_with(|| groups.folder_rank(category, &a.country_code, &a.name)
            .cmp(&groups.folder_rank(category, &b.country_code, &b.name)))
        .then_with(|| a.name.cmp(&b.name)));

    let mut h = String::new();
    h.push_str("<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">");
    h.push_str("<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">");
    h.push_str(&format!("<title>{} folders - {PRODUCT_NAME}</title><style>", esc(&title)));
    h.push_str(include_str!("status_page.css"));
    h.push_str(include_str!("lineup_tv.css"));
    h.push_str(SPORTS_EXTRA_CSS);
    h.push_str("</style></head><body><main class=\"tv-page\">");
    h.push_str(&format!("<h1>{PRODUCT_NAME} - {} folders</h1>", esc(&title)));
    h.push_str("<nav class=\"nav-tabs\"><a href=\"./\" class=\"nav-tab\">System Status</a><a href=\"lineup\" class=\"nav-tab\">Channels</a><a href=\"sports-extra\" class=\"nav-tab active\">Folders</a><a href=\"sources\" class=\"nav-tab\">Sources</a><a href=\"ai-models\" class=\"nav-tab\">AI models</a></nav>");
    h.push_str("<form method=\"get\" action=\"sports-extra\" class=\"folder-category\"><label>Category <select name=\"category\" onchange=\"this.form.submit()\">");
    let mut keys: Vec<(String, String)> = crate::lineup::AURELIS_GROUPS.iter()
        .filter(|(k, _)| *k != "HIDDEN" && *k != "ADULT")
        .map(|(k, l)| (k.to_string(), l.to_string())).collect();
    keys.extend(groups.categories.iter().map(|c| (c.key.clone(), c.name.clone())));
    for (k, l) in keys {
        let sel = if k == category { " selected" } else { "" };
        h.push_str(&format!("<option value=\"{}\"{sel}>{}</option>", esc(&k), esc(&l)));
    }
    h.push_str("</select></label> <span>A folder given a country is listed only in that country.</span></form>");
    h.push_str("<div class=\"tv-layout\">");
    h.push_str("<aside class=\"tv-side\"><h3>Folders</h3><div id=\"folder-list\" class=\"folder-list\"></div><button id=\"new-folder-btn\" class=\"btn-primary\">+ New Folder</button></aside>");
    h.push_str("<section class=\"tv-main\"><div class=\"tv-head\"><h2>Folders</h2><p>Select a folder to see its channels. Drag a channel onto a folder on the left, or choose Edit to move it. The channel keeps its country.</p></div><div id=\"folders-container\" class=\"folders-container\"></div></section></div>");

    h.push_str(r#"<dialog id="unassigned-modal" class="modal-content" aria-labelledby="unassigned-title">
<form id="unassigned-form">
<h3 id="unassigned-title">Add unassigned channels</h3>
<label>Find a channel <input id="unassigned-search" type="search"></label>
<div id="unassigned-list" class="channel-list"></div>
<p id="unassigned-error" role="alert" hidden></p>
<div class="modal-buttons"><button type="button" class="btn-secondary" onclick="closeModal('unassigned-modal')">Cancel</button><button type="submit" class="btn-primary" id="add-unassigned-btn" disabled>Add channels</button></div>
</form></dialog>"#);

    h.push_str(r#"<dialog id="new-folder-modal" class="modal-content" aria-labelledby="folder-editor-title">
<form id="folder-editor-form">
<h3 id="folder-editor-title">New folder</h3>
<label>Folder name <input id="new-folder-name" required maxlength="40"></label>
<label>Country <select id="new-folder-country"></select></label>
<p id="folder-editor-error" role="alert" hidden></p>
<div class="modal-buttons"><button type="submit" class="btn-primary" id="create-folder-btn">Create</button><button type="button" class="btn-secondary" onclick="closeModal('new-folder-modal')">Cancel</button></div>
</form></dialog>"#);

    h.push_str(r#"<dialog id="channel-editor" class="modal-content" aria-labelledby="channel-editor-title">
<form id="channel-editor-form">
<h3 id="channel-editor-title">Edit channel</h3>
<label>Channel name <input name="display_name" required></label>
<label>Dial number <input name="number" type="number" min="1" step="1" placeholder="Automatic"></label>
<label>Country <select name="country"></select></label>
<label>Folder <select name="folder"></select></label>
<p id="channel-editor-error" role="alert" hidden></p>
<div class="modal-buttons"><button type="button" class="btn-secondary" id="cancel-channel-edit">Cancel</button><button type="submit" class="btn-primary">Save changes</button></div>
</form></dialog>"#);

    h.push_str("<div id=\"toast\" class=\"toast\" role=\"status\" aria-live=\"polite\"></div></main>");

    let data = json!({ "folders": folders_vec, "unassigned": unassigned, "category": category });
    h.push_str("<script>const BOOT=");
    h.push_str(&script_json(&data));
    h.push_str(";</script><script>");
    h.push_str(include_str!("country_select.js"));
    h.push_str(SPORTS_EXTRA_JS);
    h.push_str("</script></body></html>");

    h
}

fn script_json(value: &Value) -> String {
    value
        .to_string()
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

const SPORTS_EXTRA_CSS: &str = r#"
.folders-container {
    display: flex;
    gap: 16px;
    padding: 16px;
    min-height: 400px;
}

.folder-card {
    background: var(--card);
    border: 1px solid var(--border);
    border-radius: 8px;
    min-width: 0;
    flex: 1;
    display: flex;
    flex-direction: column;
}

.folder-header {
    padding: 12px 16px;
    border-bottom: 1px solid var(--border);
    display: flex;
    justify-content: space-between;
    align-items: center;
    background: var(--muted);
    border-radius: 8px 8px 0 0;
}

.folder-title {
    font-weight: 600;
    font-size: 1rem;
}

.folder-meta {
    display: flex;
    gap: 12px;
    font-size: 0.8rem;
    color: var(--muted-foreground);
}

.folder-actions {
    display: flex;
    gap: 4px;
}

.folder-actions button {
    padding: 4px 8px;
    font-size: 0.75rem;
}

.channel-list {
    list-style: none;
    padding: 0;
    margin: 0;
    overflow-y: auto;
    flex: 1;
    min-height: 200px;
}

.channel-item {
    display: flex;
    align-items: center;
    padding: 8px 16px;
    border-bottom: 1px solid var(--border);
    gap: 12px;
    cursor: grab;
    transition: background 0.1s;
}

.channel-item:hover {
    background: var(--muted);
}

.channel-item.dragging {
    opacity: 0.5;
    background: var(--accent);
}

.channel-item.drag-over {
    border-top: 2px solid var(--accent);
}

.channel-number {
    width: 50px;
    font-weight: 600;
    font-family: monospace;
    color: var(--accent);
}

.channel-name {
    flex: 1;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
}

.channel-country {
    font-size: 0.75rem;
    color: var(--muted-foreground);
    text-transform: uppercase;
    background: var(--muted);
    padding: 2px 6px;
    border-radius: 4px;
}

.channel-actions { flex: none; }
.channel-grip { cursor: grab; }
.folder-card.folder-drop-target { outline: 2px solid var(--accent, Highlight); outline-offset: 2px; }

#new-folder-modal, #channel-editor, #unassigned-modal { width: min(28rem, calc(100% - 2rem)); }
#new-folder-modal::backdrop, #channel-editor::backdrop, #unassigned-modal::backdrop { background: rgb(0 0 0 / .55); }
#new-folder-modal label, #channel-editor label { display: grid; gap: .25rem; margin-bottom: .75rem; }
#folder-editor-error, #channel-editor-error, #unassigned-error { color: var(--danger, #d24c4c); }

.channel-actions button {
    padding: 4px 8px;
    font-size: 0.7rem;
}

.folder-list {
    list-style: none;
    padding: 0;
    margin: 0;
}

.folder-country {
    margin: .65rem 0 .2rem;
    padding: 0 .75rem;
}

.folder-list button {
    width: 100%;
    padding: 8px 12px;
    text-align: left;
    cursor: pointer;
    border-radius: 4px;
    background: transparent;
    color: inherit;
}

.folder-list button:hover {
    background: var(--muted);
}

.folder-list button[aria-pressed="true"] {
    background: var(--accent);
    color: var(--accent-foreground);
}

.folder-list .folder-drop-target {
    outline: 2px solid var(--accent, Highlight);
    outline-offset: 2px;
}

.modal-content {
    background: Canvas;
    color: CanvasText;
    border: 1px solid var(--border);
    border-radius: 8px;
    padding: clamp(.9rem, 4vw, 1.5rem);
    max-width: 400px;
    width: 90%;
    max-height: min(85dvh, calc(100% - 2rem));
    overflow-y: auto;
}

.modal-content h3 {
    margin-top: 0;
    margin-bottom: 16px;
}

.modal-content input,
.modal-content select {
    width: 100%;
    padding: 8px 12px;
    margin-bottom: 12px;
    border: 1px solid color-mix(in srgb, FieldText 55%, Field);
    border-radius: 4px;
    background: Field;
    color: FieldText;
    font: inherit;
    min-height: 2.5rem;
}

.modal-content :is(input, select):focus-visible {
    outline: 2px solid Highlight;
    outline-offset: 2px;
}

.modal-buttons {
    display: flex;
    justify-content: flex-end;
    gap: 8px;
    margin-top: 16px;
}

.channel-list-item {
    display: flex;
    align-items: center;
    padding: 8px 12px;
    border-bottom: 1px solid var(--border);
    gap: 12px;
}

.channel-list-item:last-child {
    border-bottom: none;
}

#unassigned-list {
    max-height: min(44vh, 24rem);
    overflow-y: auto;
}

.unassigned-channel {
    display: flex;
    align-items: center;
    gap: 12px;
    padding: 8px;
}

.unassigned-channel input[type="checkbox"] {
    min-height: 0;
    margin: 0;
    flex: none;
    width: 18px;
    height: 18px;
    accent-color: var(--accent);
}
"#;

const SPORTS_EXTRA_JS: &str = r#"
(() => {
    const plain = window.fetch.bind(window);
    window.fetch = (url, opts) => {
        if (typeof url === 'string' && url.startsWith('ui/sports-extra/') && opts && typeof opts.body === 'string') {
            try { const b = JSON.parse(opts.body); b.category = BOOT.category; opts = { ...opts, body: JSON.stringify(b) }; } catch (e) {}
        }
        return plain(url, opts);
    };
})();
let BOOT_DATA = null;
let draggedChannel = null;
let channelMovePending = false;
let folderOrderPending = false;

document.addEventListener('DOMContentLoaded', () => {
    BOOT_DATA = BOOT;
    renderFolders();
    setupEventListeners();
});

function setupEventListeners() {
    document.getElementById('new-folder-btn').addEventListener('click', () => editFolderCountry());
    document.getElementById('folder-editor-form').addEventListener('submit', saveFolder);
    const channelEditor = document.getElementById('channel-editor');
    const channelForm = document.getElementById('channel-editor-form');
    channelForm.elements.country.addEventListener('change', updateChannelFolderOptions);
    document.getElementById('cancel-channel-edit').addEventListener('click', () => channelEditor.close());
    channelForm.addEventListener('submit', saveChannelEdit);
    document.getElementById('unassigned-search').addEventListener('input', drawUnassigned);
    document.getElementById('unassigned-form').addEventListener('submit', addUnassigned);
}

function folderCountryLabel(code) {
    if (code === 'UNKNOWN') return 'No country';
    if (code === 'NO') return 'Norway (NO)';
    return code || 'Any country';
}

function renderFolders() {
    const list = document.getElementById('folder-list');
    const { folders } = BOOT_DATA;
    list.innerHTML = folders.map((folder, index) =>
        (folders[index - 1]?.country_code !== folder.country_code
            ? `<h4 class="folder-country">${escapeHtml(folderCountryLabel(folder.country_code))}</h4>` : '') +
        `<button type="button" data-index="${index}" aria-pressed="false">${escapeHtml(folder.name)}
        (${escapeHtml(folderCountryLabel(folder.country_code))})</button>`
    ).join('');
    list.querySelectorAll('button').forEach((button, index) => {
        button.addEventListener('click', () => selectFolder(index));
        setupDropTarget(button, folders[index]);
    });
    const index = folders.findIndex(folder => folderFragment(folder) === window.location.hash);
    selectFolder(Math.max(0, index));
}

function folderFragment(folder) {
    return '#' + encodeURIComponent(JSON.stringify([folder.name, folder.country_code]));
}

function selectFolder(index) {
    const container = document.getElementById('folders-container');
    const { folders, unassigned } = BOOT_DATA;
    const folder = folders[index];
    if (!folder) {
        container.textContent = 'Create a folder to get started.';
        return;
    }
    document.querySelectorAll('#folder-list button').forEach(button => {
        button.setAttribute('aria-pressed', String(Number(button.dataset.index) === index));
    });
    window.history.replaceState(null, '', folderFragment(folder));
    container.innerHTML = folderCard(folder, unassigned, index);
    setupDragSource(container, folder);
}

function folderCard(folder, unassigned, index) {
    const channelsHtml = folder.channels.map((ch, row) => channelItem(ch, folder.name, index, row)).join('');
    const unassignedCount = unassigned.length;
    const spreadsheet = new URLSearchParams({ view: 'table', category: BOOT.category + '::' + folder.name });
    if (folder.country_code) spreadsheet.set('country', folder.country_code);
    const canMove = (offset) => folder.country_code &&
        BOOT_DATA.folders[index + offset]?.country_code === folder.country_code;
    return `
        <div class="folder-card" data-folder="${escapeHtml(folder.name)}" data-country="${escapeHtml(folder.country_code)}">
            <div class="folder-header">
                <div>
                    <div class="folder-title">${escapeHtml(folder.name)}</div>
                    <div class="folder-meta">
                        <span>${escapeHtml(folderCountryLabel(folder.country_code))}</span>
                        <span>${folder.channels.length} channels</span>
                        <span>Next: ${folder.next_number}</span>
                    </div>
                </div>
                <div class="folder-actions">
                    <button type="button" class="btn-secondary btn-sm" aria-label="Move folder up" onclick="moveSportsFolder(${index}, -1)" ${canMove(-1) ? '' : 'disabled'}>↑</button>
                    <button type="button" class="btn-secondary btn-sm" aria-label="Move folder down" onclick="moveSportsFolder(${index}, 1)" ${canMove(1) ? '' : 'disabled'}>↓</button>
                    <button type="button" class="btn-secondary btn-sm" onclick="editFolderCountry(${index})">Country</button>
                    <button class="btn-secondary btn-sm" onclick="renameFolder('${escapeHtml(escapeJs(folder.name))}', '${escapeHtml(escapeJs(folder.country_code))}')">Rename</button>
                    <button class="btn-secondary btn-sm" onclick="deleteFolder('${escapeHtml(escapeJs(folder.name))}', '${escapeHtml(escapeJs(folder.country_code))}')">Delete</button>
                </div>
            </div>
            <ol id="channel-list-${index}" class="channel-list" data-folder="${escapeHtml(folder.name)}" data-country="${escapeHtml(folder.country_code)}">
                ${channelsHtml}
            </ol>
            <div class="folder-footer">
                <a class="btn-secondary btn-sm" href="lineup?${escapeHtml(spreadsheet.toString())}">Open in Spreadsheet</a>
                <button class="btn-secondary btn-sm" type="button" onclick="showUnassigned(${index})">
                    + Add from unassigned (${unassignedCount})
                </button>
            </div>
        </div>
    `;
}

async function moveSportsFolder(index, direction) {
    if (folderOrderPending) return;
    const folder = BOOT_DATA.folders[index];
    const folders = BOOT_DATA.folders.filter(item => item.country_code === folder.country_code).map(item => item.name);
    const position = folders.indexOf(folder.name);
    const destination = position + direction;
    if (destination < 0 || destination >= folders.length) return;
    [folders[position], folders[destination]] = [folders[destination], folders[position]];
    folderOrderPending = true;
    try {
        const response = await fetch('ui/sports-extra/folder-order', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ country: folder.country_code, folders }),
        });
        const data = await response.json();
        if (!response.ok || !data.ok) throw new Error(data.reason || 'Could not move the folder.');
        refreshFolders();
    } catch (cause) {
        showToast(cause.message, true);
    } finally {
        folderOrderPending = false;
    }
}

function channelItem(ch, folderName, folderIndex, row) {
    const num = ch.channel_number ? ch.channel_number : '\u2014';
    return `
        <li class="channel-item" draggable="true" data-channel-id="${escapeHtml(ch.id)}" data-folder="${escapeHtml(folderName)}">
            <span class="channel-grip" aria-hidden="true" title="Drag to another folder">⠿</span>
            <span class="channel-number">${num}</span>
            <span class="channel-name">${escapeHtml(ch.name)}</span>
            <span class="channel-country">${escapeHtml(folderCountryLabel(ch.country_code))}</span>
            <div class="channel-actions">
                <button type="button" class="btn-secondary btn-sm" aria-label="Edit ${escapeHtml(ch.name)}" onclick="editChannel(${folderIndex}, ${row})">Edit</button>
            </div>
        </li>
    `;
}

function setupDragSource(container, folder) {
    container.ondragstart = (event) => {
        const row = event.target.closest('.channel-item');
        if (!row || channelMovePending) return;
        draggedChannel = {
            folder,
            channel: folder.channels.find(channel => channel.id === row.dataset.channelId),
        };
        event.dataTransfer.setData('text/plain', row.dataset.channelId);
        event.dataTransfer.effectAllowed = 'move';
        row.classList.add('dragging');
    };
    container.ondragend = (event) => {
        event.target.classList.remove('dragging');
        draggedChannel = null;
        document.querySelectorAll('.folder-drop-target').forEach(card => card.classList.remove('folder-drop-target'));
    };
}

function setupDropTarget(card, folder) {
    const canDrop = () => draggedChannel && !channelMovePending
        && draggedChannel.folder.name !== folder.name
        && (!folder.assigned_country || draggedChannel.folder.country_code === folder.assigned_country);
    card.addEventListener('dragover', (event) => {
        if (!canDrop()) return;
        event.preventDefault();
        event.dataTransfer.dropEffect = 'move';
        card.classList.add('folder-drop-target');
    });
    card.addEventListener('dragleave', (event) => {
        if (!card.contains(event.relatedTarget)) card.classList.remove('folder-drop-target');
    });
    card.addEventListener('drop', async (event) => {
        if (!canDrop()) return;
        event.preventDefault();
        card.classList.remove('folder-drop-target');
        const source = draggedChannel;
        channelMovePending = true;
        try {
            await updateChannel(source, { moveToGroup: BOOT.category + '::' + folder.name });
            refreshFolders();
        } catch (error) {
            showToast(error.message, true);
        } finally {
            channelMovePending = false;
        }
    });
}

function escapeHtml(text) {
    const div = document.createElement('div');
    div.textContent = text;
    return div.innerHTML.replace(/"/g, '&quot;').replace(/'/g, '&#39;');
}

function escapeJs(text) {
    return text.replace(/\\/g, '\\\\').replace(/\r/g, '\\r').replace(/\n/g, '\\n').replace(/'/g, "\\'").replace(/"/g, '\\"');
}

function showToast(message, bad = false) {
    const toast = document.getElementById('toast');
    toast.textContent = message;
    toast.className = bad ? 'toast show bad' : 'toast show';
    clearTimeout(showToast.timer);
    showToast.timer = setTimeout(() => { toast.className = 'toast'; }, bad ? 8000 : 3000);
}

let unassignedFolder = null;
const selectedUnassigned = new Set();

function showUnassigned(index) {
    unassignedFolder = BOOT_DATA.folders[index];
    selectedUnassigned.clear();
    const search = document.getElementById('unassigned-search');
    search.value = '';
    document.getElementById('unassigned-title').textContent = 'Add channels to ' + unassignedFolder.name;
    document.getElementById('unassigned-error').hidden = true;
    drawUnassigned();
    document.getElementById('unassigned-modal').showModal();
    search.focus();
}

function updateAddButton() {
    const button = document.getElementById('add-unassigned-btn');
    button.disabled = selectedUnassigned.size === 0;
    button.textContent = selectedUnassigned.size ? 'Add selected (' + selectedUnassigned.size + ')' : 'Add channels';
}

function drawUnassigned() {
    const search = document.getElementById('unassigned-search').value.trim().toLowerCase();
    const channels = BOOT_DATA.unassigned.filter(channel =>
        channel.name.toLowerCase().includes(search));
    const list = document.getElementById('unassigned-list');
    const rows = channels.map(channel => {
        const row = document.createElement('label');
        row.className = 'unassigned-channel';
        const checkbox = document.createElement('input');
        checkbox.type = 'checkbox';
        checkbox.checked = selectedUnassigned.has(channel.id);
        checkbox.addEventListener('change', () => {
            if (checkbox.checked) selectedUnassigned.add(channel.id);
            else selectedUnassigned.delete(channel.id);
            updateAddButton();
        });
        row.append(checkbox, channel.name + (channel.country_code && channel.country_code !== 'UNKNOWN' ? ' (' + channel.country_code + ')' : ''));
        return row;
    });
    list.replaceChildren(...(rows.length ? rows : ['No unassigned channels match.']));
    updateAddButton();
}

async function addUnassigned(event) {
    event.preventDefault();
    const button = document.getElementById('add-unassigned-btn');
    const error = document.getElementById('unassigned-error');
    if (button.disabled || !selectedUnassigned.size) return;
    const dialog = document.getElementById('unassigned-modal');
    dialog.inert = true;
    error.hidden = true;
    try {
        const res = await fetch('ui/sports-extra/add-unassigned', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ folder: unassignedFolder.name, country: unassignedFolder.country_code, channelIds: [...selectedUnassigned] }),
        });
        const data = await res.json();
        if (!res.ok || !data.ok) throw new Error(data.reason || 'Could not add the selected channels.');
        refreshFolders();
    } catch (cause) {
        error.textContent = cause.message;
        error.hidden = false;
    } finally {
        dialog.inert = false;
    }
}

function closeModal(id) {
    document.getElementById(id).close();
}

function editFolderCountry(index) {
    const folder = BOOT_DATA.folders[index];
    const dialog = document.getElementById('new-folder-modal');
    const name = document.getElementById('new-folder-name');
    const country = document.getElementById('new-folder-country');
    name.value = folder?.name ?? '';
    name.readOnly = Boolean(folder);
    populateCountrySelect(country, 'Any country', folder?.assigned_country ?? folder?.country_code ?? '');
    document.getElementById('folder-editor-title').textContent = folder ? 'Assign folder country' : 'New folder';
    document.getElementById('create-folder-btn').textContent = folder ? 'Save country' : 'Create';
    document.getElementById('folder-editor-error').hidden = true;
    dialog.showModal();
    (folder ? country : name).focus();
}

async function saveFolder(event) {
    event.preventDefault();
    const name = document.getElementById('new-folder-name');
    const country = document.getElementById('new-folder-country');
    const button = document.getElementById('create-folder-btn');
    const error = document.getElementById('folder-editor-error');
    if (button.disabled) return;
    button.disabled = true;
    error.hidden = true;
    try {
        const res = await fetch('ui/sports-extra/folder', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ folder: name.value.trim(), country: country.value, assignCountry: name.readOnly }),
        });
        const data = await res.json();
        if (!res.ok || !data.ok) throw new Error(data.reason || 'Could not save the folder.');
        if (country.value) window.history.replaceState(null, '', folderFragment({ name: data.folder, country_code: country.value }));
        refreshFolders();
    } catch (cause) {
        error.textContent = cause.message;
        error.hidden = false;
    } finally {
        button.disabled = false;
    }
}

async function renameFolder(oldName, country) {
    const newName = prompt(`Rename "${oldName}" to:`, oldName);
    if (!newName || newName === oldName) return;
    try {
        const res = await fetch('ui/sports-extra/folder', {
            method: 'POST',
            credentials: 'include',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ folder: oldName, new_name: newName })
        });
        const data = await res.json();
        if (data.ok) {
            showToast(`Renamed to ${newName}`);
            refreshFolders();
        } else {
            showToast(data.reason || 'Failed to rename');
        }
    } catch (e) {
        showToast('Error: ' + e.message);
    }
}

async function deleteFolder(name, country) {
    if (!confirm(`Delete folder "${name}"? All channels will be moved to unassigned.`)) return;
    try {
        const res = await fetch('ui/sports-extra/folder', {
            method: 'POST',
            credentials: 'include',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ folder: name, delete: true })
        });
        const data = await res.json();
        if (data.ok) {
            showToast(`Deleted ${name} (${data.affected} channels moved)`);
            refreshFolders();
        } else {
            showToast(data.reason || 'Failed to delete');
        }
    } catch (e) {
        showToast('Error: ' + e.message);
    }
}

let editingChannel = null;

function editChannel(folderIndex, row) {
    const folder = BOOT_DATA.folders[folderIndex];
    const channel = folder.channels[row];
    editingChannel = { folder, channel };
    const dialog = document.getElementById('channel-editor');
    const form = document.getElementById('channel-editor-form');
    const fields = form.elements;
    fields.display_name.value = channel.name;
    fields.number.value = channel.channel_number ?? '';
    populateCountrySelect(fields.country, 'Automatic', folder.country_code);
    updateChannelFolderOptions(folder.name);
    document.getElementById('channel-editor-error').hidden = true;
    dialog.showModal();
    fields.display_name.focus();
}

function updateChannelFolderOptions(initialFolder) {
    const { country, folder } = document.getElementById('channel-editor-form').elements;
    const selected = typeof initialFolder === 'string' ? initialFolder : folder.value;
    const destinations = [...new Set(BOOT_DATA.folders
        .filter(candidate => !candidate.assigned_country || candidate.assigned_country === country.value)
        .map(candidate => candidate.name))];
    destinations.sort((a, b) => a.localeCompare(b));
    folder.replaceChildren(
        new Option('No folder', ''),
        ...destinations.map(name => new Option(name.replaceAll('::', ' / '), name)),
    );
    folder.value = destinations.includes(selected) ? selected : '';
}

async function saveChannelEdit(event) {
    event.preventDefault();
    const form = event.currentTarget;
    const button = form.querySelector('button[type="submit"]');
    const error = document.getElementById('channel-editor-error');
    if (button.disabled || !editingChannel) return;
    const { folder, channel } = editingChannel;
    const { display_name, number, country, folder: destination } = form.elements;
    const changes = {};
    if (display_name.value.trim() !== channel.name) changes.displayName = display_name.value.trim();
    if (number.value !== String(channel.channel_number ?? '')) changes.number = number.value;
    if (country.value !== (folder.country_code === 'UNKNOWN' ? '' : folder.country_code)) changes.countryCode = country.value;
    if (destination.value !== folder.name) changes.moveToGroup = BOOT.category + '::' + destination.value;
    if (!Object.keys(changes).length) {
        document.getElementById('channel-editor').close();
        return;
    }
    button.disabled = true;
    error.hidden = true;
    try {
        await updateChannel({ folder, channel }, changes);
        refreshFolders();
    } catch (e) {
        error.textContent = e.message;
        error.hidden = false;
    } finally {
        button.disabled = false;
    }
}

async function updateChannel({ folder, channel }, changes) {
    const res = await fetch('ui/channel_edit', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
            country: folder.country_code,
            group: BOOT.category,
            folder: folder.name,
            channelId: channel.id,
            ...changes,
        }),
    });
    const data = await res.json();
    if (!res.ok || !data.ok) throw new Error(data.reason || 'Could not save changes.');
}

async function refreshFolders() {
    window.location.reload();
}
"#;
fn esc(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}
