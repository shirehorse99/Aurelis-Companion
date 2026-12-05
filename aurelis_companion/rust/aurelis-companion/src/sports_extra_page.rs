//! Sports Extra dedicated page with drag-and-drop folder management

use crate::lineup::LineupStore;
use crate::state::PageView;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashMap;

#[derive(Serialize)]
struct FolderData {
    name: String,
    country_code: String,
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

pub fn render(_view: &PageView, store: &LineupStore, _editor: bool) -> String {
    let channels = store.get_channels();

    let mut folders: HashMap<(String, String), FolderData> = HashMap::new();
    let mut unassigned: Vec<ChannelData> = Vec::new();

    for ch in channels {
        let folder_name = ch.sports_extra_group.as_deref().map(|f| f.trim()).filter(|f| !f.is_empty());
        let country_code = ch.country_code.as_deref().unwrap_or("GB");

        let cd = ChannelData {
            id: ch.id.clone(),
            name: ch.name.clone(),
            channel_number: ch.channel_number,
            sports_extra_group: ch.sports_extra_group.clone(),
            country_code: Some(country_code.to_string()),
        };

        if let Some(folder) = folder_name {
            let key = (folder.to_string(), country_code.to_string());
            let entry = folders.entry(key).or_insert_with(|| FolderData {
                name: folder.to_string(),
                country_code: country_code.to_string(),
                channels: Vec::new(),
                next_number: 1101,
            });
            entry.channels.push(cd);
        } else {
            unassigned.push(cd);
        }
    }

    for folder in folders.values_mut() {
        folder.channels.sort_by_key(|c| c.channel_number.unwrap_or(99999));
        if let Some(max) = folder.channels.iter().filter_map(|c| c.channel_number).max() {
            folder.next_number = (max + 1).max(1101);
        }
    }

    let mut folders_vec: Vec<FolderData> = folders.into_values().collect();
    folders_vec.sort_by(|a, b| a.name.cmp(&b.name));

    let mut h = String::new();
    h.push_str("<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">");
    h.push_str("<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">");
    h.push_str(&format!("<title>Sports Extra - {PRODUCT_NAME}</title><style>"));
    h.push_str(include_str!("status_page.css"));
    h.push_str(include_str!("lineup_tv.css"));
    h.push_str(SPORTS_EXTRA_CSS);
    h.push_str("</style></head><body><main class=\"tv-page\">");
    h.push_str(&format!("<h1>{PRODUCT_NAME} - Sports Extra</h1>"));
    h.push_str("<nav class=\"nav-tabs\"><a href=\"./\" class=\"nav-tab\">System Status</a><a href=\"lineup\" class=\"nav-tab\">Channels</a><a href=\"sports-extra\" class=\"nav-tab active\">Sports Extra</a><a href=\"sources\" class=\"nav-tab\">Sources</a></nav>");
    h.push_str("<div class=\"tv-layout\">");
    h.push_str("<aside class=\"tv-side\"><h3>Folders</h3><div id=\"folder-list\" class=\"folder-list\"></div><button id=\"new-folder-btn\" class=\"btn-primary\">+ New Folder</button></aside>");
    h.push_str("<section class=\"tv-main\"><div class=\"tv-head\"><h2>Sports Extra Folders</h2></div><div id=\"folders-container\" class=\"folders-container\"></div></section></div>");

    h.push_str("<div id=\"unassigned-modal\" class=\"modal\" style=\"display:none;\"><div class=\"modal-content\"><h3>Unassigned Sports Channels</h3><div id=\"unassigned-list\" class=\"channel-list\"></div><button class=\"btn-primary\" onclick=\"closeModal('unassigned-modal')\">Close</button></div></div>");

    h.push_str("<div id=\"new-folder-modal\" class=\"modal\" style=\"display:none;\"><div class=\"modal-content\"><h3>New Sports Extra Folder</h3><input type=\"text\" id=\"new-folder-name\" placeholder=\"e.g. Premier League, F1, NFL\" /><select id=\"new-folder-country\">");
    for c in ["GB", "US", "AU", "CA", "DE", "FR", "ES", "IT"] {
        h.push_str(&format!("<option value=\"{c}\">{c}</option>"));
    }
    h.push_str("</select><div class=\"modal-buttons\"><button type=\"button\" class=\"btn-primary\" id=\"create-folder-btn\">Create</button><button type=\"button\" class=\"btn-secondary\" onclick=\"closeModal('new-folder-modal')\">Cancel</button></div></div></div>");

    h.push_str("<div id=\"toast\" class=\"toast\" role=\"status\" aria-live=\"polite\"></div></main>");

    let data = json!({ "folders": folders_vec, "unassigned": unassigned });
    h.push_str("<script>const BOOT=");
    h.push_str(&script_json(&data));
    h.push_str(";</script><script>");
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
    flex-wrap: wrap;
    gap: 16px;
    padding: 16px;
    min-height: 400px;
}

.folder-card {
    background: var(--card);
    border: 1px solid var(--border);
    border-radius: 8px;
    min-width: 300px;
    max-width: 400px;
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

.channel-actions {
    display: flex;
    gap: 4px;
    opacity: 0;
    transition: opacity 0.1s;
}

.channel-item:hover .channel-actions {
    opacity: 1;
}

.channel-actions button {
    padding: 4px 8px;
    font-size: 0.7rem;
}

.folder-list {
    list-style: none;
    padding: 0;
    margin: 0;
}

.folder-list li {
    padding: 8px 12px;
    cursor: pointer;
    border-radius: 4px;
    transition: background 0.1s;
}

.folder-list li:hover {
    background: var(--muted);
}

.folder-list li.active {
    background: var(--accent);
    color: var(--accent-foreground);
}

.modal {
    position: fixed;
    top: 0;
    left: 0;
    right: 0;
    bottom: 0;
    background: rgba(0, 0, 0, 0.5);
    display: flex;
    align-items: center;
    justify-content: center;
    z-index: 1000;
}

.modal-content {
    background: var(--card);
    border: 1px solid var(--border);
    border-radius: 8px;
    padding: 24px;
    max-width: 400px;
    width: 90%;
    max-height: 80vh;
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
    border: 1px solid var(--border);
    border-radius: 4px;
    background: var(--background);
    color: var(--foreground);
    font-size: 1rem;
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

.unassigned-channel {
    display: flex;
    align-items: center;
    gap: 12px;
    padding: 8px;
}

.unassigned-channel input[type="checkbox"] {
    width: 18px;
    height: 18px;
    accent-color: var(--accent);
}
"#;

const SPORTS_EXTRA_JS: &str = r#"
let BOOT_DATA = null;
let draggedItem = null;

document.addEventListener('DOMContentLoaded', () => {
    console.log('Sports Extra page loaded, BOOT:', BOOT);
    BOOT_DATA = BOOT;
    renderFolders();
    setupEventListeners();
    console.log('Event listeners attached');
});

function setupEventListeners() {
    console.log('Setting up event listeners...');
    const newFolderBtn = document.getElementById('new-folder-btn');
    console.log('new-folder-btn:', newFolderBtn);
    newFolderBtn?.addEventListener('click', () => {
        console.log('New folder button clicked');
        const modal = document.getElementById('new-folder-modal');
        console.log('Modal element:', modal);
        if (modal) {
            modal.style.display = 'flex';
            console.log('Modal displayed');
            // Re-attach create button listener when modal opens
            const createBtn = document.getElementById('create-folder-btn');
            console.log('create-folder-btn after modal open:', createBtn);
            if (createBtn && !createBtn.dataset.listenerAttached) {
                createBtn.addEventListener('click', (e) => {
                    console.log('Create folder button clicked!');
                    createFolder();
                });
                createBtn.dataset.listenerAttached = 'true';
            }
        }
    });
    document.querySelectorAll('.modal .btn-secondary').forEach(btn => {
        btn.addEventListener('click', (e) => e.target.closest('.modal').style.display = 'none');
    });
    // Also attach directly in case modal is already open
    const createBtn = document.getElementById('create-folder-btn');
    console.log('create-folder-btn on load:', createBtn);
    if (createBtn && !createBtn.dataset.listenerAttached) {
        createBtn.addEventListener('click', (e) => {
            console.log('Create folder button clicked!');
            createFolder();
        });
        createBtn.dataset.listenerAttached = 'true';
    }
    document.querySelectorAll('.modal').forEach(modal => {
        modal.addEventListener('click', (e) => { if (e.target === modal) modal.style.display = 'none'; });
    });
    document.addEventListener('keydown', (e) => {
        if (e.key === 'Escape') document.querySelectorAll('.modal').forEach(m => m.style.display = 'none');
    });
    console.log('Event listeners attached');
}

function renderFolders() {
    const container = document.getElementById('folders-container');
    if (!container || !BOOT_DATA) return;
    const { folders, unassigned } = BOOT_DATA;
    container.innerHTML = folders.map(folder => folderCard(folder, unassigned)).join('');
    folders.forEach(folder => {
        const list = document.getElementById(`channel-list-${folder.name.replace(/[^a-zA-Z0-9]/g, '-')}`);
        if (list) setupDragAndDrop(list, folder);
    });
    renderFolderList(folders);
}

function folderCard(folder, unassigned) {
    const safeId = folder.name.replace(/[^a-zA-Z0-9]/g, '-');
    const channelsHtml = folder.channels.map(ch => channelItem(ch, folder.name)).join('');
    const unassignedCount = unassigned.filter(c => c.country_code === folder.country_code).length;
    return `
        <div class="folder-card" data-folder="${folder.name}" data-country="${folder.country_code}">
            <div class="folder-header">
                <div>
                    <div class="folder-title">${escapeHtml(folder.name)}</div>
                    <div class="folder-meta">
                        <span>${folder.country_code}</span>
                        <span>${folder.channels.length} channels</span>
                        <span>Next: ${folder.next_number}</span>
                    </div>
                </div>
                <div class="folder-actions">
                    <button class="btn-secondary btn-sm" onclick="renameFolder('${escapeJs(folder.name)}', '${folder.country_code}')">Rename</button>
                    <button class="btn-secondary btn-sm" onclick="deleteFolder('${escapeJs(folder.name)}', '${folder.country_code}')">Delete</button>
                </div>
            </div>
            <ol id="channel-list-${safeId}" class="channel-list" data-folder="${escapeJs(folder.name)}" data-country="${folder.country_code}">
                ${channelsHtml}
            </ol>
            <div class="folder-footer">
                <button class="btn-secondary btn-sm" onclick="showUnassigned('${folder.country_code}')">
                    + Add from unassigned (${unassignedCount})
                </button>
            </div>
        </div>
    `;
}

function channelItem(ch, folderName) {
    const num = ch.channel_number ? ch.channel_number : '\u2014';
    return `
        <li class="channel-item" draggable="true" data-channel-id="${ch.id}" data-folder="${escapeJs(folderName)}">
            <span class="channel-number">${num}</span>
            <span class="channel-name">${escapeHtml(ch.name)}</span>
            <span class="channel-country">${ch.country_code || '\u2014'}</span>
            <div class="channel-actions">
                <button class="btn-secondary btn-sm" onclick="moveChannel('${ch.id}', '${escapeJs(folderName)}', '${ch.country_code}')">Move</button>
                <button class="btn-secondary btn-sm" onclick="removeFromFolder('${ch.id}', '${escapeJs(folderName)}')">Remove</button>
            </div>
        </li>
    `;
}

function renderFolderList(folders) {
    const list = document.getElementById('folder-list');
    if (!list) return;
    list.innerHTML = folders.map(f => `<li data-folder="${escapeJs(f.name)}" data-country="${f.country_code}">${escapeHtml(f.name)} (${f.country_code})</li>`).join('');
}

function setupDragAndDrop(list, folder) {
    let dragged = null;
    list.addEventListener('dragstart', (e) => {
        const item = e.target.closest('.channel-item');
        if (!item) return;
        dragged = item;
        item.classList.add('dragging');
        e.dataTransfer.effectAllowed = 'move';
    });
    list.addEventListener('dragend', () => {
        if (dragged) dragged.classList.remove('dragging');
        dragged = null;
        list.querySelectorAll('.drag-over').forEach(el => el.classList.remove('drag-over'));
    });
    list.addEventListener('dragover', (e) => {
        e.preventDefault();
        e.dataTransfer.dropEffect = 'move';
        const item = e.target.closest('.channel-item');
        if (item && item !== dragged) {
            list.querySelectorAll('.drag-over').forEach(el => el.classList.remove('drag-over'));
            item.classList.add('drag-over');
        }
    });
    list.addEventListener('dragleave', (e) => {
        if (!list.contains(e.relatedTarget)) {
            list.querySelectorAll('.drag-over').forEach(el => el.classList.remove('drag-over'));
        }
    });
    list.addEventListener('drop', (e) => {
        e.preventDefault();
        list.querySelectorAll('.drag-over').forEach(el => el.classList.remove('drag-over'));
        const target = e.target.closest('.channel-item');
        if (!target || !dragged || target === dragged) return;
        const draggedId = dragged.dataset.channelId;
        const targetId = target.dataset.channelId;
        moveChannelAfter(draggedId, targetId, folder.name);
    });
}

async function moveChannelAfter(draggedId, targetId, folderName) {
    try {
        const res = await fetch('/ui/sports-extra/bulk-move', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ channel_ids: [draggedId], folder: folderName, after_id: targetId })
        });
        const data = await res.json();
        if (data.ok) {
            showToast('Reordered');
            refreshFolders();
        } else {
            showToast(data.reason || 'Failed to reorder');
        }
    } catch (e) {
        showToast('Error: ' + e.message);
    }
}

function escapeHtml(text) {
    const div = document.createElement('div');
    div.textContent = text;
    return div.innerHTML;
}

function escapeJs(text) {
    return text.replace(/'/g, "\\'").replace(/"/g, '\\"');
}

function showToast(message) {
    const toast = document.getElementById('toast');
    if (toast) {
        toast.textContent = message;
        toast.style.display = 'block';
        setTimeout(() => toast.style.display = 'none', 3000);
    }
}

function showUnassigned(countryCode) {
    const modal = document.getElementById('unassigned-modal');
    const list = document.getElementById('unassigned-list');
    if (!modal || !list || !BOOT_DATA) return;
    const channels = BOOT_DATA.unassigned.filter(c => c.country_code === countryCode);
    list.innerHTML = channels.map(ch => `
        <div class="unassigned-channel">
            <input type="checkbox" value="${ch.id}" />
            <span class="channel-name">${escapeHtml(ch.name)}</span>
            <span class="channel-country">${ch.country_code}</span>
        </div>
    `).join('');
    modal.style.display = 'flex';
}

function closeModal(id) {
    document.getElementById(id)?.style.display = 'none';
}

async function createFolder() {
    const name = document.getElementById('new-folder-name')?.value?.trim();
    if (!name) return showToast('Folder name required');
    console.log('Creating folder:', name);
    try {
        const res = await fetch('/ui/sports-extra/folder', {
            method: 'POST',
            credentials: 'include',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ folder: name })
        });
        console.log('Response status:', res.status);
        const data = await res.json();
        console.log('Response data:', data);
        if (data.ok) {
            showToast(`Created folder: ${name}`);
            closeModal('new-folder-modal');
            document.getElementById('new-folder-name').value = '';
            refreshFolders();
        } else {
            showToast(data.reason || 'Failed to create folder');
        }
    } catch (e) {
        console.error('Create folder error:', e);
        showToast('Error: ' + e.message);
    }
}

