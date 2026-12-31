//! What the Companion's pages share (escaping, sizes, ages, who may press a button) and the channel
//! spreadsheet. The Overview is `overview_page`, the frame round every page `page_shell`. Every URL is
//! relative so it works under Home Assistant's ingress path prefix.

use crate::page_shell::{self, Tab};
use crate::state::PageView;

pub const PRODUCT_NAME: &str = "Aurelis Companion";

pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

/// Whether a request may see the pairing code and press Unpair: it came through Home Assistant's
/// ingress (peer 172.30.32.2 AND an `X-Ingress-Path` header, which a LAN client could forge but
/// cannot make come from that address) or from this machine itself.
pub fn is_operator(peer: Option<std::net::IpAddr>, has_ingress_header: bool) -> bool {
    peer.is_some_and(|ip| ip.to_canonical().is_loopback()) || is_ingress(peer, has_ingress_header)
}

pub fn is_ingress(peer: Option<std::net::IpAddr>, has_ingress_header: bool) -> bool {
    has_ingress_header && peer.map(|ip| ip.to_canonical()) == Some(std::net::Ipv4Addr::new(172, 30, 32, 2).into())
}

/// Allows editing channel lineups from Home Assistant Ingress or the local private network.
pub fn is_lineup_editor(peer: Option<std::net::IpAddr>, has_ingress_header: bool) -> bool {
    if is_operator(peer, has_ingress_header) {
        return true;
    }
    match peer.map(|p| p.to_canonical()) {
        Some(std::net::IpAddr::V4(ip)) => ip.is_private() || ip.is_loopback(),
        Some(std::net::IpAddr::V6(ip)) => ip.is_loopback(),
        None => false,
    }
}

pub const CODE_HIDDEN: &str = "Pairing code hidden on the network. Open this page from Home Assistant, or read it with `docker logs`.";

pub use crate::overview_page::render;

fn sports_folder_label(folder: &str) -> String {
    folder.replace("::", " / ")
}

