//! Diagnostics page with health checks, history, and component details

use crate::diagnostics::{ComponentHealth, DiagnosticContext, SystemHealth};
use crate::state::PageView;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashMap;

#[derive(Serialize)]
struct ComponentSummary {
    name: String,
    status: ComponentHealth,
    message: String,
    duration_ms: u64,
    timestamp_ms: i64,
}

const PRODUCT_NAME: &str = "Aurelis Companion";

pub fn render(view: &PageView, diagnostics: &DiagnosticContext, _editor: bool) -> String {
    let mut h = String::new();
    h.push_str("<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">");
    h.push_str("<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">");
    h.push_str(&format!("<title>Diagnostics - {PRODUCT_NAME}</title><style>"));
    h.push_str(include_str!("status_page.css"));
    h.push_str(DIAGNOSTICS_CSS);
    h.push_str("</style></head><body><main class=\"tv-page\">");
    h.push_str(&format!("<h1>{PRODUCT_NAME} - Diagnostics</h1>"));
    h.push_str("<nav class=\"nav-tabs\"><a href=\"./\" class=\"nav-tab\">System Status</a><a href=\"lineup\" class=\"nav-tab\">Channels</a><a href=\"sports-extra\" class=\"nav-tab\">Sports Extra</a><a href=\"diagnostics\" class=\"nav-tab active\">Diagnostics</a><a href=\"sources\" class=\"nav-tab\">Sources</a><a href=\"ai-models\" class=\"nav-tab\">AI models</a></nav>");

    h.push_str("<div class=\"tv-layout\">");
    h.push_str("<aside class=\"tv-side\">");
    h.push_str("<h3>Quick Actions</h3>");
    h.push_str("<button id=\"refresh-btn\" class=\"btn-primary\" style=\"width:100%;margin-bottom:8px;\">Refresh Now</button>");
    h.push_str("<button id=\"export-btn\" class=\"btn-secondary\" style=\"width:100%;margin-bottom:8px;\">Export JSON</button>");
    h.push_str("<button id=\"startup-btn\" class=\"btn-secondary\" style=\"width:100%;margin-bottom:8px;\">Run Startup Validation</button>");
    h.push_str("<div class=\"status-summary\" id=\"overall-status\"></div>");
    h.push_str("</aside>");

    h.push_str("<section class=\"tv-main\">");
    h.push_str("<div class=\"tv-head\"><h2>System Health</h2></div>");
    h.push_str("<div id=\"health-cards\" class=\"health-grid\"></div>");

    h.push_str("<div class=\"tv-head\"><h2>Component Checks</h2></div>");
    h.push_str("<div id=\"components-table\" class=\"components-table\"></div>");

    h.push_str("<div class=\"tv-head\"><h2>History (last 50)</h2></div>");
    h.push_str("<div id=\"history-table\" class=\"history-table\"></div>");
    h.push_str("</section></div>");

    // Component detail modal
    h.push_str("<div id=\"component-modal\" class=\"modal\" style=\"display:none;\">");
    h.push_str("<div class=\"modal-content modal-large\">");
    h.push_str("<h3 id=\"component-modal-title\">Component Details</h3>");
    h.push_str("<pre id=\"component-modal-body\" class=\"json-output\"></pre>");
    h.push_str("<button class=\"btn-primary\" onclick=\"closeModal('component-modal')\">Close</button>");
    h.push_str("</div></div>");

    h.push_str("<div id=\"toast\" class=\"toast\" role=\"status\" aria-live=\"polite\"></div></main>");

    // Script data - empty initially, populated via API calls
    let data = json!({});
    h.push_str("<script>const BOOT=");
    h.push_str(&script_json(&data));
    h.push_str(";</script><script>");
    h.push_str(DIAGNOSTICS_JS);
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

const DIAGNOSTICS_CSS: &str = r#"
/* Diagnostics specific styles */
.health-grid {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(280px, 1fr));
    gap: 16px;
    padding: 16px;
}

.health-card {
    background: var(--card);
    border: 1px solid var(--border);
    border-radius: 8px;
    padding: 16px;
    transition: border-color 0.2s;
}

.health-card.healthy { border-left: 4px solid #10b981; }
.health-card.degraded { border-left: 4px solid #f59e0b; }
.health-card.unhealthy { border-left: 4px solid #ef4444; }
.health-card.unknown { border-left: 4px solid #6b7280; }

.health-card-header {
    display: flex;
    justify-content: space-between;
    align-items: center;
    margin-bottom: 8px;
}

.health-card-title {
    font-weight: 600;
    font-size: 1rem;
}

.health-status {
    padding: 4px 12px;
    border-radius: 9999px;
    font-size: 0.75rem;
    font-weight: 600;
    text-transform: uppercase;
}

.health-status.healthy { background: #10b98120; color: #10b981; }
.health-status.degraded { background: #f59e0b20; color: #f59e0b; }
.health-status.unhealthy { background: #ef444420; color: #ef4444; }
.health-status.unknown { background: #6b728020; color: #6b7280; }

.health-card-meta {
    font-size: 0.85rem;
    color: var(--muted-foreground);
    margin-top: 8px;
}

.components-table, .history-table {
    padding: 16px;
    overflow-x: auto;
}

table {
    width: 100%;
    border-collapse: collapse;
    font-size: 0.85rem;
}

th, td {
    padding: 10px 12px;
    text-align: left;
    border-bottom: 1px solid var(--border);
}

th {
    font-weight: 600;
    color: var(--muted-foreground);
    background: var(--muted);
    position: sticky;
    top: 0;
}

tr:hover td {
    background: var(--muted);
}

.status-badge {
    padding: 2px 8px;
    border-radius: 9999px;
    font-size: 0.7rem;
    font-weight: 600;
    text-transform: uppercase;
}

.status-badge.healthy { background: #10b98120; color: #10b981; }
.status-badge.degraded { background: #f59e0b20; color: #f59e0b; }
.status-badge.unhealthy { background: #ef444420; color: #ef4444; }
.status-badge.unknown { background: #6b728020; color: #6b7280; }

.timestamp {
    font-family: monospace;
    font-size: 0.75rem;
    color: var(--muted-foreground);
}

.duration {
    font-family: monospace;
    font-size: 0.75rem;
    color: var(--muted-foreground);
}

.component-name {
    font-weight: 500;
    cursor: pointer;
    color: var(--accent);
}

.component-name:hover {
    text-decoration: underline;
}

.json-output {
    background: var(--background);
    border: 1px solid var(--border);
    border-radius: 4px;
    padding: 16px;
    overflow: auto;
    max-height: 60vh;
    font-family: monospace;
    font-size: 0.8rem;
    white-space: pre-wrap;
    word-break: break-word;
}

.status-summary {
    padding: 12px;
    border-radius: 8px;
    margin-top: 16px;
    text-align: center;
    font-weight: 600;
}

.status-summary.healthy { background: #10b98120; color: #10b981; }
.status-summary.degraded { background: #f59e0b20; color: #f59e0b; }
.status-summary.unhealthy { background: #ef444420; color: #ef4444; }
.status-summary.unknown { background: #6b728020; color: #6b7280; }

#overall-status {
    min-height: 60px;
}

.modal-large {
    max-width: 800px;
    width: 95%;
}
"#;

const DIAGNOSTICS_JS: &str = r#"
// Diagnostics page JavaScript
let BOOT_DATA = null;
let refreshInterval = null;

document.addEventListener('DOMContentLoaded', () => {
    BOOT_DATA = BOOT;
    setupEventListeners();
    loadAll();
    startAutoRefresh();
});

function setupEventListeners() {
    document.getElementById('refresh-btn')?.addEventListener('click', loadAll);
    document.getElementById('export-btn')?.addEventListener('click', exportJson);
    document.getElementById('startup-btn')?.addEventListener('click', runStartupValidation);

    document.querySelectorAll('.modal .btn-primary, .modal .btn-secondary').forEach(btn => {
        btn.addEventListener('click', (e) => e.target.closest('.modal').style.display = 'none');
    });

    document.querySelectorAll('.modal').forEach(modal => {
        modal.addEventListener('click', (e) => {
            if (e.target === modal) modal.style.display = 'none';
        });
    });

    document.addEventListener('keydown', (e) => {
        if (e.key === 'Escape') {
            document.querySelectorAll('.modal').forEach(m => m.style.display = 'none');
        }
    });
}

function startAutoRefresh() {
    if (refreshInterval) clearInterval(refreshInterval);
    refreshInterval = setInterval(loadAll, 30000); // 30 seconds
}

async function loadAll() {
    try {
        await Promise.all([
            loadHealth(),
            loadComponents(),
            loadHistory()
        ]);
    } catch (e) {
        showToast('Failed to load: ' + e.message);
    }
}

async function loadHealth() {
    try {
        const res = await fetch('/v1/diagnostics', { credentials: 'include' });
        const data = await res.json();
        renderHealth(data);
        renderOverallStatus(data.status);
    } catch (e) {
        showToast('Health check failed: ' + e.message);
    }
}

async function loadComponents() {
    try {
        const res = await fetch('/v1/diagnostics', { credentials: 'include' });
        const data = await res.json();
        renderComponents(data.checks || []);
    } catch (e) {
        showToast('Components load failed: ' + e.message);
    }
}

async function loadHistory() {
    try {
        const res = await fetch('/v1/diagnostics/history', { credentials: 'include' });
        const data = await res.json();
        renderHistory(data.checks || []);
    } catch (e) {
        showToast('History load failed: ' + e.message);
    }
}

function renderHealth(data) {
    const container = document.getElementById('health-cards');
    if (!container) return;

    const cards = [
        { key: 'version', label: 'Version', value: data.version || '—' },
        { key: 'uptime', label: 'Uptime', value: formatUptime(data.uptime_ms || 0) },
        { key: 'checks', label: 'Total Checks', value: (data.checks || []).length },
        { key: 'healthy', label: 'Healthy', value: (data.checks || []).filter(c => c.status === 'healthy').length },
        { key: 'degraded', label: 'Degraded', value: (data.checks || []).filter(c => c.status === 'degraded').length },
        { key: 'unhealthy', label: 'Unhealthy', value: (data.checks || []).filter(c => c.status === 'unhealthy').length },
    ];

    container.innerHTML = cards.map(card => `
        <div class="health-card ${data.status}">
            <div class="health-card-header">
                <span class="health-card-title">${card.label}</span>
                <span class="health-status ${card.key === 'healthy' ? 'healthy' : card.key === 'degraded' ? 'degraded' : card.key === 'unhealthy' ? 'unhealthy' : ''}">${card.value}</span>
            </div>
            <div class="health-card-meta">${card.value}</div>
        </div>
    `).join('');
}

function renderOverallStatus(status) {
    const el = document.getElementById('overall-status');
    if (!el) return;
    const labels = {
        healthy: 'System Healthy',
        degraded: 'System Degraded',
        unhealthy: 'System Unhealthy',
        unknown: 'Status Unknown'
    };
    el.className = 'status-summary ' + status;
    el.textContent = labels[status] || status;
}

function renderComponents(checks) {
    const container = document.getElementById('components-table');
    if (!container) return;

    container.innerHTML = `
        <table>
            <thead>
                <tr>
                    <th>Component</th>
                    <th>Status</th>
                    <th>Message</th>
                    <th>Duration</th>
                    <th>Timestamp</th>
                </tr>
            </thead>
            <tbody>
                ${checks.map(check => `
                    <tr>
                        <td><span class="component-name" onclick="showComponent('${escapeJs(check.name)}')">${escapeHtml(check.name)}</span></td>
                        <td><span class="status-badge ${check.status}">${check.status}</span></td>
                        <td>${escapeHtml(check.message)}</td>
                        <td class="duration">${check.duration_ms} ms</td>
                        <td class="timestamp">${formatTimestamp(check.timestamp_ms)}</td>
                    </tr>
                `).join('')}
            </tbody>
        </table>
    `;
}

function renderHistory(checks) {
    const container = document.getElementById('history-table');
    if (!container) return;

    container.innerHTML = `
        <table>
            <thead>
                <tr>
                    <th>Component</th>
                    <th>Status</th>
                    <th>Message</th>
                    <th>Duration</th>
                    <th>Timestamp</th>
                </tr>
            </thead>
            <tbody>
                ${checks.map(check => `
                    <tr>
                        <td><span class="component-name" onclick="showComponent('${escapeJs(check.name)}')">${escapeHtml(check.name)}</span></td>
                        <td><span class="status-badge ${check.status}">${check.status}</span></td>
                        <td>${escapeHtml(check.message)}</td>
                        <td class="duration">${check.duration_ms} ms</td>
                        <td class="timestamp">${formatTimestamp(check.timestamp_ms)}</td>
                    </tr>
                `).join('')}
            </tbody>
        </table>
    `;
}

function showComponent(name) {
    const modal = document.getElementById('component-modal');
    const title = document.getElementById('component-modal-title');
    const body = document.getElementById('component-modal-body');
    if (!modal || !title || !body) return;

    title.textContent = 'Component: ' + name;

    // Fetch component details
    fetch('/v1/diagnostics/' + encodeURIComponent(name))
        .then(res => res.json())
        .then(data => {
            body.textContent = JSON.stringify(data, null, 2);
            modal.style.display = 'flex';
        })
        .catch(e => {
            body.textContent = 'Error: ' + e.message;
            modal.style.display = 'flex';
        });
}

async function exportJson() {
    try {
        const [healthRes, historyRes] = await Promise.all([
            fetch('/v1/diagnostics', { credentials: 'include' }),
            fetch('/v1/diagnostics/history', { credentials: 'include' })
        ]);
        const health = await healthRes.json();
        const history = await historyRes.json();
        const data = { health, history, exported_at: new Date().toISOString() };
        const blob = new Blob([JSON.stringify(data, null, 2)], { type: 'application/json' });
        const url = URL.createObjectURL(blob);
        const a = document.createElement('a');
        a.href = url;
        a.download = 'diagnostics-' + Date.now() + '.json';
        a.click();
        URL.revokeObjectURL(url);
        showToast('Exported diagnostics.json');
    } catch (e) {
        showToast('Export failed: ' + e.message);
    }
}

async function runStartupValidation() {
    showToast('Running startup validation...');
    try {
        const res = await fetch('/v1/diagnostics', { method: 'GET', credentials: 'include' });
        const data = await res.json();
        showToast('Startup validation check complete: ' + data.status);
        loadAll();
    } catch (e) {
        showToast('Validation failed: ' + e.message);
    }
}

function formatUptime(ms) {
    const sec = Math.floor(ms / 1000);
    const min = Math.floor(sec / 60);
    const hr = Math.floor(min / 60);
    const day = Math.floor(hr / 24);
    if (day > 0) return `${day}d ${hr % 24}h ${min % 60}m`;
    if (hr > 0) return `${hr}h ${min % 60}m ${sec % 60}s`;
    if (min > 0) return `${min}m ${sec % 60}s`;
    return `${sec}s`;
}

function formatTimestamp(ms) {
    if (!ms) return '—';
    const d = new Date(ms);
    return d.toLocaleString();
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

function closeModal(id) {
    document.getElementById(id)?.style.display = 'none';
}
"#;