async function renameFolder(oldName, country) {
    const newName = prompt(`Rename "${oldName}" to:`, oldName);
    if (!newName || newName === oldName) return;
    try {
        const res = await fetch('/ui/sports-extra/folder', {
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
        const res = await fetch('/ui/sports-extra/folder', {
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

async function moveChannel(channelId, fromFolder, country) {
    const target = prompt('Move channel to folder (e.g., "Premier League"):');
    if (!target) return;
    try {
        const res = await fetch('/ui/sports-extra/bulk-move', {
            method: 'POST',
            credentials: 'include',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ channel_ids: [channelId], folder: target })
        });
        const data = await res.json();
        if (data.ok) {
            showToast('Channel moved');
            refreshFolders();
        } else {
            showToast(data.reason || 'Failed to move');
        }
    } catch (e) {
        showToast('Error: ' + e.message);
    }
}

async function removeFromFolder(channelId, folderName) {
    try {
        const res = await fetch('/ui/sports-extra/bulk-move', {
            method: 'POST',
            credentials: 'include',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ channel_ids: [channelId], folder: '' })
        });
        const data = await res.json();
        if (data.ok) {
            showToast('Channel removed from folder');
            refreshFolders();
        } else {
            showToast(data.reason || 'Failed to remove');
        }
    } catch (e) {
        showToast('Error: ' + e.message);
    }
}

async function refreshFolders() {
    try {
        const res = await fetch('/ui/sports-extra/folders', {
            credentials: 'include',
        });
        const data = await res.json();
        if (data.folders) {
            BOOT_DATA.folders = data.folders;
            renderFolders();
        }
    } catch (e) {
        showToast('Failed to refresh: ' + e.message);
    }
}
"#;