/// Stable, HTML-safe anchor id for a channel row (used to scroll back after Save/Move).
pub fn row_anchor_id(channel_id: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(channel_id.as_bytes());
    let mut out = String::with_capacity(19);
    out.push_str("ch-");
    for b in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Compact pagination window: always includes first, last, and `current - 2 ..= current + 2`.
fn windowed_pages(current: usize, total: usize) -> Vec<Option<usize>> {
    if total <= 9 {
        return (1..=total).map(Some).collect();
    }
    let mut pages = Vec::new();
    let start = current.saturating_sub(2).max(2);
    let end = (current + 2).min(total - 1);
    pages.push(Some(1));
    if start > 2 {
        pages.push(None);
    }
    for p in start..=end {
        pages.push(Some(p));
    }
    if end < total - 1 {
        pages.push(None);
    }
    pages.push(Some(total));
    pages
}

fn render_country_dropdown(
    out: &mut String,
    attributes: &str,
    countries: &std::collections::BTreeSet<String>,
    selected: &str,
    empty_label: &str,
) {
    out.push_str(&format!("<select aria-label=\"Country\" {attributes}><option value=\"\">{empty_label}</option>"));
    if !selected.is_empty() && !countries.contains(selected) {
        let selected = escape(selected);
        out.push_str(&format!("<option value=\"{selected}\" selected>{selected}</option>"));
    }
    for country in countries {
        let selected = if country == selected { " selected" } else { "" };
        let country = escape(country);
        out.push_str(&format!("<option value=\"{country}\"{selected}>{country}</option>"));
    }
    out.push_str("</select>");
}

fn render_sports_folder_dropdown(out: &mut String, index: usize, selected: &str, automatic_label: &str) {
    out.push_str(&format!(
        "<select aria-label=\"Sports Extra folder\" form=\"rows_form\" class=\"sports-folder-input\" name=\"sports_extra_group__{index}\"><option value=\"\">{}</option>",
        escape(automatic_label),
    ));
    if !selected.is_empty() {
        out.push_str(&format!("<option value=\"{}\" selected>{}</option>", escape(selected), escape(&sports_folder_label(selected))));
    }
    out.push_str("</select>");
}

/// A category's name for the drop-down: a household category's own name, else the built-in label.
fn category_name(key: &str) -> String {
    HOUSEHOLD_NAMES.with(|n| n.borrow().iter().find(|(k, _)| k == key).map(|(_, name)| name.clone()))
        .unwrap_or_else(|| crate::lineup::group_label(key).to_owned())
}

thread_local! {
    static HOUSEHOLD_NAMES: std::cell::RefCell<Vec<(String, String)>> = const { std::cell::RefCell::new(Vec::new()) };
    /// The household's folders as (category, path), set while a page renders.
    static HOUSEHOLD_FOLDERS: std::cell::RefCell<Vec<(String, String)>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn render_group_dropdown(
    out: &mut String,
    form: &str,
    name_suffix: &str,
    selected: Option<&str>,
    selected_folder: Option<&str>,
    automatic: &str,
    sports_folders: &std::collections::BTreeSet<String>,
    include_sports_folders: bool,
) {
    let selected_folder = selected_folder.filter(|folder| !folder.is_empty());
    let household = HOUSEHOLD_FOLDERS.with(|h| h.borrow().clone());
    let keys = selected.map(|value| {
        value.split(',').filter_map(crate::lineup::aurelis_group_key).collect::<Vec<_>>().join(",")
    }).unwrap_or_default();
    out.push_str(&format!("<select {form} name=\"aurelis_group{name_suffix}\" aria-label=\"Aurelis group\">"));
    out.push_str(&format!("<option value=\"\"{}>{}</option>",
        if keys.is_empty() && selected_folder.is_none() { " selected" } else { "" }, escape(automatic)));
    if keys.contains(',') {
        out.push_str(&format!("<option value=\"{}\" selected>Keep current groups</option>", escape(&keys)));
    }
    for &(key, label) in crate::lineup::AURELIS_GROUPS {
        let selected = if key == keys && selected_folder.is_none() { " selected" } else { "" };
        out.push_str(&format!("<option value=\"{key}\"{selected}>{label}</option>"));
    }
    // Every category's own folders (owner, 11 Dec 2026: "sub folders cant be selected as an aurelis
    // group"). Few, so every drop-down lists them; Sports Extra's provider folders follow below.
    let mut listed_selected = false;
    let mut last_category = String::new();
    for (category, path) in household.iter().filter(|(c, _)| c != "SPORT_EXTRA" || !include_sports_folders) {
        if *category != last_category {
            if !last_category.is_empty() { out.push_str("</optgroup>"); }
            out.push_str(&format!("<optgroup label=\"{} folders\">", escape(&category_name(category))));
            last_category = category.clone();
        }
        let chosen = keys == *category && selected_folder == Some(path.as_str());
        listed_selected |= chosen;
        out.push_str(&format!("<option value=\"{}::{}\"{}>{}</option>",
            escape(category), escape(path), if chosen { " selected" } else { "" }, escape(&path.replace("::", " / "))));
    }
    if !last_category.is_empty() { out.push_str("</optgroup>"); }
    if include_sports_folders && !sports_folders.is_empty() {
        out.push_str("<optgroup label=\"Sports Extra folders\">");
        for folder in sports_folders {
            let selected = if selected_folder == Some(folder.as_str()) { " selected" } else { "" };
            out.push_str(&format!("<option value=\"SPORT_EXTRA::{}\"{selected}>{}</option>",
                escape(folder), escape(&sports_folder_label(folder))));
        }
        out.push_str("</optgroup>");
    } else if let Some(folder) = selected_folder.filter(|_| !listed_selected) {
        // Keep the channel's current folder selected without repeating every provider folder per row.
        let category = if keys.is_empty() || keys.contains(',') { "SPORT_EXTRA" } else { keys.as_str() };
        out.push_str(&format!(
            "<option value=\"{}::{}\" selected>{} / {}</option>",
            escape(category), escape(folder),
            escape(&category_name(category)), escape(&sports_folder_label(folder))
        ));
    }
    out.push_str("</select>");
}

pub fn render_lineup(
    view: &PageView,
    lineup: &crate::lineup::LineupStore,
    operator: bool,
    query: &crate::lineup::ChannelQuery,
) -> String {
    render_lineup_with_flash(view, lineup, operator, query, None)
}

pub fn render_lineup_with_flash(
    view: &PageView,
    lineup: &crate::lineup::LineupStore,
    operator: bool,
    query: &crate::lineup::ChannelQuery,
    flash: Option<&crate::state::FlashNotice>,
) -> String {
    let mut h = page_shell::open(Tab::Channels, "", "wide");
    h.push_str(&page_shell::heading("Channels", "", &page_shell::channel_views(true)));

    if let Some(notice) = flash {
        let (cls, role) = match notice.kind {
            crate::state::FlashKind::Success => ("notice ok", "status"),
            crate::state::FlashKind::Error => ("notice err", "alert"),
        };
        h.push_str(&format!("<div class=\"{cls}\" role=\"{role}\">{}</div>", escape(&notice.message)));
    }

    let mut channels = lineup.get_channels();
    let total_count = channels.len();
    let overrides_count = lineup.overrides_count();
    let country_val = query.country.as_deref().map(str::trim).filter(|value| !value.is_empty())
        .map(|value| crate::lineup::dial_country(Some(value))).unwrap_or_default();
    let groups = lineup.household_groups();
    HOUSEHOLD_FOLDERS.with(|h| {
        let mut all: Vec<(String, String)> = groups.folders.iter()
            .filter(|f| !crate::lineup::is_adult_group(&f.path))
            .map(|f| (f.category.clone(), f.path.clone())).collect();
        all.sort_by(|a, b| (a.0.as_str(), a.1.to_lowercase()).cmp(&(b.0.as_str(), b.1.to_lowercase())));
        all.dedup();
        *h.borrow_mut() = all;
    });
    HOUSEHOLD_NAMES.with(|n| *n.borrow_mut() = groups.categories.iter().map(|c| (c.key.clone(), c.name.clone())).collect());

    let mut countries = std::collections::BTreeSet::new();
    let mut categories = std::collections::BTreeSet::new();
    let mut sports_folders = std::collections::BTreeSet::new();
    let mut filter_sports_folders = std::collections::BTreeSet::new();
    let mut group_counts = std::collections::HashMap::<crate::lineup::DialGroup, usize>::new();
    let mut group_positions = std::collections::HashMap::new();
    for ch in &channels {
        if let Some(cc) = ch.country_code.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let normalized = crate::lineup::dial_country(Some(cc));
            if normalized != "UNKNOWN" {
                countries.insert(normalized);
            }
        }
        if let Some(g) = ch.original_genre.as_deref().or(ch.genre.as_deref()).map(str::trim).filter(|s| !s.is_empty()) {
            categories.insert(g.to_string());
        }
        if crate::lineup::resolve_aurelis_category(ch) == "Sports Extra" {
            if let Some(folder) = ch.sports_extra_group.as_deref().filter(|folder| !folder.is_empty()) {
                let matches_country = country_val.is_empty()
                    || country_val == crate::lineup::dial_country(ch.country_code.as_deref());
                for path in std::iter::once(folder).chain(folder.split_once("::").map(|(parent, _)| parent)) {
                    sports_folders.insert(path.to_owned());
                    if matches_country {
                        filter_sports_folders.insert(path.to_owned());
                    }
                }
            }
        }
        let group = crate::lineup::dial_group(ch);
        let count = group_counts.entry(group).or_default();
        *count += 1;
        group_positions.insert(ch.id.clone(), *count);
    }

    for folder in &groups.folders {
        if folder.category == "SPORT_EXTRA" && !crate::lineup::is_adult_group(&folder.path) {
            sports_folders.insert(folder.path.clone());
            if country_val.is_empty() || folder.country.as_deref() == Some(country_val.as_str()) {
                filter_sports_folders.insert(folder.path.clone());
            }
        }
    }

    if let Some(c) = query.country.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let target = crate::lineup::dial_country(Some(c));
        channels.retain(|ch| crate::lineup::dial_country(ch.country_code.as_deref()) == target);
    }
    if let Some(cat) = query.category.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        channels.retain(|ch| crate::lineup::matches_category_filter(ch, cat));
    }
    if let Some(q) = query.search.as_deref().map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty()) {
        channels.retain(|ch| crate::lineup::matches_search_filter(ch, &q));
    }
    if query.edited_only {
        channels.retain(|ch| lineup.get_override(&ch.id).is_some());
    }
    if query.hidden_only {
        channels.retain(|ch| ch.hidden == Some(true));
    }
    if query.unnumbered_only {
        channels.retain(|ch| ch.channel_number.is_none());
    }
    if query.sort.as_deref().is_none_or(str::is_empty) {
        lineup.sort_spreadsheet_lineup(&mut channels);
    } else {
        lineup.sort_channels(&mut channels, query.sort.as_deref());
    }
    // The same channel under several ids (another box keyed it differently) is one row; its
    // saves, resets and bulk changes reach every id.
    let mut twin_counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    {
        let mut lead_of: std::collections::HashMap<(crate::lineup::DialGroup, String), String> = std::collections::HashMap::new();
        channels.retain(|ch| {
            let key = (crate::lineup::dial_group(ch), crate::lineup::twin_name_key(&ch.name));
            match lead_of.get(&key) {
                Some(lead) => {
                    *twin_counts.entry(lead.clone()).or_insert(1) += 1;
                    false
                }
                None => {
                    lead_of.insert(key, ch.id.clone());
                    true
                }
            }
        });
    }

    let page_href = |p: Option<usize>| -> String {
        let mut params: Vec<String> = vec!["view=table".to_string()];
        if let Some(s) = query.search.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            params.push(format!("search={}", url_encode_query_val(s)));
        }
        if let Some(c) = query.country.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            params.push(format!("country={}", url_encode_query_val(c)));
        }
        if let Some(cat) = query.category.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            params.push(format!("category={}", url_encode_query_val(cat)));
        }
        if query.edited_only {
            params.push("edited=true".to_string());
        }
        if query.hidden_only {
            params.push("hidden=true".to_string());
        }
        if query.unnumbered_only {
            params.push("unnumbered=true".to_string());
        }
        if let Some(sort) = query.sort.as_deref().filter(|s| !s.is_empty()) {
            params.push(format!("sort={}", url_encode_query_val(sort)));
        }
        if let Some(page_num) = p {
            params.push(format!("page={page_num}"));
        }
        format!("lineup?{}", params.join("&"))
    };

    const PER_PAGE: usize = 100;
    let total = channels.len();
    let total_pages = total.div_ceil(PER_PAGE).max(1);
    let current_page = query.page.unwrap_or(1).clamp(1, total_pages);
    let current_redirect = page_href(if current_page > 1 { Some(current_page) } else { None });

    h.push_str("<section class=\"lineup-tools\"><h2>Spreadsheet view</h2>");
    h.push_str("<p><strong>For bulk changes and backups.</strong> To order channels and see them as the televisions do, use <a href=\"lineup\">Channels</a>.</p>");
    h.push_str("<p>Manage household channel assignments, permanent country/category moves, and dial numbers across all Aurelis TV boxes.</p>");
    h.push_str("<div class=\"stats-row\">");
    h.push_str(&format!("<span class=\"stat-chip\">Channels reported: <strong>{}</strong></span>", grouped(total_count as u64)));
    h.push_str(&format!("<span class=\"stat-chip\">Active overrides: <strong>{}</strong></span>", grouped(overrides_count as u64)));
    h.push_str(&format!("<span class=\"stat-chip\">Matching filter: <strong>{}</strong></span>", grouped(total as u64)));
    h.push_str("</div>");

    if !view.devices.is_empty() {
        let mut devices = view.devices.iter().collect::<Vec<_>>();
        devices.sort_by_key(|device| std::cmp::Reverse(device.last_seen_ms));
        h.push_str("<div class=\"sync-strip\" aria-label=\"TV lineup sync status\">");
        h.push_str("<span class=\"job-meta\">TV sync:</span>");
        for device in devices {
            let (cls, state_label, suffix) = match (device.synced_lineup_etag.as_deref(), device.last_lineup_sync_ms) {
                (Some(etag), Some(ts)) if etag == view.lineup_etag => (
                    "done",
                    "Up to date",
                    format!(" · {} ago", age(view.now_ms, ts.max(0) as u64)),
                ),
                (Some(_), Some(ts)) => (
                    "pending",
                    "Pending",
                    format!(" · {} ago", age(view.now_ms, ts.max(0) as u64)),
                ),
                _ => ("pending", "Not synced", String::new()),
            };
            h.push_str(&format!(
                "<span class=\"sync-chip\"><strong>{}</strong><span class=\"badge {cls}\">{state_label}</span><span class=\"job-meta\">{suffix}</span></span>",
                escape(&device.name),
            ));
        }
        h.push_str("</div>");
    }

    if operator {
        h.push_str("<datalist id=\"sports-folder-list\">");
        for folder in &sports_folders {
            h.push_str(&format!("<option value=\"{}\">", escape(folder)));
        }
        h.push_str("</datalist>");
        h.push_str("<details style=\"margin-top: 0.75rem;\"><summary>Auto-Assign Dial Numbers by Aurelis Group</summary>");
        h.push_str("<form method=\"post\" action=\"ui/assign_numbers\" style=\"margin-top: 0.5rem;\">");
        h.push_str(&format!("<input type=\"hidden\" name=\"redirect_to\" value=\"{}\">", escape(&current_redirect)));
        h.push_str("<fieldset><legend>Group Numbering Plan</legend>");
        let country = query.country.as_deref().unwrap_or_default();
        h.push_str("<label>Country ");
        render_country_dropdown(&mut h, "name=\"country_code\"", &countries, country, "All countries");
        h.push_str("</label>");
        let filter = query.category.as_deref().unwrap_or_default();
        let dial_folder = filter.strip_prefix("SPORT_EXTRA::").filter(|folder| sports_folders.contains(*folder));
        let dial_group = if dial_folder.is_some() {
            Some("SPORT_EXTRA")
        } else {
            crate::lineup::aurelis_group_key(filter.strip_prefix("AURELIS::").unwrap_or(filter))
        };
        h.push_str("<label>Aurelis group");
        render_group_dropdown(&mut h, "", "", dial_group, dial_folder, "Each group separately", &sports_folders, true);
        h.push_str("</label>");
        h.push_str("<label>Order <select name=\"order\">");
        for &(key, label) in crate::lineup::ASSIGN_ORDERS {
            h.push_str(&format!("<option value=\"{key}\">{}</option>", escape(label)));
        }
        h.push_str("</select></label>");
        h.push_str("<label>Start #: <input type=\"number\" name=\"start_number\" placeholder=\"usual\" title=\"Blank: 101 in GB and IE, 1 elsewhere; Sports Extra from 2000 in every country, one run across its folders\" size=\"7\"></label> ");
        h.push_str("<label><input type=\"checkbox\" name=\"overwrite\" value=\"true\"> Overwrite existing numbers</label> ");
        h.push_str("<button type=\"submit\" class=\"btn-save\">Auto-Assign Numbers</button>");
        h.push_str("<small>Keep the current order renumbers without moving anything. Name A to Z re-sorts the whole group.</small>");
        h.push_str("</fieldset></form></details>");

        h.push_str("<details style=\"margin-top: 0.5rem;\"><summary>Add / Move Channel Override by ID</summary>");
        h.push_str("<form method=\"post\" action=\"ui/save_channel_override\" style=\"margin-top: 0.5rem;\">");
        h.push_str(&format!("<input type=\"hidden\" name=\"redirect_to\" value=\"{}\">", escape(&current_redirect)));
        h.push_str("<fieldset><legend>Manual Placement Override</legend>");
        h.push_str("<label>Channel ID: <input type=\"text\" name=\"channel_id\" required placeholder=\"channel id\"></label> ");
        h.push_str("<label>Name: <input type=\"text\" name=\"display_name\" placeholder=\"Display Name\"></label> ");
        h.push_str("<label>Country ");
        render_country_dropdown(&mut h, "name=\"country_code\"", &countries, "", "Automatic");
        h.push_str("</label> ");
        h.push_str("<label>Aurelis group ");
        render_group_dropdown(&mut h, "", "", None, None, "Automatic", &sports_folders, true);
        h.push_str("</label>");
        h.push_str("<label>Number: <input type=\"number\" name=\"channel_number\" placeholder=\"101\" size=\"5\"></label> ");
        h.push_str("<label>Channel logo URL <input type=\"url\" name=\"logo_url\" placeholder=\"Provider logo\"></label>");
        h.push_str("<label><input type=\"checkbox\" name=\"hidden\" value=\"true\"> Hide</label> ");
        h.push_str("<button type=\"submit\" class=\"btn-save\">Save Override</button>");
        h.push_str("</fieldset></form></details>");

        h.push_str("<details style=\"margin-top: 0.5rem;\"><summary>Backup &amp; Restore Overrides (JSON)</summary>");
        h.push_str("<div class=\"import-box\">");
        h.push_str(&format!(
            "<div><a href=\"ui/export_overrides\" class=\"btn-secondary\">Export Overrides JSON ({overrides_count})</a></div>"
        ));
        h.push_str("<form method=\"post\" action=\"ui/import_overrides\" class=\"import-box\">");
        h.push_str(&format!("<input type=\"hidden\" name=\"redirect_to\" value=\"{}\">", escape(&current_redirect)));
        h.push_str("<label>Paste exported overrides JSON<textarea name=\"overrides_json\" rows=\"4\" placeholder='{ \"version\": 1, \"overrides\": [...] }'></textarea></label>");
        h.push_str("<div class=\"import-controls\">");
        h.push_str("<label>Import mode <select name=\"import_mode\"><option value=\"merge\">Merge with existing overrides</option><option value=\"replace\">Replace all existing overrides</option></select></label>");
        h.push_str("<button type=\"submit\" class=\"btn-save\">Import Overrides</button>");
        h.push_str("</div></form></div></details>");
        // The starter list: names, categories, countries and dial numbers only — the arbiter's
        // starting point on every television, beneath each box's own edits.
        let starter_state = starter_state_text(view.starter_saved, view.now_ms);
        h.push_str(&format!("<details id=\"starter-list\" class=\"starter-list\"{}><summary>Starter channel list — {}</summary>", if flash.is_some_and(|f| f.message.starts_with("Starter list")) { " open" } else { "" }, escape(&starter_state)));
        h.push_str("<p class=\"job-meta\">Saves each channel's name, category, country and dial number from this lineup — no ids, streams or logins. Televisions use it as their starting point; anything changed on a television still wins.</p>");
        h.push_str("<div class=\"import-controls\"><form method=\"post\" action=\"ui/starter_save\"><button type=\"submit\" class=\"btn-save\">Save as starter list</button></form>");
        h.push_str("<a href=\"ui/starter.json\" class=\"btn-secondary\">Download starter list</a>");
        h.push_str("</div><form method=\"post\" action=\"ui/starter_load\" class=\"import-box\"><label>Paste a starter list file<textarea name=\"starter_json\" rows=\"4\" placeholder='{ \"version\": 1, \"entries\": [...] }'></textarea></label><button type=\"submit\" class=\"btn-save\">Load starter list</button></form></details>");
    }

    h.push_str("</section>");

    // Filter bar
    let search_val = query.search.as_deref().unwrap_or("");
    let cat_val = query.category.as_deref().unwrap_or("").trim();

    h.push_str("<form method=\"get\" action=\"lineup\" class=\"filter-bar\"><input type=\"hidden\" name=\"view\" value=\"table\">");
    h.push_str(&format!("<label>Search: <input type=\"text\" name=\"search\" value=\"{}\" placeholder=\"Name, dial #, ID, or folder\"></label>", escape(search_val)));

    h.push_str("<label>Country: <select name=\"country\">");
    h.push_str("<option value=\"\">All Countries</option>");
    let no_country_selected = if country_val == "UNKNOWN" { " selected" } else { "" };
    h.push_str(&format!("<option value=\"UNKNOWN\"{no_country_selected}>No country</option>"));
    for c in &countries {
        let sel = if *c == country_val { " selected" } else { "" };
        let label = if c == "NO" { "Norway (NO)" } else { c };
        h.push_str(&format!("<option value=\"{}\"{sel}>{}</option>", escape(c), escape(label)));
    }
    h.push_str("</select></label>");

    h.push_str("<label>Category: <select name=\"category\">");
    h.push_str("<option value=\"\">All Categories</option>");
    h.push_str("<optgroup label=\"Aurelis Categories\">");
    for &(key, label) in crate::lineup::AURELIS_GROUPS {
        let value = format!("AURELIS::{key}");
        let selected = if value == cat_val || label.eq_ignore_ascii_case(cat_val) { " selected" } else { "" };
        h.push_str(&format!("<option value=\"{value}\"{selected}>{}</option>", escape(label)));
    }
    h.push_str("</optgroup>");
    if !filter_sports_folders.is_empty() {
        h.push_str("<optgroup label=\"Sports Extra folders\">");
        let mut folders: Vec<_> = filter_sports_folders.into_iter().collect();
        folders.sort_by_key(|folder| groups.sports_folder_rank(&country_val, folder));
        for folder in &folders {
            let value = format!("SPORT_EXTRA::{folder}");
            let selected = if value == cat_val { " selected" } else { "" };
            h.push_str(&format!("<option value=\"{}\"{selected}>{}</option>", escape(&value), escape(&sports_folder_label(folder))));
        }
        h.push_str("</optgroup>");
    }
    h.push_str("<optgroup label=\"Provider Categories\">");
    for cat in &categories {
        if crate::lineup::AURELIS_GROUPS.iter().any(|&(_, label)| label.eq_ignore_ascii_case(cat)) {
            continue;
        }
        let sel = if cat.eq_ignore_ascii_case(cat_val) { " selected" } else { "" };
        h.push_str(&format!("<option value=\"{}\"{sel}>{}</option>", escape(cat), escape(cat)));
    }
    h.push_str("</optgroup>");
    h.push_str("</select></label>");

    let edited_checked = if query.edited_only { " checked" } else { "" };
    let hidden_checked = if query.hidden_only { " checked" } else { "" };
    let unnumbered_checked = if query.unnumbered_only { " checked" } else { "" };
    h.push_str("<label>Sort: <select name=\"sort\">");
    let sort_val = query.sort.as_deref().unwrap_or("");
    for &(key, label) in crate::lineup::LIST_SORTS {
        let selected = if key == sort_val { " selected" } else { "" };
        h.push_str(&format!("<option value=\"{key}\"{selected}>{}</option>", escape(label)));
    }
    h.push_str("</select></label>");
    h.push_str(&format!("<label><input type=\"checkbox\" name=\"edited\" value=\"true\"{edited_checked}> Edited only</label>"));
    h.push_str(&format!("<label><input type=\"checkbox\" name=\"hidden\" value=\"true\"{hidden_checked}> Hidden only</label>"));
    h.push_str(&format!("<label><input type=\"checkbox\" name=\"unnumbered\" value=\"true\"{unnumbered_checked}> Unnumbered only</label>"));
    h.push_str("<button type=\"submit\" class=\"btn-save\">Filter</button>");
    h.push_str("<a href=\"lineup?view=table\" class=\"nav-tab\" style=\"padding: 0.3rem 0.6rem;\">Clear</a>");
    h.push_str("</form>");

    h.push_str("<section>");
    if channels.is_empty() {
        h.push_str("<p>No channels match the current filter or no channels have been reported by Aurelis TV boxes yet.</p>");
    } else {
        let start_idx = (current_page - 1) * PER_PAGE;
        let end_idx = (start_idx + PER_PAGE).min(total);

        let render_pager = |buf: &mut String| {
            buf.push_str("<div class=\"pager\">");
            buf.push_str(&format!(
                "<span class=\"job-meta\">Showing <strong>{}–{}</strong> of <strong>{}</strong> (Page {} of {})</span>",
                start_idx + 1,
                end_idx,
                total,
                current_page,
                total_pages
            ));
            if total_pages > 1 {
                buf.push_str("<nav class=\"pager-links\" aria-label=\"Pagination\">");
                if current_page > 1 {
                    buf.push_str(&format!("<a href=\"{}\" class=\"nav-tab\">← Prev</a>", escape(&page_href(Some(current_page - 1)))));
                }
                for item in windowed_pages(current_page, total_pages) {
                    match item {
                        Some(p) => {
                            let cls = if p == current_page { "nav-tab active" } else { "nav-tab" };
                            buf.push_str(&format!("<a href=\"{}\" class=\"{cls}\">{p}</a>", escape(&page_href(Some(p)))));
                        }
                        None => buf.push_str("<span class=\"pager-ellipsis\" aria-hidden=\"true\">…</span>"),
                    }
                }
                if current_page < total_pages {
                    buf.push_str(&format!("<a href=\"{}\" class=\"nav-tab\">Next →</a>", escape(&page_href(Some(current_page + 1)))));
                }
                buf.push_str("</nav>");
            }
            buf.push_str("</div>");
        };

        render_pager(&mut h);

        if operator {
            h.push_str("<form id=\"bulk_form\" method=\"post\" action=\"ui/bulk_channel_override\" class=\"bulk-bar\">");
            h.push_str(&format!("<input type=\"hidden\" name=\"redirect_to\" value=\"{}\">", escape(&current_redirect)));
            h.push_str("<label>Bulk action <select name=\"bulk_action\" aria-label=\"Bulk action\">");
            h.push_str("<option value=\"hide\">Hide selected</option>");
            h.push_str("<option value=\"unhide\">Unhide selected</option>");
            h.push_str("<option value=\"set_country\">Set country</option>");
            h.push_str("<option value=\"set_group\">Set Aurelis group</option>");
            h.push_str("<option value=\"clear_number\">Clear dial numbers</option>");
            h.push_str("<option value=\"reset\">Reset overrides</option>");
            h.push_str("</select></label>");
            h.push_str("<label>Country ");
            render_country_dropdown(&mut h, "name=\"country_code\"", &countries, "", "Automatic");
            h.push_str("</label>");
            h.push_str("<label>Group ");
            render_group_dropdown(&mut h, "", "", None, None, "Automatic", &sports_folders, true);
            h.push_str("</label>");
            h.push_str("<button type=\"button\" class=\"btn-secondary\" id=\"bulk_select_all\">Select all shown</button>");
            h.push_str("<button type=\"button\" class=\"btn-secondary\" id=\"bulk_select_none\">Deselect all</button>");
            h.push_str("<span id=\"bulk_count\" role=\"status\" aria-live=\"polite\">0 selected</span>");
            h.push_str("<button type=\"submit\" class=\"btn-save\">Apply to selected</button>");
            h.push_str("</form>");
            h.push_str(r#"<script>(() => {
const all = () => [...document.getElementsByName('channel_ids')].filter(b => b.type === 'checkbox');
const boxes = () => all().filter(b => b.offsetParent !== null);
const count = () => { const n = all().filter(b => b.checked).length;
    document.getElementById('bulk_count').textContent = n + ' selected'; };
document.getElementById('bulk_select_all').addEventListener('click', () => { boxes().forEach(b => b.checked = true); count(); });
document.getElementById('bulk_select_none').addEventListener('click', () => { all().forEach(b => b.checked = false); count(); });
document.addEventListener('change', e => { if (e.target.name === 'channel_ids') count(); });
})();</script>"#);
        }

        if operator {
            let shown = channels.len().saturating_sub(start_idx).min(PER_PAGE);
            h.push_str(&format!(
                "<form id=\"rows_form\" method=\"post\" action=\"ui/save_channel_rows\"><input type=\"hidden\" name=\"redirect_to\" value=\"{}\"><input type=\"hidden\" name=\"rows\" value=\"{shown}\"></form>",
                escape(&current_redirect)
            ));
            h.push_str("<div class=\"save-all-bar\"><button form=\"rows_form\" type=\"submit\" name=\"save_all\" value=\"1\" class=\"btn-save\">Save all changes</button><span class=\"job-meta\">Edit as many rows as you like, then save once. Only rows you changed are written; each row's Save still saves just that row.</span></div>");
        }
        if query.sort.as_deref().is_some_and(|s| !s.is_empty()) {
            h.push_str("<p class=\"job-meta\">Sorted for editing only. Televisions always show each group in TV order (dial number, then name).</p>");
        }
        h.push_str("<div class=\"table-wrap\"><table class=\"channel-table\">");
        h.push_str("<thead><tr>");
        if operator {
            h.push_str("<th>Sel</th>");
        }
        h.push_str("<th>Dial #</th><th>Channel</th><th>Country</th><th>Aurelis group</th><th>Hide</th>");
        if operator {
            h.push_str("<th>Actions</th>");
        }
        h.push_str("</tr></thead><tbody>");
        let mut row_forms = String::new();
        for (idx, ch) in channels.iter().skip(start_idx).take(PER_PAGE).enumerate() {
            let form_id = format!("f_{idx}");
            let del_id = format!("del_{idx}");
            let anchor_id = row_anchor_id(&ch.id);
            let num_str = ch.channel_number.map(|n| n.to_string()).unwrap_or_default();
            let is_hidden = ch.hidden == Some(true);
            let channel_override = lineup.get_override(&ch.id);
            let has_override = channel_override.is_some();

            if operator {
                row_forms.push_str(&format!(
                    "<input form=\"rows_form\" type=\"hidden\" name=\"channel_id__{idx}\" value=\"{}\"><input form=\"rows_form\" type=\"hidden\" name=\"row_edit__{idx}\" value=\"1\">",
                    escape(&ch.id)
                ));
                if has_override {
                    row_forms.push_str(&format!(
                        "<form id=\"{}\" method=\"post\" action=\"ui/delete_channel_override\"><input type=\"hidden\" name=\"channel_id\" value=\"{}\"><input type=\"hidden\" name=\"redirect_to\" value=\"{}\"></form>",
                        del_id, escape(&ch.id), escape(&current_redirect)
                    ));
                }
            }

            let mut row_classes: Vec<&str> = Vec::new();
            if has_override { row_classes.push("is-overridden"); }
            if is_hidden { row_classes.push("is-hidden"); }
            let row_class_attr = if row_classes.is_empty() {
                String::new()
            } else {
                format!(" class=\"{}\"", row_classes.join(" "))
            };

            let logo_img = ch.logo_url.as_deref()
                .filter(|url| crate::lineup::is_valid_logo_url(url))
                .map(|url| format!(
                    "<img class=\"ch-logo\" src=\"{}\" alt=\"\" loading=\"lazy\" decoding=\"async\" referrerpolicy=\"no-referrer\">",
                    escape(url.trim())
                ))
                .unwrap_or_default();

            h.push_str(&format!("<tr id=\"{anchor_id}\"{row_class_attr}>"));
            if operator {
                h.push_str(&format!(
                    "<td class=\"channel-select\" data-label=\"Select\"><input type=\"checkbox\" form=\"bulk_form\" name=\"channel_ids\" value=\"{}\" aria-label=\"Select {}\"></td>",
                    escape(&ch.id), escape(&ch.name)
                ));
                let group = crate::lineup::dial_group(ch);
                let current_position = group_positions[&ch.id];
                let group_size = group_counts[&group];
                let scope = escape(&group.to_string());
                let up_pos = current_position.saturating_sub(1).max(1);
                let down_pos = (current_position + 1).min(group_size);
                let up_disabled = if current_position <= 1 { " disabled" } else { "" };
                let down_disabled = if current_position >= group_size { " disabled" } else { "" };
                h.push_str(&format!(
                    "<td data-label=\"Dial number\"><div class=\"dial-controls\"><input aria-label=\"Dial number\" form=\"rows_form\" type=\"number\" name=\"channel_number__{idx}\" value=\"{}\" placeholder=\"–\"><button form=\"rows_form\" type=\"submit\" name=\"quick_move\" value=\"{idx}:{up_pos}\" class=\"btn-move\" title=\"Move up\" aria-label=\"Move up\"{up_disabled}>▲</button><button form=\"rows_form\" type=\"submit\" name=\"quick_move\" value=\"{idx}:{down_pos}\" class=\"btn-move\" title=\"Move down\" aria-label=\"Move down\"{down_disabled}>▼</button></div>",
                    escape(&num_str),
                ));
                h.push_str(&format!(
                    "<label class=\"dial-position\">Move to position <input form=\"rows_form\" type=\"number\" name=\"move_to_position__{idx}\" min=\"1\" placeholder=\"{current_position}\" aria-describedby=\"position-{form_id}\"></label><small id=\"position-{form_id}\">{current_position} of {group_size} · {scope}</small></td>",
                ));
                let orig_note = if let Some(ref orig) = ch.original_name {
                    format!(" · Auto: {}", escape(orig))
                } else {
                    String::new()
                };
                let edited_badge = format!("{}{}",
                    if has_override { "<span class=\"badge edited\">Edited</span>" } else { "" },
                    twin_counts.get(&ch.id).map(|n| format!("<span class=\"badge\" title=\"The same channel under {n} ids; changes here reach all of them\">{n} ids</span>")).unwrap_or_default(),
                );
                let logo_override = channel_override.as_ref().and_then(|row| row.logo_url.as_deref()).unwrap_or("");
                let logo_summary = if logo_override.is_empty() {
                    "Channel logo"
                } else {
                    "Channel logo (custom)"
                };
                h.push_str(&format!(
                    "<td class=\"channel-name\" data-label=\"Channel\"><div class=\"ch-title-row\">{logo_img}<input aria-label=\"Channel name\" form=\"rows_form\" type=\"text\" name=\"display_name__{idx}\" value=\"{}\"></div><div class=\"channel-id-pill\">{edited_badge}<code>{}</code>{orig_note}</div>",
                    escape(&ch.name), escape(&ch.id)
                ));
                let automatic_group = crate::lineup::resolve_automatic_aurelis_category(ch);
                let effective_group = crate::lineup::resolve_aurelis_category(ch);
                let folder_override = channel_override.as_ref().and_then(|row| row.sports_extra_group.as_deref()).unwrap_or("");
                let show_folder_inline = effective_group == "Sports Extra" || automatic_group == "Sports Extra" || !folder_override.is_empty();
                h.push_str(&format!(
                    "<details class=\"channel-logo\"><summary>{logo_summary}</summary><input aria-label=\"Channel logo URL\" form=\"rows_form\" type=\"url\" name=\"logo_url__{idx}\" value=\"{}\" placeholder=\"Provider logo\"><small>Leave blank to use the provider logo.</small>",
                    escape(logo_override),
                ));
                if !show_folder_inline && !sports_folders.is_empty() {
                    render_sports_folder_dropdown(&mut h, idx, "", "Keep current folder");
                }
                h.push_str("</details>");
                // The TV guide this channel shows, chosen from every guide the Companion holds
                // (external XMLTV guides included). `GUIDE_PICK_SCRIPT` puts the list in it.
                let epg_choice = channel_override.as_ref().and_then(|row| row.epg_id.as_deref()).unwrap_or("");
                h.push_str(&format!(
                    "<div class=\"channel-guide\" data-channel=\"{}\" data-name=\"{}\" data-guide=\"{}\" data-own=\"{}\"><span class=\"job-meta\">TV guide</span></div></td>",
                    escape(&ch.id), escape(&ch.name), escape(epg_choice), escape(ch.epg_id.as_deref().unwrap_or("")),
                ));
                h.push_str("<td data-label=\"Country\">");
                render_country_dropdown(
                    &mut h,
                    &format!("form=\"rows_form\" class=\"input-country\" name=\"country_code__{idx}\""),
                    &countries,
                    ch.country_code.as_deref().unwrap_or_default(),
                    "Automatic",
                );
                h.push_str("</td>");
                let automatic = match ch.sports_extra_group.as_deref() {
                    Some(folder) if automatic_group == "Sports Extra" && channel_override.as_ref().is_none_or(|row| row.sports_extra_group.is_none()) =>
                        format!("Automatic · {automatic_group} / {}", sports_folder_label(folder)),
                    _ => format!("Automatic · {automatic_group}"),
                };
                h.push_str("<td class=\"channel-group\" data-label=\"Aurelis group\">");
                render_group_dropdown(
                    &mut h, &format!("form=\"rows_form\""), &format!("__{idx}"),
                    channel_override.as_ref().and_then(|row| row.category.as_deref()),
                    channel_override.as_ref().and_then(|row| row.sports_extra_group.as_deref()),
                    &automatic, &sports_folders, false,
                );
                if show_folder_inline && !sports_folders.is_empty() {
                    let placeholder = ch.sports_extra_group.as_deref()
                        .filter(|_| folder_override.is_empty())
                        .unwrap_or("Sports Extra folder");
                    if !folder_override.is_empty() {
                        h.push_str(&format!(
                            "<input form=\"rows_form\" type=\"hidden\" name=\"prev_sports_extra_group__{idx}\" value=\"{}\">",
                            escape(folder_override)
                        ));
                    }
                    render_sports_folder_dropdown(&mut h, idx, folder_override, placeholder);
                }
                if let Some(provider) = ch.original_genre.as_deref().or(ch.genre.as_deref()).filter(|s| !s.is_empty()) {
                    h.push_str(&format!("<div class=\"channel-id-pill\">Provider: {}</div>", escape(provider)));
                }
                h.push_str("</td>");
                let checked_attr = if is_hidden { "checked" } else { "" };
                h.push_str(&format!(
                    "<td class=\"channel-hidden\" data-label=\"Hide\"><input aria-label=\"Hide channel\" form=\"rows_form\" type=\"checkbox\" name=\"hidden__{idx}\" value=\"true\" {}></td>",
                    checked_attr
                ));
                h.push_str("<td class=\"channel-actions\">");
                h.push_str(&format!("<button form=\"rows_form\" type=\"submit\" name=\"save_row\" value=\"{idx}\" class=\"btn-save\">Save</button> "));
                if has_override {
                    h.push_str(&format!("<button form=\"{}\" type=\"submit\" class=\"btn-reset\">Reset</button>", del_id));
                }
                h.push_str("</td>");
            } else {
                h.push_str(&format!("<td data-label=\"Dial number\">{}</td>", escape(&num_str)));
                h.push_str(&format!(
                    "<td class=\"channel-name\" data-label=\"Channel\"><div class=\"ch-title-row\">{logo_img}<span>{}</span></div><div class=\"channel-id-pill\"><code>{}</code></div></td>",
                    escape(&ch.name), escape(&ch.id)
                ));
                h.push_str(&format!("<td data-label=\"Country\">{}</td>", escape(ch.country_code.as_deref().unwrap_or("-"))));
                let aurelis_group = crate::lineup::resolve_aurelis_category(ch);
                h.push_str(&format!("<td class=\"channel-group\" data-label=\"Aurelis group\">{}", escape(aurelis_group)));
                if aurelis_group == "Sports Extra" {
                    if let Some(folder) = ch.sports_extra_group.as_deref() {
                        h.push_str(&format!("<div class=\"channel-id-pill\">{}</div>", escape(&sports_folder_label(folder))));
                    }
                }
                if let Some(provider) = ch.original_genre.as_deref().or(ch.genre.as_deref()).filter(|s| !s.is_empty()) {
                    h.push_str(&format!("<div class=\"channel-id-pill\">Provider: {}</div>", escape(provider)));
                }
                h.push_str("</td>");
                h.push_str(&format!("<td class=\"channel-hidden\" data-label=\"Hidden\">{}</td>", if is_hidden { "Yes" } else { "No" }));
            }
            h.push_str("</tr>");
        }
        h.push_str("</tbody></table></div>");
        h.push_str(&row_forms);
        if operator {
            h.push_str(GUIDE_PICK_SCRIPT);
        }
        render_pager(&mut h);
    }
    h.push_str("</section>");

    if operator && !sports_folders.is_empty() {
        h.push_str(r#"<script>
document.addEventListener('focusin', event => {
    const select = event.target;
    if (!select.matches('select.sports-folder-input') || select.dataset.populated) return;
    const current = select.value;
    for (const option of document.getElementById('sports-folder-list').options) {
        if (option.value !== current) select.add(new Option(option.value.replaceAll('::', ' / '), option.value));
    }
    select.dataset.populated = 'true';
});
</script>"#);
    }

    if total_count > 0 {
        h.push_str(r#"<script>
let unsavedEdits = false;
document.addEventListener('input', () => { unsavedEdits = true; });
document.addEventListener('change', () => { unsavedEdits = true; });
document.addEventListener('visibilitychange', () => {
    const choosing = document.querySelector('.guide-panel');
    if (document.visibilityState === 'visible' && !unsavedEdits && !choosing) window.location.reload();
});
window.addEventListener('pageshow', event => {
    if (event.persisted && !unsavedEdits) window.location.reload();
});
</script>"#);
    }

    h.push_str(page_shell::CLOSE);
    h
}

fn url_encode_query_val(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(*b as char),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

/// Summarises the transport result using the call name, HTTP status and any relay fault.
pub fn betfair_line(view: &PageView) -> String {
    let c = &view.card;
    let state = match c.declined.get(crate::betfair_relay::CAPABILITY) {
        None => "on".to_string(),
        Some(why) => format!("off ({why})"),
    };
    let last = match &view.betfair_last {
        None => "no calls yet".to_string(),
        Some(l) => {
            let ago = match age(view.now_ms, l.at_ms.max(0) as u64).as_str() {
                "under a minute" => "under a minute ago".to_string(),
                a => format!("{a} ago"),
            };
            let outcome = match &l.fault {
                Some(why) => format!("Relay failed: {why}"),
                None if l.http_code >= 400 => "Betfair returned an HTTP error".to_string(),
                None => "Betfair replied".to_string(),
            };
            format!("{outcome} · {} · {ago} (HTTP {})", l.call, l.http_code)
        }
    };
    format!("Betfair relay: {state} \u{b7} {last}")
}

pub(crate) fn state_name(state: crate::ai_jobs::JobState) -> &'static str {
    use crate::ai_jobs::JobState::*;
    match state {
        Queued => "queued",
        Running => "running",
        Done => "done",
        Failed => "failed",
        Expired => "expired",
    }
}

/// `577754` -> `577,754`.
pub(crate) fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Groups every run of five or more digits in a stored line (`parsed 577754 programmes` ->
/// `parsed 577,754 programmes`), leaving years and short numbers alone.
pub(crate) fn grouped_in(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    let mut run = String::new();
    let flush = |run: &mut String, out: &mut String| {
        match (run.len() >= 5).then(|| run.parse::<u64>().ok()).flatten() {
            Some(n) => out.push_str(&grouped(n)),
            None => out.push_str(run),
        }
        run.clear();
    };
    for ch in text.chars() {
        if ch.is_ascii_digit() {
            run.push(ch);
        } else {
            flush(&mut run, &mut out);
            out.push(ch);
        }
    }
    flush(&mut run, &mut out);
    out
}

/// A size given in MB, in GB once it passes 1 GB: `260 MB`, `21.6 GB`.
pub(crate) fn size_mb(mb: u64) -> String {
    if mb < 1024 {
        format!("{mb} MB")
    } else {
        format!("{:.1} GB", mb as f64 / 1024.0)
    }
}

/// A moment as a `<time>`: UTC in the markup, turned into the viewer's own clock by the page's
/// script (`Today 21:30`, `Yesterday 15:09`, `22 Nov 15:09`), with the full time on hover.
pub(crate) fn when(ms: i64) -> String {
    let iso = crate::guide_store::iso_utc(ms);
    format!("<time datetime=\"{iso}\">{iso}</time>")
}

/// Puts the TV guide list on every row. A choice is saved as it is made, apart from the row's own
/// Save, and what the Companion answers is shown under it.
const GUIDE_PICK_SCRIPT: &str = concat!("<script>", include_str!("guide_pick.js"), r#"
document.querySelectorAll('.channel-guide').forEach(box => {
    const d = box.dataset;
    const said = document.createElement('small');
    said.setAttribute('role', 'status');
    const draw = () => box.replaceChildren(box.firstElementChild, GuidePick.button({ name: d.name, current: d.guide, automatic: d.own, save }), said);
    async function save(guide) {
        said.className = ''; said.textContent = 'Saving…';
        try {
            const r = await fetch('ui/channel_guide', { method: 'POST', credentials: 'same-origin', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ channelId: d.channel, guide }) });
            const a = await r.json().catch(() => ({}));
            if (!r.ok || a.ok === false) throw new Error(a.reason || 'the Companion answered HTTP ' + r.status);
            d.guide = guide; draw(); said.textContent = a.message;
        } catch (e) { said.className = 'bad'; said.textContent = 'Not saved: ' + e.message; }
    }
    draw();
});</script>"#);

/// Activity lines with the same words one after another, as one line with a count: five
/// "Order saved" in a minute are one entry `×5`, timed at the newest.
pub(crate) fn merge_repeats<'a>(lines: impl Iterator<Item = (&'a i64, &'a String)>) -> Vec<(i64, &'a str, usize)> {
    let mut out: Vec<(i64, &str, usize)> = Vec::new();
    for (at, line) in lines {
        match out.last_mut() {
            Some((_, last, n)) if *last == line.as_str() => *n += 1,
            _ => out.push((*at, line.as_str(), 1)),
        }
    }
    out
}

/// How long ago a job was handed over: `under a minute`, `12 min`, `3 h`, `2 d`.
pub(crate) fn age(now_ms: i64, then_ms: u64) -> String {
    let mins = (now_ms.max(0) as u64).saturating_sub(then_ms) / 60_000;
    match mins {
        0 => "under a minute".to_string(),
        m if m < 60 => format!("{m} min"),
        m if m < 48 * 60 => format!("{} h", m / 60),
        m => format!("{} d", m / (24 * 60)),
    }
}

/// The host part of an Origin or Referer value: `https://nuc.local:8765/x` -> `nuc.local:8765`.
fn authority(url: &str) -> Option<String> {
    let rest = url.split_once("://").map(|(_, r)| r)?;
    let auth = rest.split(['/', '?', '#']).next()?;
    let auth = auth.rsplit('@').next()?;
    if auth.is_empty() {
        None
    } else {
        Some(auth.to_ascii_lowercase())
    }
}

/// Cross-site refusal for the pause form. A post is allowed when neither `Origin` nor
/// `Referer` is present (not a browser) or when whichever is present names the same host the
/// request was addressed to. `forwarded_host` is the proxy's name for it (ingress); a
/// cross-site page cannot set that header, so accepting it opens nothing.
/// [`same_origin`], also reading the browser's own `Sec-Fetch-Site`, which a page cannot set.
///
/// Inside Home Assistant's panel the browser sends `Origin: null` with no referrer (a
/// no-referrer policy turns the origin of a form post or fetch into "null"), so every edit and
/// delete was refused with "the request's origin 'null' does not name a host" (25 Nov 2026).
/// A browser that says `same-origin` is believed; one that says `cross-site` or `same-site` is
/// refused whatever the origin; one that sends nothing falls back to the origin check.
pub fn same_origin_checked(
    host: Option<&str>,
    forwarded_host: Option<&str>,
    origin: Option<&str>,
    referer: Option<&str>,
    sec_fetch_site: Option<&str>,
) -> Result<(), String> {
    match sec_fetch_site.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("same-origin") => Ok(()),
        Some(site @ ("cross-site" | "same-site")) => Err(format!("cross-site request refused: the browser marked it {site}")),
        _ => same_origin(host, forwarded_host, origin, referer),
    }
}

pub fn same_origin(host: Option<&str>, forwarded_host: Option<&str>, origin: Option<&str>, referer: Option<&str>) -> Result<(), String> {
    let claimed = match (origin, referer) {
        (None, None) => return Ok(()),
        (Some(o), _) => o,
        (None, Some(r)) => r,
    };
    let Some(claimed_host) = authority(claimed) else {
        return Err("the request origin does not name a host".into());
    };
    let ours = [host, forwarded_host];
    if ours.iter().flatten().any(|h| h.trim().eq_ignore_ascii_case(&claimed_host)) {
        Ok(())
    } else {
        Err("cross-site request refused: origin host is not this server".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{test_config, test_state};

    #[test]
    fn numbers_sizes_and_repeats_read_plainly() {
        assert_eq!(grouped(0), "0");
        assert_eq!(grouped(999), "999");
        assert_eq!(grouped(3169), "3,169");
        assert_eq!(grouped(577754), "577,754");
        assert_eq!(grouped(1234567), "1,234,567");
        assert_eq!(grouped_in("parsed 577754 programmes in 5 s"), "parsed 577,754 programmes in 5 s");
        assert_eq!(grouped_in("since 2026, 31162 rows"), "since 2026, 31,162 rows", "a year is left alone");
        assert_eq!(size_mb(260), "260 MB");
        assert_eq!(size_mb(22162), "21.6 GB");
        let lines = [(5, "Order saved".to_string()), (4, "Order saved".to_string()), (3, "Saved Mysteryx.".to_string()), (2, "Order saved".to_string())];
        let merged = merge_repeats(lines.iter().map(|(at, line)| (at, line)));
        assert_eq!(merged, vec![(5, "Order saved", 2), (3, "Saved Mysteryx.", 1), (2, "Order saved", 1)]);
        assert!(when(0).starts_with("<time datetime=\"1970-01-01T00:00:00Z\">"));
    }

    #[test]
    fn guide_ids_are_cut_to_twelve_characters() {
        // A guide id is an unsalted SHA-256 prefix of a URL that can carry an Xtream login: any LAN viewer
        // sees this page, so it shows only the 12 characters the television prints.
        let s = test_state(test_config());
        let mut view = s.page_view();
        let id = format!("g{}", "0123456789abcdef".repeat(2));
        view.guides = vec![crate::guide_store::GuideRow { id: id.clone(), parsed: "parsed 3 programmes in 1 s".to_string(), ..Default::default() }];
        let html = render(&view, false);
        assert!(html.contains(&format!("<td>{}</td>", &id[..12])), "{html}");
        assert!(!html.contains(&id[..13]), "{html}");
    }

    #[test]
    fn pairing_code_shows_only_while_unpaired() {
        let s = test_state(test_config());
        s.set_pairing(false, None, Some("ABCD2345".into()));
        assert!(render(&s.page_view(), true).contains("ABCD2345"));
        s.set_pairing(true, Some("a1b2c3".into()), Some("ABCD2345".into()));
        let html = render(&s.page_view(), true);
        assert!(!html.contains("ABCD2345") && html.contains("a1b2c3"));
    }

    #[test]
    fn operator_peer_test() {
        use std::net::IpAddr;
        let ip = |s: &str| Some(s.parse::<IpAddr>().unwrap());
        assert!(is_operator(ip("127.0.0.1"), false));
        assert!(is_operator(ip("::1"), false));
        assert!(is_operator(ip("::ffff:127.0.0.1"), false));
        assert!(is_operator(ip("172.30.32.2"), true));
        assert!(!is_operator(ip("172.30.32.2"), false));
        assert!(!is_operator(ip("192.168.3.50"), true), "a forged X-Ingress-Path from the LAN");
        assert!(!is_operator(ip("192.168.3.50"), false));
        assert!(!is_operator(None, true));
    }

    #[test]
    fn off_host_page_hides_the_code_and_the_unpair_button() {
        let s = test_state(test_config());
        s.set_pairing(false, None, Some("ABCD2345".into()));
        let html = render(&s.page_view(), false);
        assert!(!html.contains("ABCD2345") && html.contains("Pairing code hidden on the network"));
        s.set_pairing(true, Some("a1b2c3".into()), None);
        assert!(!render(&s.page_view(), false).contains("ui/unpair"));
        assert!(render(&s.page_view(), true).contains("action=\"ui/unpair\""));
        s.set_pairing(false, None, None);
        assert!(!render(&s.page_view(), true).contains("ui/unpair"));
    }

    #[test]
    fn off_host_page_hides_the_pause_form() {
        let s = test_state(test_config());
        assert!(!render(&s.page_view(), false).contains("ui/pause"));
        assert!(render(&s.page_view(), true).contains("action=\"ui/pause\""));
    }

    #[test]
    fn betfair_line_names_the_last_call_and_nothing_else() {
        use crate::betfair_relay::LastCall;
        let s = test_state(test_config());
        let mut view = s.page_view();
        assert_eq!(betfair_line(&view), "Betfair relay: on \u{b7} no calls yet");
        view.betfair_last = Some(LastCall { at_ms: view.now_ms - 3 * 60_000, host: "api.betfair.com".into(), call: "listMarketBook".into(), http_code: 200, fault: None, took_ms: 312 });
        assert_eq!(betfair_line(&view), "Betfair relay: on \u{b7} Betfair replied · listMarketBook · 3 min ago (HTTP 200)");
        view.betfair_last = Some(LastCall { at_ms: view.now_ms, host: "identitysso.betfair.com".into(), call: "login".into(), http_code: 502, fault: Some("no reply from Betfair within 14 s".into()), took_ms: 14_000 });
        assert_eq!(betfair_line(&view), "Betfair relay: on \u{b7} Relay failed: no reply from Betfair within 14 s · login · under a minute ago (HTTP 502)");
        let last = view.betfair_last.as_mut().unwrap();
        last.http_code = 403;
        last.fault = None;
        assert_eq!(betfair_line(&view), "Betfair relay: on · Betfair returned an HTTP error · login · under a minute ago (HTTP 403)");
        assert!(render(&view, false).contains("Betfair relay: on"), "shown off the host too: it holds nothing private");
    }

    #[test]
    fn lineup_page_is_titled_and_uses_only_relative_urls() {
        let s = test_state(test_config());
        let q = crate::lineup::ChannelQuery::default();
        let html = render_lineup(&s.page_view(), &s.lineup, true, &q);
        assert!(html.contains("<title>Channels · Aurelis Companion</title>"));
        assert!(html.contains("class=\"nav-tab active\""));
        assert!(html.contains("action=\"ui/save_channel_override\""));
        assert!(!html.contains("href=\"/") && !html.contains("action=\"/") && !html.contains("src="));
        assert!(!html.contains("<script"));
    }

    #[test]
    fn origin_rules() {
        let host = Some("nuc.local:8765");
        assert!(same_origin(host, None, None, None).is_ok());
        assert!(same_origin(host, None, Some("http://NUC.local:8765"), None).is_ok());
        assert!(same_origin(host, None, None, Some("http://nuc.local:8765/")).is_ok());
        assert!(same_origin(host, None, Some("http://evil.example"), None).is_err());
        assert!(same_origin(host, None, Some("null"), None).is_err());
        // Home Assistant's panel: Origin null, but the browser attests the request is same-origin.
        assert!(same_origin_checked(host, None, Some("null"), None, Some("same-origin")).is_ok());
        assert!(same_origin_checked(host, None, Some("null"), None, None).is_err());
        assert!(same_origin_checked(host, None, Some("http://nuc.local:8765"), None, Some("cross-site")).is_err());
        assert!(same_origin_checked(host, None, Some("http://nuc.local:8765"), None, Some("none")).is_ok());
        // Origin outranks a friendly Referer
        assert!(same_origin(host, None, Some("http://evil.example"), Some("http://nuc.local:8765/")).is_err());
        // ingress: the browser's host is the proxy's, named in X-Forwarded-Host
        assert!(same_origin(Some("172.30.32.2:8099"), Some("ha.local:8123"), Some("http://ha.local:8123"), None).is_ok());
        assert!(same_origin(host, None, Some("http://nuc.local:9999"), None).is_err());
    }

    #[tokio::test]
    async fn a_recording_can_be_removed_from_the_status_page() {
        use axum::body::Body;
        use axum::http::Request;
        use tower::ServiceExt;
        let dir = crate::household::TempDir::new();
        let mut config = crate::state::test_config();
        config.data_dir = dir.0.clone();
        let state = std::sync::Arc::new(crate::state::test_state(config));
        let now = crate::state::now_ms();
        let rec = state.dvr.schedule(crate::dvr::ScheduleRequest {
            channel_id: "c4".into(),
            channel_name: "Channel 4".into(),
            title: "Help! We Bought a Village".into(),
            description: None,
            stream_url: "http://example.invalid/x.ts".into(),
            start_ms: now + 3_600_000,
            end_ms: now + 7_200_000,
            device_name: "tv".into(),
            epg_programme_id: None,
            padding_before_ms: 0,
            padding_after_ms: 0,
            programme_start_ms: None,
            programme_end_ms: None, sources: Vec::new(),
        }, 100_000).unwrap();
        let html = render(&state.page_view(), true);
        assert!(html.contains("action=\"ui/dvr_delete\"") && html.contains("Cancel this scheduled recording?"));
        assert!(!render(&state.page_view(), false).contains("ui/dvr_delete"), "read-only viewers get no button");
        let app = crate::router(state.clone());
        let send = |origin: &'static str| app.clone().oneshot(Request::builder().method("POST").uri("/ui/dvr_delete")
            .header("host", "ha.local:8765").header("origin", origin)
            .extension(axum::extract::ConnectInfo("127.0.0.1:8765".parse::<std::net::SocketAddr>().unwrap()))
            .body(Body::from(format!("id={}", rec.id))).unwrap());
        assert_eq!(send("http://evil.example").await.unwrap().status(), axum::http::StatusCode::FORBIDDEN);
        assert_eq!(send("http://ha.local:8765").await.unwrap().status(), axum::http::StatusCode::SEE_OTHER);
        assert!(state.dvr.get(&rec.id).is_none());
    }

    /// Page to television and back: the request goes to the television sealed, and the recording leaves the page
    /// only when the television no longer lists it.
    #[tokio::test]
    async fn a_televisions_recording_is_deleted_by_the_television() {
        use axum::body::Body;
        use axum::http::{Request, StatusCode};
        use tower::ServiceExt;
        let dir = crate::household::TempDir::new();
        let mut config = crate::state::test_config();
        config.data_dir = dir.0.clone();
        let state = std::sync::Arc::new(crate::state::test_state(config));
        let session = crate::auth::Session { secret: [7; 32] };
        let says = |body: serde_json::Value| {
            let (state, session) = (state.clone(), session.clone());
            async move {
                let r = crate::box_recordings::report_route(axum::extract::State(state), axum::Extension(session), body.to_string().into()).await;
                let sealed = axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap();
                serde_json::from_slice::<serde_json::Value>(&companion_protocol::seal::open(&sealed, &[7; 32]).unwrap()).unwrap()
            }
        };
        let row = serde_json::json!({ "id": "r1", "title": "Vera", "channel": "ITV3", "startMs": 1, "status": "finished", "place": "usb" });
        assert_eq!(says(serde_json::json!({ "box": "a", "name": "Lounge", "signature": "1" })).await["list"], true);
        says(serde_json::json!({ "box": "a", "name": "Lounge", "signature": "1", "rows": [row] })).await;
        let app = crate::router(state.clone());
        let send = |from: &'static str, form: &'static str| app.clone().oneshot(Request::builder().method("POST").uri("/ui/box_recording")
            .header("host", "ha.local:8765").header("origin", "http://ha.local:8765")
            .extension(axum::extract::ConnectInfo(from.parse::<std::net::SocketAddr>().unwrap()))
            .body(Body::from(form)).unwrap());
        assert_eq!(send("192.168.1.50:5000", "do=delete&id=r1").await.unwrap().status(), StatusCode::FORBIDDEN, "not from the network");
        assert_eq!(send("127.0.0.1:8765", "do=delete&id=r1").await.unwrap().status(), StatusCode::SEE_OTHER);
        assert_eq!(send("127.0.0.1:8765", "do=keep&id=r1").await.unwrap().status(), StatusCode::SEE_OTHER);
        assert_eq!(send("127.0.0.1:8765", "do=keep&id=r1").await.unwrap().status(), StatusCode::CONFLICT);
        assert_eq!(send("127.0.0.1:8765", "do=delete&id=r1").await.unwrap().status(), StatusCode::SEE_OTHER);
        assert_eq!(says(serde_json::json!({ "box": "a", "name": "Lounge", "signature": "1" })).await["delete"], serde_json::json!(["r1"]));
        assert!(render(&state.page_view(), true).contains("Being deleted"));
        says(serde_json::json!({ "box": "a", "name": "Lounge", "signature": "2", "rows": [] })).await;
        assert!(!render(&state.page_view(), true).contains("<strong>Vera</strong>"));
    }

    /// 25 Nov 2026: the owner's browser inside HA's panel sent Origin: null and no Sec-Fetch-Site.
    #[tokio::test]
    async fn a_null_origin_through_the_ha_panel_is_accepted_and_elsewhere_refused() {
        use axum::body::Body;
        use axum::http::Request;
        use tower::ServiceExt;
        let state = std::sync::Arc::new(crate::state::test_state(crate::state::test_config()));
        let app = crate::router(state);
        let send = |ingress: bool| {
            let mut b = Request::builder().method("POST").uri("/ui/dvr_delete")
                .header("host", "192.168.1.60:8765").header("origin", "null")
                .extension(axum::extract::ConnectInfo("172.30.32.2:50000".parse::<std::net::SocketAddr>().unwrap()));
            if ingress { b = b.header("x-ingress-path", "/api/hassio_ingress/abc"); }
            app.clone().oneshot(b.body(Body::from("id=0123456789abcdef0123456789abcdef")).unwrap())
        };
        // Through the panel: past both gates, to the handler's own answer.
        assert_eq!(send(true).await.unwrap().status(), axum::http::StatusCode::NOT_FOUND);
        // Not through the panel: refused (not an operator, and a null origin proves nothing).
        assert_eq!(send(false).await.unwrap().status(), axum::http::StatusCode::FORBIDDEN);
    }
}

/// What the starter section says about the saved list, so a save can be seen after the notice goes.
pub fn starter_state_text(saved: Option<(i64, usize)>, now_ms: i64) -> String {
    match saved {
        Some((at, n)) if at > 0 => format!("saved {} ago, {n} channels", age(now_ms, at.max(0) as u64)),
        Some((_, n)) => format!("saved, {n} channels"),
        None => "none saved yet".to_string(),
    }
}

#[cfg(test)]
mod starter_state_tests {
    #[test]
    fn says_when_and_how_many_or_none() {
        assert_eq!(super::starter_state_text(None, 1_000), "none saved yet");
        let s = super::starter_state_text(Some((1_000, 4979)), 1_000 + 2 * 3_600_000);
        assert!(s.starts_with("saved ") && s.ends_with(" ago, 4979 channels"), "{s}");
    }
}
