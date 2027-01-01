//! The Overview: the first thing the household sees in Home Assistant. In order of what somebody came to
//! look at: is it working, does anything need doing, what is being recorded, then the televisions and the
//! rest in two columns. It used to be fifteen equal boxes in the order they had been added.
//!
//! Every part carries `data-live`, and the page's one script fetches the page again every fifteen seconds
//! and swaps in what changed, saying when it last managed to.

use crate::ai_jobs::JobState;
use crate::box_recordings::{Place, Row, Television};
use crate::dvr::{RecordingEntry, RecordingStatus};
use crate::page_shell::{self, Tab};
use crate::state::{DeviceReachability, PageView};
use crate::status_page::{age, betfair_line, escape, grouped, grouped_in, merge_repeats, size_mb, state_name, when, CODE_HIDDEN};
use std::collections::BTreeMap;

/// Finished recordings shown before the rest are folded away.
const FINISHED_SHOWN: usize = 5;
const ACTIVITY_SHOWN: usize = 8;
/// Below this a machine is close to being unable to do its work.
const LOW_DISK_MB: u64 = 2048;

pub fn render(view: &PageView, operator: bool) -> String {
    let mut h = page_shell::open(Tab::Overview, "", "");
    h.push_str(&page_shell::heading("Overview", "", "<p id=\"updated\" class=\"updated\" role=\"status\"></p>"));
    h.push_str(&live("state", "state", &state_bar(view, operator)));
    h.push_str(&live("todo", "todo", &needs_doing(view, operator)));
    h.push_str(&live("tiles", "tiles", &tiles(view, operator)));
    h.push_str(&live("recordings", "card", &recordings(view, operator)));
    h.push_str("<div class=\"cols\"><div class=\"col\">");
    if operator {
        h.push_str(&live("televisions", "card", &televisions(view)));
    }
    h.push_str(&live("ai", "card", &ai_work(view)));
    h.push_str(&live("activity", "card", &activity(view)));
    h.push_str("</div><div class=\"col\">");
    h.push_str(&live("switches", "card", &switches(view, operator)));
    h.push_str(&live("relays", "card", &shared_streams(view)));
    h.push_str(&live("guides", "card", &guides(view)));
    h.push_str(&live("pictures", "card", &pictures(view)));
    h.push_str(&live("machine", "card", &this_companion(view, operator)));
    h.push_str("</div></div>");
    h.push_str(&format!("<p id=\"version\" class=\"foot\" data-version=\"{0}\">Version {0}</p>", escape(&view.card.version)));
    h.push_str(PAGE_SCRIPT);
    h.push_str(page_shell::CLOSE);
    h
}

/// A part of the page the script may replace while it is open. Empty parts take no room (`:empty`).
fn live(name: &str, class: &str, body: &str) -> String {
    format!("<section data-live=\"{name}\" class=\"{class}\">{body}</section>")
}

fn count(n: usize, one: &str, many: &str) -> String {
    format!("{} {}", grouped(n as u64), if n == 1 { one } else { many })
}

fn first_up(text: &str) -> String {
    let mut c = text.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

/// A server's own words, safe to read: no markup, no code, one line, not a page of it.
fn plain(text: &str) -> String {
    let text = out_of_json(text);
    let text = text.split('<').next().unwrap_or("").split_whitespace().collect::<Vec<_>>().join(" ");
    let text = text.trim_end_matches([':', ' ', '-']);
    if text.chars().count() > 180 {
        format!("{}…", text.chars().take(180).collect::<String>().trim_end())
    } else {
        text.to_string()
    }
}

/// `HTTP 429: {"error":{"message":"Slow down"}}` as `HTTP 429: Slow down`. What an AI provider sends is often cut
/// short before it gets here, so it is read as text and never as JSON.
fn out_of_json(text: &str) -> String {
    let Some((before, code)) = text.split_once('{') else { return text.to_string() };
    let said = code.split_once("\"message\"").and_then(|(_, rest)| rest.split_once('"')).map(|(_, rest)| {
        let mut said = String::new();
        let mut chars = rest.chars();
        while let Some(c) = chars.next() {
            match c {
                '"' => break,
                '\\' => match chars.next() {
                    Some('n' | 'r' | 't') | None => said.push(' '),
                    Some(c) => said.push(c),
                },
                c => said.push(c),
            }
        }
        said
    });
    format!("{before}{}", said.unwrap_or_default())
}

// ── State, and what needs doing ─────────────────────────────────────────

fn state_bar(view: &PageView, operator: bool) -> String {
    let c = &view.card;
    let working = c.state == "available";
    let (dot, word, line) = if view.paused {
        ("warn", "Paused", "Televisions are told the Companion is busy and do their own work until you resume.".to_string())
    } else if working {
        ("ok", "Working", busy_with(view))
    } else {
        ("warn", "Busy", "Televisions do their own work until it is free again.".to_string())
    };
    let why = c.busy_reason.as_deref().filter(|_| !view.paused).map(|r| format!(" <span class=\"meta\">{}</span>", escape(&first_up(r)))).unwrap_or_default();
    let (to, label) = if view.paused { ("resume", "Resume") } else { ("pause", "Pause") };
    let button = if operator {
        format!("<form method=\"post\" action=\"ui/pause\"><input type=\"hidden\" name=\"to\" value=\"{to}\"><button type=\"submit\">{label}</button></form>")
    } else {
        "<p class=\"meta\">Pause and resume only from Home Assistant or this machine.</p>".to_string()
    };
    format!("<div><strong class=\"dot {dot}\">{word}</strong> <span>{}</span>{why}</div>{button}", escape(&line))
}

/// What the Companion is doing this minute, in a sentence.
fn busy_with(view: &PageView) -> String {
    let under_way = |download: bool| view.dvr_recordings.iter().filter(|r| r.status == RecordingStatus::Recording && r.download.is_some() == download).count();
    let running = view.ai_jobs.iter().filter(|j| j.state == JobState::Running).count();
    let mut doing = Vec::new();
    match under_way(false) {
        0 => {}
        n => doing.push(format!("recording {}", count(n, "programme", "programmes"))),
    }
    match under_way(true) {
        0 => {}
        n => doing.push(format!("downloading {}", count(n, "programme", "programmes"))),
    }
    match view.active_relays.len() {
        0 => {}
        n => doing.push(format!("sharing {}", count(n, "live stream", "live streams"))),
    }
    if running > 0 {
        doing.push("writing for the papers".to_string());
    }
    match doing.split_last() {
        None => "Ready, with nothing to do just now.".to_string(),
        Some((last, [])) => format!("Now {last}."),
        Some((last, rest)) => format!("Now {} and {last}.", rest.join(", ")),
    }
}

/// Only things somebody can act on. Nothing here is the usual case, and then nothing is drawn.
fn needs_doing(view: &PageView, operator: bool) -> String {
    let c = &view.card;
    let mut out = Vec::new();
    if !c.paired {
        out.push(if !operator {
            format!("<strong>Not paired.</strong> {}", escape(CODE_HIDDEN))
        } else if let Some(code) = &view.pairing_code {
            format!("<strong>Not paired.</strong> On a television open Settings, then Companion, and enter this code: <code class=\"code\">{}</code>", escape(code))
        } else {
            "<strong>Not paired.</strong> No pairing code is available yet.".to_string()
        });
    }
    for p in view.dvr_places.iter().filter(|p| p.problem.is_some()) {
        out.push(format!("<strong>Nothing can be recorded to {}.</strong> {}", escape(&place_name(p)), escape(&first_up(&plain(p.problem.as_deref().unwrap_or(""))))));
    }
    if let Some(mbps) = view.slow_line {
        out.push(format!("<strong>This machine's network line is running at {mbps} Mbps.</strong> Most run at 1000. Recordings, downloads and shared channels can break up on it, and the televisions read the aerial's guide for themselves. A worn cable or socket is the usual reason: try another."));
    }
    if c.host.disk_free_mb < LOW_DISK_MB {
        out.push(format!("<strong>This machine's disk is nearly full.</strong> {} is left.", size_mb(c.host.disk_free_mb)));
    }
    out.iter().map(|line| format!("<p class=\"notice warn\" role=\"note\">{line}</p>")).collect()
}

fn tiles(view: &PageView, operator: bool) -> String {
    let tile = |href: &str, name: &str, figure: String, note: String| {
        format!("<a class=\"tile\" href=\"#{href}\"><span class=\"tile-name\">{name}</span><strong>{}</strong><span class=\"meta\">{}</span></a>", escape(&figure), escape(&note))
    };
    let mut h = String::new();
    if operator {
        let online = view.devices.iter().filter(|d| d.reachability == DeviceReachability::Online).count();
        h.push_str(&match view.devices.len() {
            0 => tile("televisions", "Televisions", "None yet".into(), "none has checked in since the start".into()),
            n => tile("televisions", "Televisions", format!("{online} of {n}"), "answering now".into()),
        });
    }
    let of = |s: RecordingStatus| view.dvr_recordings.iter().filter(|r| r.status == s).count();
    let (now, next) = (of(RecordingStatus::Recording), of(RecordingStatus::Scheduled));
    h.push_str(&tile("recordings", "Recordings", if now > 0 { format!("{now} under way") } else { grouped(view.dvr_recordings.len().saturating_sub(next) as u64) }, match (now, next) {
        (_, 0) => "none coming up".to_string(),
        (_, n) => format!("{n} to come"),
    }));
    let free: Option<u64> = view.dvr_places.iter().filter(|p| p.problem.is_none()).filter_map(|p| p.free_mb).reduce(|a, b| a + b);
    let used: u64 = view.dvr_places.iter().map(|p| p.used_mb).sum();
    h.push_str(&tile("recordings", "Room for recordings", free.map(size_mb).unwrap_or_else(|| "Unknown".into()), format!("{} used", size_mb(used))));
    let c = &view.card;
    let kept = c.disk.used_mb.ai + c.disk.used_mb.guide + c.disk.used_mb.picture;
    h.push_str(&tile("machine", "Guides, pictures and AI", size_mb(kept), format!("of {} allowed", size_mb(c.disk.budget_mb))));
    h
}

// ── Recordings ──────────────────────────────────────────────────────────

fn place_name(p: &crate::dvr::RecordingPlace) -> String {
    if p.own { "the Companion's own folder".to_string() } else { p.path.clone() }
}

/// `Today 20:00 to 22:00` once the script has run.
fn from_to(r: &RecordingEntry) -> String {
    format!("{} to {}", when(r.scheduled_start_ms), clock(r.scheduled_end_ms))
}

/// A time of day alone, for the end of a span whose day has just been said.
fn clock(ms: i64) -> String {
    let iso = crate::guide_store::iso_utc(ms);
    format!("<time data-hm datetime=\"{iso}\">{} UTC</time>", iso.get(11..16).unwrap_or(""))
}

/// Why a recording is short, stopped or waiting, in words that say what it cost: the Companion keeps the
/// provider's and the network's own words, which stay on hover.
fn recording_reason(raw: &str) -> String {
    let raw = plain(raw);
    if raw.contains("could not be reached") {
        return "The provider could not be reached.".to_string();
    }
    if let Some((drops, last)) = raw.split_once("; last: ").or(raw.contains(" s missing").then_some((raw.as_str(), ""))) {
        let missing = drops.split(" s missing").next().and_then(|s| s.rsplit(' ').next()).and_then(|n| n.parse::<u64>().ok());
        if let Some(s) = missing {
            let lost = if s < 90 { format!("{s} seconds are") } else { format!("{} minutes are", (s + 30) / 60) };
            return if last.is_empty() { format!("{} missing.", first_up(&lost)) } else { format!("{} missing. {}.", first_up(&lost), first_up(last.trim_end_matches('.'))) };
        }
    }
    let mut s = first_up(&raw);
    if !s.is_empty() && !s.ends_with(['.', '…', '!', '?']) {
        s.push('.');
    }
    s
}

/// Why nothing is coming in for a recording at the moment, and what is being done about it.
fn waiting_words(why: &str, some: bool) -> String {
    let state = if some { "Interrupted" } else { "Not recording yet" };
    let why = recording_reason(why);
    format!("{state}. {why} It keeps asking until the programme ends.")
}

/// What was done about a download's adverts: "3 advert breaks taken out · 5 min taken off the start · runs 1 h 33 min".
fn adverts_words(a: &crate::downloads::Adverts) -> String {
    if let Some(why) = &a.why {
        return format!("Adverts left in: {why}.{}", if a.again_at_ms > 0 { " It will be looked at again later." } else { "" });
    }
    let long = |ms: i64| match (ms + 30_000) / 60_000 {
        0 => format!("{} s", ms / 1000),
        m if m < 60 => format!("{m} min"),
        m => format!("{} h {:02} min", m / 60, m % 60),
    };
    let mut said = Vec::new();
    match a.breaks {
        0 => {}
        1 => said.push("1 advert break taken out".to_string()),
        n => said.push(format!("{n} advert breaks taken out")),
    }
    if a.before_ms > 0 {
        said.push(format!("{} taken off the start", long(a.before_ms)));
    }
    if a.after_ms > 0 {
        said.push(format!("{} taken off the end", long(a.after_ms)));
    }
    said.push(format!("runs {}", long(a.length_ms)));
    first_up(&said.join(" · "))
}

/// What is known of a recording's adverts, which stay in it: "3 advert breaks marked, to skip as it is watched".
fn marks_words(m: &crate::downloads::Marks) -> String {
    match (m.count(), &m.why) {
        (0, Some(why)) if why == "no advert breaks were found" => "No advert breaks found.".into(),
        (0, Some(why)) => format!("Adverts not marked: {why}.{}", if m.again_at_ms > 0 { " It will be looked at again later." } else { "" }),
        (0, None) => String::new(),
        (1, _) => "1 advert break marked, to skip as it is watched.".into(),
        (n, _) => format!("{n} advert breaks marked, to skip as it is watched."),
    }
}

fn recording(r: &RecordingEntry, now: i64, operator: bool) -> String {
    let whole = (r.scheduled_end_ms - r.scheduled_start_ms).max(1);
    let fetching = r.download.is_some();
    let tidying = r.download.as_ref().is_some_and(|d| d.note.as_deref() == Some(crate::downloads::TAKING_OUT));
    let (badge, word) = match r.status {
        RecordingStatus::Recording if tidying => ("running", "Taking the adverts out"),
        RecordingStatus::Recording if fetching => ("running", "Downloading"),
        RecordingStatus::Recording if r.waiting.is_some() => ("pending", "Asking again"),
        RecordingStatus::Recording => ("running", "Recording"),
        RecordingStatus::Scheduled if fetching => ("pending", "Waiting to download"),
        RecordingStatus::Scheduled => ("", ""),
        RecordingStatus::Finished => ("done", "Complete"),
        RecordingStatus::Partial => ("pending", "Part missing"),
        RecordingStatus::Failed => ("failed", "Failed"),
        RecordingStatus::Cancelled => ("", "Stopped"),
    };
    let badge = if word.is_empty() { String::new() } else { format!("<span class=\"badge {badge}\">{word}</span>") };
    let keep = if r.protected { "<span class=\"badge\">Kept</span>" } else { "" };
    let title = r.title.trim_start_matches("New: ");
    let times = if r.status == RecordingStatus::Scheduled || r.status == RecordingStatus::Recording { from_to(r) } else { when(r.scheduled_start_ms) };
    let mut progress = String::new();
    if r.status == RecordingStatus::Recording && !tidying {
        let (got, says) = match &r.download {
            Some(d) => (d.got_ms, format!("{} of {} minutes", d.got_ms / 60_000, whole / 60_000)),
            None => (now - r.scheduled_start_ms, format!("{} of {} minutes", (now - r.scheduled_start_ms).clamp(0, whole) / 60_000, whole / 60_000)),
        };
        let pct = (got.clamp(0, whole) * 100 / whole).clamp(0, 100);
        progress = format!("<div class=\"bar\" role=\"progressbar\" aria-valuemin=\"0\" aria-valuemax=\"100\" aria-valuenow=\"{pct}\" aria-label=\"{}\"><i style=\"width:{pct}%\"></i></div><div class=\"meta\">{says}</div>", escape(title));
    }
    let waiting = r.waiting.as_deref().map(|w| format!("<div class=\"meta bad\" title=\"{}\">{}</div>", escape(w), escape(&waiting_words(w, r.bytes_written > 0)))).unwrap_or_default();
    let raw = r.failure_reason.as_deref().or(r.download.as_ref().and_then(|d| d.note.as_deref())).filter(|w| !tidying && !w.trim().is_empty());
    let why = raw.map(|w| format!("<div class=\"meta\" title=\"{}\">{}</div>", escape(w), escape(&recording_reason(w)))).unwrap_or_default();
    let adverts = r.download.as_ref().and_then(|d| d.adverts.as_ref()).map(adverts_words)
        .or_else(|| r.advert_breaks.as_ref().map(marks_words)).filter(|w| !w.is_empty())
        .map(|w| format!("<div class=\"meta\">{}</div>", escape(&w))).unwrap_or_default();
    let size = if r.bytes_written > 0 { size_mb(r.bytes_written / (1024 * 1024)) } else { String::new() };
    let action = if !operator {
        String::new()
    } else {
        let (label, ask) = match r.status {
            RecordingStatus::Scheduled if fetching => ("Cancel", "Cancel this download?"),
            RecordingStatus::Scheduled => ("Cancel", "Cancel this scheduled recording?"),
            RecordingStatus::Recording if fetching => ("Stop", "Stop this download? It cannot be carried on later."),
            RecordingStatus::Recording => ("Stop", "Stop this recording? What has been recorded is kept, marked Stopped."),
            _ => ("Delete", "Delete this recording and its file? This cannot be undone."),
        };
        format!(
            "<form method=\"post\" action=\"ui/dvr_delete\" data-ask=\"{}\" onsubmit=\"return confirm(this.dataset.ask)\"><input type=\"hidden\" name=\"id\" value=\"{}\"><button type=\"submit\" class=\"quiet\" aria-label=\"{label} {}\">{label}</button></form>",
            escape(&format!("{ask} ({title})")), escape(&r.id), escape(title),
        )
    };
    format!(
        "<li class=\"rec\"><div class=\"rec-main\"><div><strong>{}</strong> {badge}{keep}</div><div class=\"meta\">{} · {times}</div>{waiting}{why}{adverts}{progress}</div><div class=\"rec-side\"><span class=\"num\">{size}</span>{action}</div></li>",
        escape(title), escape(&r.channel_name),
    )
}

/// One recording a television keeps. [holders] are the televisions that list it.
fn box_recording(r: &Row, holders: &[&Television], operator: bool) -> String {
    let title = r.title.trim_start_matches("New: ");
    let network = r.place == Place::Network;
    let asked = holders.iter().any(|tv| tv.asked.contains_key(&r.id));
    let (badge, word) = match r.status.as_str() {
        _ if asked => ("pending", "Being deleted"),
        "partial" => ("pending", "Part missing"),
        "failed" => ("failed", "Failed"),
        _ => ("done", "Complete"),
    };
    let keep = if r.keep { " <span class=\"badge\">Kept</span>" } else { "" };
    let place = match (r.place, &r.folder) {
        (Place::Network, Some(folder)) => format!(" · {}", escape(folder)),
        (Place::Usb, _) => " · USB drive".to_string(),
        _ => String::new(),
    };
    let names = holders.iter().map(|tv| tv.name.as_str()).collect::<Vec<_>>().join(", ");
    let mut why: String = holders
        .iter()
        .filter_map(|tv| tv.refused.get(&r.id).map(|w| format!("<div class=\"meta bad\">{} could not delete it: {}</div>", escape(&tv.name), escape(w))))
        .collect();
    if asked {
        why.push_str(&format!("<div class=\"meta\">{} deletes it at the next check-in, within a minute or so while switched on.</div>", escape(&names)));
    }
    let size = if r.bytes > 0 { size_mb(r.bytes / (1024 * 1024)) } else { String::new() };
    let action = if !operator {
        String::new()
    } else if asked {
        format!(
            "<form method=\"post\" action=\"ui/box_recording\"><input type=\"hidden\" name=\"id\" value=\"{}\"><input type=\"hidden\" name=\"do\" value=\"keep\"><button type=\"submit\" class=\"quiet\" aria-label=\"Don&#39;t delete {}\">Don&#39;t delete</button></form>",
            escape(&r.id), escape(title),
        )
    } else {
        let from = if network { "the network folder, for every television".to_string() } else { names.clone() };
        let kept = if r.keep { " It is marked Keep." } else { "" };
        format!(
            "<form method=\"post\" action=\"ui/box_recording\" data-ask=\"{}\" onsubmit=\"return confirm(this.dataset.ask)\"><input type=\"hidden\" name=\"id\" value=\"{}\"><input type=\"hidden\" name=\"do\" value=\"delete\"><button type=\"submit\" class=\"quiet\" aria-label=\"Delete {}\">Delete</button></form>",
            escape(&format!("Delete this recording and its file from {from}?{kept} This cannot be undone. ({title})")), escape(&r.id), escape(title),
        )
    };
    format!(
        "<li class=\"rec\"><div class=\"rec-main\"><div><strong>{}</strong> <span class=\"badge {badge}\">{word}</span>{keep}</div><div class=\"meta\">{} · {}{place}</div>{why}</div><div class=\"rec-side\"><span class=\"num\">{size}</span>{action}</div></li>",
        escape(title), escape(&r.channel), when(r.start_ms),
    )
}

/// What the televisions keep for themselves: first the network folders, where one recording may be
/// listed by several televisions and is shown once, then each television's own drives.
fn on_televisions(view: &PageView, operator: bool) -> String {
    let tvs = &view.box_recordings;
    if tvs.is_empty() {
        return "<h3>On the televisions</h3><p class=\"meta\">No television has sent its list yet. Each does so within a minute or two of being switched on, once its app is up to date.</p>".to_string();
    }
    let mut h = String::new();
    let mut list = |name: &str, key: &str, said: String, rows: Vec<(&Row, Vec<&Television>)>| {
        let mb = rows.iter().map(|(r, _)| r.bytes).sum::<u64>() / (1024 * 1024);
        h.push_str(&format!("<h3>{}</h3><p class=\"meta\">{}, {}{said}</p>", escape(name), count(rows.len(), "recording", "recordings"), size_mb(mb)));
        let draw = |rows: &[(&Row, Vec<&Television>)]| rows.iter().map(|(r, held)| box_recording(r, held, operator)).collect::<String>();
        let (first, rest) = rows.split_at(rows.len().min(FINISHED_SHOWN));
        h.push_str(&format!("<ul class=\"rows\">{}</ul>", draw(first)));
        if !rest.is_empty() {
            h.push_str(&format!("<details data-k=\"{}\"><summary>{} more</summary><ul class=\"rows\">{}</ul></details>", escape(key), rest.len(), draw(rest)));
        }
    };
    let mut shared: BTreeMap<&str, (&Row, Vec<&Television>)> = BTreeMap::new();
    for tv in tvs {
        for r in tv.rows.iter().filter(|r| r.place == Place::Network) {
            shared.entry(&r.id).or_insert((r, Vec::new())).1.push(tv);
        }
    }
    let mut shared: Vec<_> = shared.into_values().collect();
    shared.sort_by_key(|(r, _)| std::cmp::Reverse(r.start_ms));
    if !shared.is_empty() {
        list("On the network folders", "box-network", String::new(), shared);
    }
    let mut none = Vec::new();
    for tv in tvs {
        let own: Vec<_> = tv.rows.iter().filter(|r| r.place != Place::Network).map(|r| (r, vec![tv])).collect();
        if own.is_empty() {
            none.push(escape(&tv.name));
            continue;
        }
        let more = if tv.more > 0 { format!(", and {} older not listed here", tv.more) } else { String::new() };
        list(&format!("On {}", tv.name), &format!("box-{}", tv.name), format!("{more} · last heard from {}", age_of(view.now_ms, tv.seen_ms)), own);
    }
    if !none.is_empty() {
        h.push_str(&format!("<p class=\"meta\">Nothing is kept on {} {}.</p>", if none.len() == 1 { "the drives of" } else { "the drives of:" }, none.join(", ")));
    }
    h
}

fn age_of(now: i64, at: i64) -> String {
    if now - at < 120_000 { "just now".to_string() } else { format!("{} ago", age(now, at.max(0) as u64)) }
}

fn recordings(view: &PageView, operator: bool) -> String {
    let mut h = String::from("<h2 id=\"recordings\">Recordings</h2>");
    let mut group = |name: &str, rows: Vec<&RecordingEntry>, shown: usize| {
        if rows.is_empty() {
            return;
        }
        let draw = |rows: &[&RecordingEntry]| rows.iter().map(|r| recording(r, view.now_ms, operator)).collect::<String>();
        let (first, rest) = rows.split_at(rows.len().min(shown));
        h.push_str(&format!("<h3>{name}</h3><ul class=\"rows\">{}</ul>", draw(first)));
        if !rest.is_empty() {
            h.push_str(&format!("<details data-k=\"finished\"><summary>{} more</summary><ul class=\"rows\">{}</ul></details>", rest.len(), draw(rest)));
        }
    };
    let all = &view.dvr_recordings;
    let mut now: Vec<_> = all.iter().filter(|r| r.status == RecordingStatus::Recording).collect();
    now.sort_by_key(|r| r.actual_start_ms.unwrap_or(r.scheduled_start_ms));
    let mut next: Vec<_> = all.iter().filter(|r| r.status == RecordingStatus::Scheduled).collect();
    next.sort_by_key(|r| r.scheduled_start_ms);
    let mut done: Vec<_> = all.iter().filter(|r| !matches!(r.status, RecordingStatus::Recording | RecordingStatus::Scheduled)).collect();
    done.sort_by_key(|r| std::cmp::Reverse(r.actual_end_ms.unwrap_or(r.scheduled_end_ms)));
    group("Under way", now, usize::MAX);
    group("To come", next, usize::MAX);
    group("Finished", done, FINISHED_SHOWN);
    if all.is_empty() {
        h.push_str("<p>The Companion has no recordings scheduled or saved.</p>");
    }
    if let Some(why) = &view.update_hold.problem {
        h.push_str(&format!("<p class=\"meta bad\">The Companion's automatic updates could not be changed for a recording. It keeps trying. ({})</p>", escape(why)));
    } else if view.update_hold.holding {
        h.push_str("<p class=\"meta\">The Companion's automatic updates wait until this has finished. Restarting Home Assistant's computer, or updating by hand, still leaves a gap in a recording.</p>");
    }

    h.push_str(&on_televisions(view, operator));

    // Where they are kept: the Companion's own folder, then each folder in recording_dirs.
    h.push_str("<h3>Where the Companion keeps its own</h3>");
    for p in &view.dvr_places {
        let free = p.free_mb.map(|f| format!("{} free", size_mb(f))).unwrap_or_else(|| "free space unknown".to_string());
        let limit = p.limit_mb.map(|l| format!(" · limit {}", size_mb(l))).unwrap_or_default();
        let whole = p.free_mb.map(|f| f + p.used_mb).filter(|w| *w > 0);
        let bar = whole.map(|w| format!("<div class=\"bar\" aria-hidden=\"true\"><i style=\"width:{}%\"></i></div>", p.used_mb * 100 / w)).unwrap_or_default();
        let state = match &p.problem {
            Some(why) => format!("<div class=\"meta bad\">{}</div>", escape(&first_up(&plain(why)))),
            None => String::new(),
        };
        h.push_str(&format!(
            "<div class=\"place\"><div class=\"pair\"><span>{}</span><span class=\"meta\">{} in {} · {free}{limit}</span></div>{bar}{state}</div>",
            escape(&first_up(&place_name(p))), size_mb(p.used_mb), count(p.recordings, "recording", "recordings"),
        ));
    }
    h.push_str("<details data-k=\"drive\"><summary>Add a drive</summary><p>Add a USB drive or network folder in Home Assistant (Settings, System, Storage), then list its folder under <code>recording_dirs</code> in this add-on's settings. A new recording goes to the place with the most free space.</p></details>");
    h
}

// ── The columns ─────────────────────────────────────────────────────────

fn televisions(view: &PageView) -> String {
    let mut h = String::from("<h2 id=\"televisions\">Televisions</h2>");
    if view.devices.is_empty() {
        h.push_str("<p>No television has checked in since the Companion started.</p>");
        return h;
    }
    let mut devices = view.devices.iter().collect::<Vec<_>>();
    devices.sort_by_key(|d| (d.reachability != DeviceReachability::Online, std::cmp::Reverse(d.last_seen_ms)));
    h.push_str("<ul class=\"rows\">");
    for d in devices {
        let (dot, network) = match d.reachability {
            DeviceReachability::Online => ("ok", "Online"),
            DeviceReachability::NoReply => ("off", "No ping reply"),
            DeviceReachability::Unknown => ("off", "Not checked yet"),
        };
        let list = match (d.synced_lineup_etag.as_deref(), d.last_lineup_sync_ms) {
            (Some(etag), Some(_)) if etag == view.lineup_etag => "<span class=\"badge done\">Up to date</span>",
            (Some(_), Some(_)) => "<span class=\"badge pending\">Pending sync</span>",
            _ => "<span class=\"meta\">not asked for yet</span>",
        };
        h.push_str(&format!(
            "<li class=\"pair\"><div><strong class=\"dot {dot}\">{}</strong><div class=\"meta\">{network} · last heard from {}</div></div><div class=\"right\"><span class=\"meta\">Channel list</span> {list}</div></li>",
            escape(&d.name), when(d.last_seen_ms),
        ));
    }
    h.push_str("</ul>");
    h
}

/// The names of the desks and critics as the papers print them, for the labels their work travels under.
fn desk(label: &str) -> String {
    let name = match label {
        "" => "Unnamed work",
        "copy-desk" => "Copy desk: corrections",
        "jev-press" | "jev" => "Fact checks",
        "jev-sport-art" => "Fact checks: sports pictures",
        "tv-times" => "TV Times",
        "tv-times-first-watch" => "TV Times: First Watch",
        "tv-times-night-watch" | "tv-times-night-watch-facts" => "TV Times: Night Watch",
        "tv-times-saturday-watch" => "TV Times: Saturday Watch",
        "tv-times-magazine" => "TV Times: magazine",
        "week-ahead" => "The Week Ahead",
        "sport-editorial" => "Sports Edition",
        "sport-ledger" => "Sports Edition: The Ledger",
        "sport-facts" | "sport-aliases" => "Sports Edition: facts",
        "news" | "briefing" => "News",
        "movie-critic-rail" => "Film critic",
        "podcast-critic" => "Podcast critic",
        "home-critic" => "Home page critic",
        "kids-editorial" | "kids-rating-review" => "Children's desk",
        "best-work" => "Best work of the week",
        "vod-enrichment" | "synopsis" | "certification-backfill" => "Film and series details",
        "viewing-patterns" => "What the house watches",
        "iptv-channel-ai" => "Channel names",
        "intention-search" => "Search",
        other => return first_up(&other.replace(['-', '_', ':'], " ")),
    };
    name.to_string()
}

/// A table row, and under it what there is to say of it: across the whole table, so that a long reason never
/// pushes the columns about.
fn with_note(cells: &str, note: &str, columns: usize) -> String {
    if note.is_empty() {
        return format!("<tr>{cells}</tr>");
    }
    format!("<tr class=\"noted\">{cells}</tr><tr class=\"note\"><td colspan=\"{columns}\">{note}</td></tr>")
}

fn ai_work(view: &PageView) -> String {
    let mut h = String::from("<h2 id=\"ai\">AI work</h2>");
    if let Some((n, since)) = view.ai_uncollected {
        h.push_str(&format!(
            "<p>{} not been collected by a television yet, the first finished {} ago. A television that is off collects its own when it is next on.</p>",
            if n == 1 { "1 finished piece has".to_string() } else { format!("{} finished pieces have", grouped(n as u64)) },
            age(view.now_ms, since),
        ));
    }
    if view.ai_jobs.is_empty() {
        h.push_str("<p>No AI work held. A piece leaves this list once a television has collected it.</p>");
    } else {
        #[derive(Default)]
        struct Desk { waiting: usize, running: usize, done: usize, failed: usize, oldest: Option<u64>, reason: Option<String> }
        let mut desks: BTreeMap<String, Desk> = BTreeMap::new();
        for j in &view.ai_jobs {
            let d = desks.entry(desk(&j.label)).or_default();
            match j.state {
                JobState::Queued => {
                    d.waiting += 1;
                    d.oldest = Some(d.oldest.map_or(j.queued_at_ms, |o| o.min(j.queued_at_ms)));
                }
                JobState::Running => d.running += 1,
                JobState::Done => d.done += 1,
                JobState::Failed | JobState::Expired => d.failed += 1,
            }
            if d.reason.is_none() && j.state != JobState::Done {
                d.reason = j.reason.as_deref().filter(|r| !r.is_empty()).map(plain);
            }
        }
        h.push_str("<div class=\"scroll\"><table class=\"figures\"><thead><tr><th>For</th><th>Waiting</th><th>Writing</th><th>Done</th><th>Failed</th></tr></thead><tbody>");
        for (name, d) in &desks {
            let cell = |n: usize, class: &str| if n == 0 { "<td class=\"none\">0</td>".to_string() } else { format!("<td class=\"{class}\">{n}</td>") };
            let waiting = d.oldest.map(|o| format!("Waiting {}", age(view.now_ms, o)));
            let why = d.reason.as_deref().map(|r| escape(&first_up(r)));
            let note = [waiting, why].into_iter().flatten().collect::<Vec<_>>().join(" · ");
            h.push_str(&with_note(
                &format!("<td>{}</td>{}{}{}{}", escape(name), cell(d.waiting, ""), cell(d.running, ""), cell(d.done, ""), cell(d.failed, "bad")),
                &note, 5,
            ));
        }
        h.push_str("</tbody></table></div>");
        h.push_str(&format!("<p class=\"meta\">The newest {}. Free providers are asked first, so a piece can wait for one.</p>", count(view.ai_jobs.len(), "piece", "pieces")));
        h.push_str("<details data-k=\"pieces\"><summary>Each piece</summary><div class=\"scroll\"><table class=\"pieces\"><thead><tr><th>For</th><th>Asked for</th><th>Written by</th><th>State</th></tr></thead><tbody>");
        for j in &view.ai_jobs {
            let state = state_name(j.state);
            let provider = j.provider.as_deref().map(|p| escape(crate::ai_models::provider_name(p))).unwrap_or_else(|| "<span class=\"none\">nobody yet</span>".to_string());
            let why = j.reason.as_deref().filter(|r| !r.is_empty()).map(|r| escape(&first_up(&plain(r)))).unwrap_or_default();
            h.push_str(&with_note(
                &format!(
                    "<td>{}</td><td>{} ago</td><td>{provider}</td><td><span class=\"badge {state}\">{state}</span></td>",
                    escape(&desk(&j.label)), age(view.now_ms, j.queued_at_ms),
                ),
                &why, 4,
            ));
        }
        h.push_str("</tbody></table></div></details>");
    }
    if !view.ai_refusals.is_empty() {
        h.push_str("<details data-k=\"refusals\"><summary>Last refusal by each AI provider</summary><ul class=\"rows\">");
        for a in &view.ai_refusals {
            let code = a.http_code.map(|c| format!("HTTP {c}")).unwrap_or_else(|| "no reply".to_string());
            let words = first_up(&plain(a.detail.as_deref().unwrap_or("")));
            h.push_str(&format!(
                "<li><strong>{}</strong> <span class=\"meta\">{code} · {} ago</span><div class=\"meta\">{}</div></li>",
                escape(crate::ai_models::provider_name(&a.provider)), age(view.now_ms, a.at_ms), escape(&words),
            ));
        }
        h.push_str("</ul></details>");
    }
    h
}

/// An activity line as somebody who did not write the Companion would say it.
fn activity_words(line: &str) -> String {
    let line = match line.split_once(": ") {
        Some(("lineup", rest)) => format!("Channel list: {rest}"),
        Some(("dvr", rest)) => format!("Recordings: {rest}"),
        _ => first_up(line),
    };
    line.replace(" 1 channels", " 1 channel").replace("status page", "Overview page")
}

/// Work done by the hundred: counted on one line, or the log is nothing else.
fn counted_as(line: &str) -> Option<&'static str> {
    if line.starts_with("Betfair ") {
        Some("Betfair prices")
    } else if line.starts_with("AI job queued") || line.starts_with("ai runner:") {
        Some("AI work")
    } else {
        None
    }
}

fn activity(view: &PageView) -> String {
    let mut h = String::from("<h2 id=\"activity\">Recent activity</h2>");
    if view.jobs.is_empty() {
        h.push_str("<p>No activity recorded yet.</p>");
        return h;
    }
    let mut jobs = view.jobs.iter().collect::<Vec<_>>();
    jobs.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
    let item = |at: i64, text: &str, times: usize| {
        let times = if times > 1 { format!(" <span class=\"badge\">×{times}</span>") } else { String::new() };
        format!("<li class=\"log\"><span class=\"meta\">{}</span><span>{}{times}</span></li>", when(at), escape(text))
    };

    let mut counted: BTreeMap<&'static str, (i64, i64, usize)> = BTreeMap::new();
    let mut single: Vec<(i64, String)> = Vec::new();
    for (at, line) in jobs.iter().map(|(at, line)| (*at, line)) {
        match counted_as(line) {
            Some(kind) => {
                let e = counted.entry(kind).or_insert((at, at, 0));
                e.1 = at;
                e.2 += 1;
            }
            None => single.push((at, activity_words(line))),
        }
    }
    let mut lines: Vec<(i64, String, usize)> = merge_repeats(single.iter().map(|(at, l)| (at, l))).into_iter().map(|(at, l, n)| (at, l.to_string(), n)).collect();
    for (kind, (newest, oldest, n)) in counted {
        let mins = (newest - oldest) / 60_000;
        let over = if mins < 1 { String::new() } else { format!(" in {}", count(mins as usize, "minute", "minutes")) };
        lines.push((newest, format!("{kind}: {}{over}", count(n, "step", "steps")), 1));
    }
    lines.sort_by_key(|(at, _, _)| std::cmp::Reverse(*at));
    h.push_str("<ul class=\"rows\">");
    for (at, line, n) in lines.iter().take(ACTIVITY_SHOWN) {
        h.push_str(&item(*at, line, *n));
    }
    h.push_str("</ul>");
    h.push_str(&format!("<details data-k=\"log\"><summary>The whole log ({})</summary><ul class=\"rows\">", count(jobs.len(), "line", "lines")));
    for (at, line, n) in merge_repeats(jobs.iter().map(|(at, line)| (at, line))) {
        h.push_str(&item(at, line, n));
    }
    h.push_str("</ul></details>");
    h
}

fn switches(view: &PageView, operator: bool) -> String {
    let mut h = String::from("<h2 id=\"switches\">Switches for the whole house</h2><ul class=\"rows\">");
    // Only Home Assistant (or this machine) may press a switch; elsewhere the row shows its state alone.
    let mut row = |name: &str, says: &str, on: bool, action: &str| {
        let state = if on { "On" } else { "Off" };
        let control = if operator {
            format!("<form method=\"post\" action=\"ui/{action}\"><button type=\"submit\" class=\"switch\" role=\"switch\" aria-checked=\"{on}\" aria-label=\"{name}\"><i></i><span>{state}</span></button></form>")
        } else {
            format!("<span class=\"badge {}\">{state}</span>", if on { "done" } else { "" })
        };
        h.push_str(&format!("<li class=\"pair\"><div>{name}<div class=\"meta\">{says}</div></div>{control}</li>"));
    };
    row("Camera and doorbell alerts", "Home Assistant's alerts, shown over what a television is playing.", view.notifications_enabled, "toggle_notifications");
    row("Leave out repeat camera alerts", "No alert for a camera a television is already showing.", view.suppress_cctv_duplicates, "toggle_cctv_dedup");
    row("Skip adverts in catch-up", "Off stops it everywhere. On leaves each television to its own setting.", view.catchup_ad_skip_enabled, "toggle_catchup_ad_skip");
    row("Return to live after catch-up", "Off stops it everywhere. On leaves each television to its own setting.", view.catchup_live_handoff_enabled, "toggle_catchup_live_handoff");
    h.push_str("</ul>");
    h
}

/// Drawn only while a stream is shared: none is the usual state, and the first line already says so.
fn shared_streams(view: &PageView) -> String {
    if view.active_relays.is_empty() {
        return String::new();
    }
    let mut h = String::from("<h2 id=\"relays\">Shared live streams</h2><ul class=\"rows\">");
    for r in &view.active_relays {
        let name = r.channel_name.as_deref().or(r.channel_id.as_deref()).unwrap_or(&r.sanitized_url);
        let saved = if r.upstream_streams_saved > 0 { format!(" · {} saved", count(r.upstream_streams_saved, "provider connection", "provider connections")) } else { String::new() };
        let kept = match r.timeshift_buffer_seconds / 60 {
            0 => String::new(),
            n => format!(" · can go back {}", count(n as usize, "minute", "minutes")),
        };
        h.push_str(&format!(
            "<li class=\"pair\"><div>{}<div class=\"meta\">{}{saved}{kept}</div></div><span class=\"num\">{}</span></li>",
            escape(name), count(r.active_subscribers, "television", "televisions"), size_mb(r.total_bytes_relayed / (1024 * 1024)),
        ));
    }
    h.push_str("</ul>");
    h
}

/// `parsed 33530 programmes in 1 s` as `33,530 programmes`; anything else as it stands.
fn guide_words(status: &str) -> String {
    let status = grouped_in(&plain(status));
    match status.strip_prefix("parsed ").and_then(|s| s.split_once(" programmes in ")) {
        Some((n, _)) => format!("{n} programmes"),
        None => first_up(&status),
    }
}

/// `Every 8 hours`.
fn every(minutes: u64) -> String {
    match minutes {
        0 => String::new(),
        m if m % 60 == 0 => format!("Every {}", if m == 60 { "hour".to_string() } else { count((m / 60) as usize, "hour", "hours") }),
        m => format!("Every {}", count(m as usize, "minute", "minutes")),
    }
}

/// Why a guide could not be downloaded, in a sentence; the network's own words when they say more than that.
fn guide_trouble(why: &str) -> String {
    if why.contains("error sending request") || why.contains("tcp connect") || why.contains("timed out") {
        // A tuner is the household's own box, and no provider.
        let own = why.split(": ").next().filter(|w| w.starts_with("the tuner") || w.starts_with("the box"));
        own.map_or("the provider is not answering.".to_string(), |w| format!("{}.", escape(w)))
    } else {
        format!("{}.", escape(plain(why).trim_end_matches('.')))
    }
}

/// `a`, `a and b`, `a, b and c`.
fn listed(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [one] => one.to_string(),
        [first @ .., last] => format!("{} and {last}", first.join(", ")),
    }
}

/// A guide that is put together here from pieces: whose it is, what it holds, and how often it is read.
struct PieceRow {
    name: String,
    of: String,
    holds: String,
    besides: String,
    every: &'static str,
    read_at: Option<i64>,
    trouble: Option<String>,
}

fn piece_rows(view: &PageView) -> Vec<PieceRow> {
    let (book, mut rows) = (&view.pieces, Vec::new());
    let programmes = |n: usize| count(n, "programme", "programmes");
    let on = |r: &crate::guide_pieces::Read| format!("{} on {}", programmes(r.programmes), count(r.channels, "channel", "channels"));
    for a in book.aerials.values() {
        let why = |t: &Option<crate::guide_pieces::Trouble>| t.as_ref().map(|t| t.why.clone());
        rows.push(PieceRow {
            name: if a.name.is_empty() { "HDHomeRun".into() } else { a.name.clone() },
            of: "Read from the aerial while no tuner is in use".into(),
            holds: a.tables.as_ref().map_or("Nothing heard yet".into(), on),
            besides: a.listings.as_ref().map_or(String::new(), |r| format!("and {} from HDHomeRun's own listings", programmes(r.programmes))),
            every: "About every hour",
            read_at: a.tables.or(a.listings).map(|r| r.at),
            trouble: why(&a.tables_trouble).or_else(|| why(&a.listings_trouble)),
        });
    }
    let days: Vec<_> = book.regions.values().flat_map(|r| &r.days).collect();
    if !book.regions.is_empty() {
        let names: Vec<&str> = book.regions.values().map(|r| r.name.as_str()).filter(|n| !n.is_empty()).collect();
        let most = book.regions.values().map(|r| r.days.len()).max().unwrap_or(0);
        rows.push(PieceRow {
            name: "Freeview, the week ahead".into(),
            of: if names.is_empty() { String::new() } else { format!("For {}", listed(&names)) },
            holds: if days.is_empty() { "Nothing held yet".into() } else { format!("{} over {}", programmes(days.iter().map(|(_, r)| r.programmes).sum()), count(most, "day", "days")) },
            besides: String::new(),
            every: "Twice a day",
            read_at: days.iter().map(|(_, r)| r.at).max(),
            trouble: book.regions.values().filter_map(|r| r.trouble.as_ref()).max_by_key(|t| t.at).map(|t| t.why.clone()),
        });
    }
    for (id, c) in &book.channels {
        let Some(guide) = view.guides.iter().find(|g| g.id == *id) else { continue };
        rows.push(PieceRow {
            name: if guide.name.is_empty() { id.chars().take(12).collect() } else { guide.name.clone() },
            of: "One channel at a time, for what its guide file leaves out".into(),
            holds: if c.held.is_empty() { "Nothing held yet".into() } else { format!("{} on {}", programmes(c.held.values().map(|r| r.programmes).sum()), count(c.held.len(), "channel", "channels")) },
            besides: String::new(),
            every: "As televisions ask",
            read_at: c.held.values().map(|r| r.at).max(),
            trouble: c.trouble.as_ref().map(|t| t.why.clone()),
        });
    }
    rows
}

/// The household's sources that have no guide here, each with the reason (owner, 1 Jan 2027: "i notice that only two
/// are stored but we have more sources than 2").
fn without_a_guide(view: &PageView) -> Vec<String> {
    let of = |kinds: &[&str]| -> Vec<&str> { view.sources.iter().filter(|s| kinds.contains(&s.kind.as_str())).map(|s| s.name.as_str()).collect() };
    let are = |names: &[&str], one: &str, many: &str| (!names.is_empty()).then(|| format!("{} {}", listed(names), if names.len() == 1 { one } else { many }));
    let registered = |name: &&str| view.guides.iter().any(|g| g.name == *name);
    let to_come: Vec<&str> = of(&["xtream", "m3u", "enigma2", "stalker", "tvheadend", "xmltv"]).into_iter().filter(|n| !registered(n)).collect();
    let aerials = if view.pieces.aerials.is_empty() { of(&["hdhomerun"]) } else { Vec::new() };
    [
        are(&aerials, "has a guide that is read here as soon as a television asks for it.", "have guides that are read here as soon as a television asks for them."),
        are(&to_come, "has no guide file kept here. Each television gets its guide for itself.", "have no guide files kept here. Each television gets those guides for itself."),
        are(&of(&["emby", "jellyfin", "plex"]), "is a library of films and series, which has no TV guide.", "are libraries of films and series, which have no TV guide."),
        are(&of(&["cctv", "unifi-protect", "onvif", "hikvision", "dahua", "ring", "blink"]), "is a camera, which has no TV guide.", "are cameras, which have no TV guide."),
        are(&of(&["local-media", "kodi", "coreelec"]), "plays your own files, which have no TV guide.", "play your own files, which have no TV guide."),
    ].into_iter().flatten().collect()
}

fn guides(view: &PageView) -> String {
    let mut h = String::from("<h2 id=\"guides\">TV guides</h2>");
    let pieces = piece_rows(view);
    if view.guides.is_empty() && pieces.is_empty() {
        h.push_str("<p>No guides are registered.</p>");
    } else {
        h.push_str("<table class=\"guides\"><thead><tr><th>Guide</th><th>What it holds</th><th>Checked</th></tr></thead><tbody>");
        for g in &view.guides {
            // 12 characters, as the television prints: a guide id is an unsalted hash of a URL that can carry a login.
            let name = if g.name.is_empty() { g.id.chars().take(12).collect() } else { g.name.clone() };
            let differs = g.differs.as_deref().map(|d| format!("<div class=\"meta\">{}</div>", escape(&first_up(d)))).unwrap_or_default();
            let read = g.read_at_ms.map(|at| format!("<div class=\"meta\">Last read {}</div>", age_of(view.now_ms, at))).unwrap_or_default();
            let trouble = g.trouble.as_deref().map(|why| format!("The last check failed: {} What is held stays in use.", guide_trouble(why))).unwrap_or_default();
            h.push_str(&with_note(
                &format!("<td>{}{differs}</td><td>{}</td><td>{}{read}</td>", escape(&name), escape(&guide_words(&g.parsed)), every(g.every_minutes)),
                &trouble, 3,
            ));
        }
        for r in pieces {
            let meta = |t: &str| if t.is_empty() { String::new() } else { format!("<div class=\"meta\">{}</div>", escape(t)) };
            let read = r.read_at.map(|at| format!("<div class=\"meta\">Last read {}</div>", age_of(view.now_ms, at))).unwrap_or_default();
            let trouble = r.trouble.map(|why| format!("The last try failed: {}{}", guide_trouble(&why), if r.read_at.is_some() { " What is held stays in use." } else { "" })).unwrap_or_default();
            h.push_str(&with_note(&format!("<td>{}{}</td><td>{}{}</td><td>{}{read}</td>", escape(&r.name), meta(&r.of), escape(&r.holds), meta(&r.besides), r.every), &trouble, 3));
        }
        h.push_str("</tbody></table>");
    }
    for line in without_a_guide(view) {
        h.push_str(&format!("<p class=\"meta\">{}</p>", escape(&line)));
    }
    h.push_str(&format!(
        "<p class=\"meta\">{} on the household's list, {} of them changed here. <a href=\"lineup\">Open the channel editor</a></p>",
        count(view.lineup_channels_count, "channel", "channels"), grouped(view.lineup_overrides_count as u64),
    ));
    h.push_str(&to_sort_line(view.lineup_to_sort));
    h
}

/// The channels waiting to be put in a group; nothing when there are none.
fn to_sort_line(waiting: crate::lineup::ToSortCount) -> String {
    let new = (waiting.new > 0).then(|| count(waiting.new, "new channel", "new channels"));
    let rest = (waiting.ungrouped > 0).then(|| format!("{} in no group", count(waiting.ungrouped, "channel", "channels")));
    let what: Vec<String> = new.into_iter().chain(rest).collect();
    if what.is_empty() {
        return String::new();
    }
    format!("<p class=\"meta\">{}. <a href=\"lineup?list=to-sort\">Sort them</a></p>", what.join(" and "))
}

fn pictures(view: &PageView) -> String {
    let mut h = String::from("<h2 id=\"pictures\">Pictures</h2>");
    let b = &view.broadcasters;
    if !b.asked {
        h.push_str("<p>No television has asked for broadcasters' pictures yet.</p>");
    } else {
        h.push_str("<table><thead><tr><th>Read from</th><th>Programmes</th><th>With a picture</th></tr></thead><tbody>");
        for s in &b.sites {
            let note = match (&s.left_alone, s.read_at) {
                (Some((until, why)), _) => format!("Left alone until {}: {}", clock(*until), escape(&plain(why))),
                (None, Some(at)) => format!("Read {}", when(at)),
                (None, None) => "Not read yet".to_string(),
            };
            h.push_str(&format!("<tr><td>{}<div class=\"meta\">{note}</div></td><td class=\"num\">{}</td><td class=\"num\">{}</td></tr>", escape(s.name), grouped(s.programmes as u64), grouped(s.pictures as u64)));
        }
        h.push_str("</tbody></table>");
        h.push_str(&format!("<p class=\"meta\">{} fetched ahead today. Radio Times has been asked {} of {} times.</p>", count(b.fetched_ahead as usize, "picture", "pictures"), b.radio_times, b.radio_times_most));
    }
    let saved = crate::picture_store::saved_bytes().load(std::sync::atomic::Ordering::Relaxed) / 1_000_000;
    if saved > 0 {
        h.push_str(&format!("<p class=\"meta\">Making pictures to size has saved the televisions {} since the start.</p>", size_mb(saved)));
    }
    h
}

/// What the Companion can do for a television, in the words of what the viewer gets. The first part is the
/// key the card gives its reason under.
fn offers(view: &PageView) -> Vec<(&'static str, &'static str, bool)> {
    let c = &view.card.capabilities;
    vec![
        ("dvr", "Records programmes", c.dvr),
        ("dvrDownload", "Downloads catch-up", c.dvr_download),
        ("guideListings", "Sends one channel's TV guide as soon as it is chosen", c.guide_listings),
        ("boxRecordings", "Lists and deletes the televisions' own recordings", c.box_recordings),
        ("streamRelay", "Shares one live stream between televisions", c.stream_relay),
        ("liveRewind", "Pauses and rewinds live television", c.live_rewind),
        ("tuner", "Shares out the providers' connections", c.tuner),
        ("stage", "Fetches the next episode ahead", c.stage),
        ("transcode", "Converts streams a television cannot play", c.transcode),
        ("guideStore", "Keeps the TV guides", c.guide_store),
        ("heavyPass", "Reads the guides for the televisions", c.heavy_pass),
        ("lineup", "Keeps the household's channel list", c.lineup),
        ("pictureStore", "Keeps pictures", c.picture_store),
        ("pictureSizes", "Makes pictures to size", c.picture_sizes),
        ("broadcasters", "Reads the broadcasters' own pictures", c.broadcasters),
        ("aiRunner", "Does the papers' AI work", c.ai_runner),
        ("aiStore", "Keeps AI answers for the house", c.ai_store),
        ("homeassistant", "Tells Home Assistant what is playing", c.homeassistant),
        ("notifications", "Shows Home Assistant's alerts", c.notifications),
    ]
}

fn this_companion(view: &PageView, operator: bool) -> String {
    let c = &view.card;
    let mut h = String::from("<h2 id=\"machine\">This Companion</h2>");
    let row = |k: &str, v: String| format!("<div class=\"pair line\"><span class=\"meta\">{}</span><span>{}</span></div>", escape(k), escape(&v));
    h.push_str(&row("Machine", c.host.label.clone()));
    h.push_str(&row("Memory", format!("{} free of {}", size_mb(c.host.free_ram_mb), size_mb(c.host.ram_mb))));
    h.push_str(&row("Disk", format!("{} free{}", size_mb(c.host.disk_free_mb), if c.host.on_sd_card { ", on an SD card" } else { "" })));

    let (on, off): (Vec<_>, Vec<_>) = offers(view).into_iter().partition(|(_, _, on)| *on);
    if !off.is_empty() {
        h.push_str("<h3>Not doing</h3><ul class=\"rows\">");
        for (key, name, _) in &off {
            let why = c.declined.get(*key).map(String::as_str).unwrap_or("no reason recorded");
            h.push_str(&format!("<li>{}<div class=\"meta\">{}</div></li>", escape(name), escape(&first_up(why))));
        }
        h.push_str("</ul>");
    }
    h.push_str(&format!("<details data-k=\"offers\"><summary>What it does for the televisions ({})</summary><ul class=\"ticks\">", on.len()));
    for (_, name, _) in &on {
        h.push_str(&format!("<li>{}</li>", escape(name)));
    }
    h.push_str("</ul></details>");

    h.push_str("<details data-k=\"more\"><summary>More about this machine</summary>");
    h.push_str(&row("Processor", c.host.arch.clone()));
    h.push_str(&row("Speed score", format!("{} MB/s", grouped(c.host.bench_score))));
    h.push_str(&row("Kept for AI answers", size_mb(c.disk.used_mb.ai)));
    h.push_str(&row("Kept for guides", size_mb(c.disk.used_mb.guide)));
    h.push_str(&row("Kept for pictures", size_mb(c.disk.used_mb.picture)));
    h.push_str(&row("Kept for episodes fetched ahead", size_mb(c.disk.used_mb.stage)));
    h.push_str(&row("Recordings", size_mb(c.disk.used_mb.dvr)));
    h.push_str(&format!("<p class=\"meta\">{}</p></details>", escape(&betfair_line(view))));

    h.push_str("<h3>Household</h3>");
    if c.paired {
        h.push_str(&format!("<p>Paired with a household (fingerprint <code>{}</code>).</p>", escape(c.household_fingerprint.as_deref().unwrap_or("unknown"))));
    } else {
        h.push_str("<p>Not paired with a household.</p>");
    }
    let held = match c.household_bundle_at_ms {
        Some(ms) => format!("captured {}", when(ms as i64)),
        None => "none yet".to_string(),
    };
    h.push_str(&format!("<p class=\"meta\">Household settings held: {held}</p>"));
    if c.paired && operator {
        h.push_str("<details data-k=\"unpair\"><summary>Unpair</summary><p>Unpairing wipes everything stored for this household, guides, pictures and AI answers included, and makes a new code. Every television has to be paired again.</p><form method=\"post\" action=\"ui/unpair\" onsubmit=\"return confirm('Unpair this Companion and wipe everything it holds for the household?')\"><button type=\"submit\" class=\"danger\">Unpair and wipe</button></form></details>");
    }
    h
}

/// The clock half of [`PAGE_SCRIPT`] alone, for a page that is not kept current.
pub const TIMES_SCRIPT: &str = "<script>for(const t of document.querySelectorAll('time[datetime]')){const d=new Date(t.dateTime);if(!isNaN(d))t.textContent=d.toLocaleString([],{day:'numeric',month:'short',hour:'2-digit',minute:'2-digit'});}</script>";

/// Turns UTC times into the viewer's own clock, and keeps the page current while somebody is looking at it.
/// A part being used (a button in it has the focus, or text in it is selected) is left alone, and opened
/// parts stay open. When the Companion does not answer, the page says since when it is out of date.
pub const PAGE_SCRIPT: &str = r#"<script>(()=>{
const all=(s,r)=>[...(r||document).querySelectorAll(s)];
const hm=d=>d.toLocaleTimeString([],{hour:'2-digit',minute:'2-digit'});
const times=r=>{const day=n=>{const d=new Date();d.setDate(d.getDate()+n);return d.toDateString()};
for(const t of all('time[datetime]',r)){const d=new Date(t.dateTime);if(isNaN(d))continue;const on=d.toDateString();
t.textContent='hm' in t.dataset?hm(d):(on===day(0)?'Today ':on===day(-1)?'Yesterday ':on===day(1)?'Tomorrow ':d.toLocaleDateString([],{day:'numeric',month:'short'})+' ')+hm(d);
if(/\w $/.test((t.previousSibling||{}).textContent||''))t.textContent=t.textContent.replace(/^[TY]/,c=>c.toLowerCase());
t.title=d.toLocaleString();}};
const said=document.getElementById('updated');let last=new Date();
const say=ok=>{said.textContent=(ok?'Updated ':'Not updated since ')+hm(last);said.classList.toggle('bad',!ok);};
const look=async()=>{if(document.hidden)return;try{
const r=await fetch('./',{cache:'no-store'});if(!r.ok)throw new Error(r.status);
const next=new DOMParser().parseFromString(await r.text(),'text/html');
const v=next.getElementById('version');if(!v)throw new Error('not the Overview');
if(v.dataset.version!==document.getElementById('version').dataset.version){location.reload();return;}
const picked=getSelection();
for(const now of all('[data-live]')){const then=next.querySelector('[data-live="'+now.dataset.live+'"]');if(!then)continue;
if(now.contains(document.activeElement)||(picked&&!picked.isCollapsed&&now.contains(picked.anchorNode)))continue;
const open=new Set(all('details[open]',now).map(d=>d.dataset.k));all('details',then).forEach(d=>{d.open=open.has(d.dataset.k);});
times(then);if(now.innerHTML!==then.innerHTML)now.innerHTML=then.innerHTML;}
last=new Date();say(true);}catch(e){say(false);}};
times();say(true);setInterval(look,15000);document.addEventListener('visibilitychange',look);
})();</script>"#;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{test_config, test_state};

    fn entry(id: &str, title: &str, status: RecordingStatus) -> RecordingEntry {
        serde_json::from_value(serde_json::json!({
            "id": id, "channelId": "c", "channelName": "ITV1", "title": title, "streamUrl": "http://secret.example/user/pass/1.ts",
            "scheduledStartMs": 1_700_000_000_000i64, "scheduledEndMs": 1_700_007_200_000i64,
            "status": format!("{status:?}").to_lowercase(), "scheduledByDevice": "tv", "createdAtMs": 0,
        }))
        .unwrap()
    }

    #[test]
    fn a_recording_with_nothing_coming_in_says_so_and_why() {
        let mut r = entry("w", "Fred and Rose", RecordingStatus::Recording);
        r.waiting = Some("the provider refused the stream (HTTP 401 Unauthorized)".into());
        let html = recording(&r, r.scheduled_start_ms + 60_000, false);
        assert!(html.contains("Asking again") && !html.contains(">Recording<"), "{html}");
        assert!(html.contains("Not recording yet. The provider refused the stream (HTTP 401 Unauthorized). It keeps asking until the programme ends."), "{html}");
        r.bytes_written = 5;
        assert!(recording(&r, r.scheduled_start_ms + 60_000, false).contains("Interrupted. The provider"));
    }

    #[test]
    fn page_is_titled_and_uses_only_relative_urls() {
        let s = test_state(test_config());
        let html = render(&s.page_view(), true);
        assert!(html.contains("<title>Aurelis Companion</title>"));
        assert!(html.contains("action=\"ui/pause\""));
        assert!(!html.contains("href=\"/") && !html.contains("action=\"/") && !html.contains("src="));
        // One script only: the viewer's clock, and keeping the page current. Without it the page still reads (UTC).
        assert_eq!(html.matches("<script").count(), 1);
        assert!(html.contains(PAGE_SCRIPT));
    }

    #[test]
    fn an_empty_house_says_so_and_draws_no_empty_box() {
        let s = test_state(test_config());
        let html = render(&s.page_view(), true);
        assert!(html.contains("The Companion has no recordings scheduled or saved."));
        assert!(html.contains("<li>Records programmes</li>"));
        assert!(!html.contains("Shared live streams"), "none is the usual state, so it takes no room");
        assert!(html.contains("<section data-live=\"relays\" class=\"card\"></section>"), "but the script has somewhere to put one");
    }

    /// 1 Jan 2027: "i notice that only two are stored but we have more sources than 2".
    #[test]
    fn every_source_has_its_guide_listed_or_the_reason_it_has_none() {
        let s = test_state(test_config());
        let mut view = crate::sample_pages::a_busy_house(&s);
        let html = guides(&view);
        for said in [
            "9,812 programmes on 176 channels", "and 652 programmes from HDHomeRun&#39;s own listings", "The last try failed: a tuner is in use, and the guide waits until none is. What is held stays in use.",
            "For Wales", "34,736 programmes over 8 days", "73,444 programmes on 1,204 channels",
            "Films at home is a library of films and series, which has no TV guide.", "Drive, Front door and Garage are cameras, which have no TV guide.",
        ] {
            assert!(html.contains(said), "{said}\n{html}");
        }
        assert!(!html.contains("192.168"), "where the tuner is helps nobody here");
        for source in &view.sources {
            assert!(html.contains(&source.name), "{} is not accounted for", source.name);
        }
        // Before anything has been read, the same house: nothing is left out, and nothing is said to be held.
        (view.guides, view.pieces) = Default::default();
        let html = guides(&view);
        assert!(html.contains("HDHomeRun CONNECT has a guide that is read here as soon as a television asks for it."), "{html}");
        assert!(html.contains("Example TV and Second provider have no guide files kept here. Each television gets those guides for itself."), "{html}");
        assert!(html.contains("No guides are registered.") && !html.contains("<table"));
    }

    #[test]
    fn page_says_why_a_capability_is_off_and_shows_it_is_paused() {
        let s = test_state(test_config());
        s.set_paused(true);
        s.push_job("<b>x</b>");
        let html = render(&s.page_view(), true);
        assert!(html.contains("Switched off in the Companion&#39;s options (pictures)"));
        assert!(html.contains("<strong class=\"dot warn\">Paused</strong>") && html.contains("value=\"resume\""));
        assert!(html.contains("&lt;b&gt;x&lt;/b&gt;"), "job lines are escaped");
    }

    #[test]
    fn it_says_when_automatic_updates_are_waiting_for_a_recording() {
        let mut view = test_state(test_config()).page_view();
        assert!(!render(&view, true).contains("automatic updates"));
        view.update_hold.holding = true;
        assert!(render(&view, true).contains("automatic updates wait until this has finished"));
        view.update_hold.problem = Some("no <answer>".into());
        let html = render(&view, true);
        assert!(html.contains("no &lt;answer&gt;") && !html.contains("wait until this has finished"));
    }

    #[test]
    fn recordings_are_grouped_and_say_how_far_they_have_got() {
        let s = test_state(test_config());
        let mut view = s.page_view();
        let mut fetching = entry("a", "New: Midsomer Murders", RecordingStatus::Recording);
        fetching.download = serde_json::from_value(serde_json::json!({ "gotMs": 30 * 60_000 })).ok();
        fetching.bytes_written = 1_665 * 1024 * 1024;
        view.dvr_recordings = vec![entry("c", "Old one", RecordingStatus::Finished), fetching, entry("b", "Uncanny", RecordingStatus::Scheduled)];
        let html = render(&view, true);
        let at = |t: &str| html.find(t).unwrap_or_else(|| panic!("{t} is missing"));
        assert!(at("Under way") < at("To come") && at("To come") < at("<h3>Finished</h3>"));
        assert!(html.contains("<strong>Midsomer Murders</strong>") && html.contains("30 of 120 minutes") && html.contains("width:25%"));
        assert!(html.contains("1.6 GB") && html.contains("Stop this download?") && html.contains("Cancel this scheduled recording?"));
        assert!(!html.contains("secret.example"), "an address carries the account's login");

        let mut done = entry("d", "Vera", RecordingStatus::Finished);
        done.download = serde_json::from_value(serde_json::json!({ "gotMs": 1, "adverts": {
            "breaks": 3, "removedMs": 1_500_000, "beforeMs": 272_000, "afterMs": 332_000, "lengthMs": 5_580_000 } })).ok();
        let mut left = entry("e", "Silo", RecordingStatus::Finished);
        left.download = serde_json::from_value(serde_json::json!({ "gotMs": 1, "adverts": { "why": "no advert breaks were found" } })).ok();
        let mut now = entry("f", "Shetland", RecordingStatus::Recording);
        now.download = serde_json::from_value(serde_json::json!({ "gotMs": 7_200_000, "note": crate::downloads::TAKING_OUT })).ok();
        let mut marked = entry("g", "Endeavour", RecordingStatus::Finished);
        marked.advert_breaks = serde_json::from_value(serde_json::json!({ "at": "900000-1080000,1900000-2100000" })).ok();
        let mut unread = entry("h", "Grantchester", RecordingStatus::Finished);
        unread.advert_breaks = serde_json::from_value(serde_json::json!({ "why": "its file could not be opened", "againAtMs": 5 })).ok();
        view.dvr_recordings = vec![done, left, now, marked, unread];
        let html = render(&view, true);
        assert!(html.contains("2 advert breaks marked, to skip as it is watched."));
        assert!(html.contains("Adverts not marked: its file could not be opened. It will be looked at again later."));
        assert!(html.contains("3 advert breaks taken out · 5 min taken off the start · 6 min taken off the end · runs 1 h 33 min"));
        assert!(html.contains("Adverts left in: no advert breaks were found."));
        assert!(html.contains(">Taking the adverts out</span>") && !html.contains("of 120 minutes"));
        assert!(!render(&view, false).contains("ui/dvr_delete"));
    }

    #[test]
    fn a_televisions_own_recordings_are_listed_and_a_shared_one_once() {
        let s = test_state(test_config());
        let mut view = s.page_view();
        assert!(render(&view, true).contains("No television has sent its list yet"));
        let row = |id: &str, title: &str, place: &str| serde_json::json!({
            "id": id, "title": title, "channel": "ITV1", "startMs": view.now_ms - 1, "status": "finished", "bytes": 3u64 << 30, "place": place,
            "folder": if place == "network" { Some("Recordings on nas") } else { None }, "keep": id == "k",
        });
        let (now, both) = (view.now_ms, row("n", "New: Vera", "network"));
        view.box_recordings = vec![
            crate::box_recordings::sample("Lounge", now, serde_json::json!([both.clone(), row("u", "Silo", "usb"), row("k", "Shetland", "box")]), &["u"], &[]),
            crate::box_recordings::sample("Bedroom", now, serde_json::json!([both]), &[], &[("n", "the network folder did not answer")]),
        ];
        let html = render(&view, true);
        assert_eq!(html.matches("<strong>Vera</strong>").count(), 1);
        assert!(html.contains("On the network folders") && html.contains("Recordings on nas") && html.contains("for every television?"));
        assert!(html.contains("Bedroom could not delete it: the network folder did not answer"));
        assert!(html.contains("<h3>On Lounge</h3><p class=\"meta\">2 recordings, 6.0 GB") && !html.contains("<h3>On Bedroom</h3>"));
        assert!(html.contains("Being deleted") && html.contains("Don&#39;t delete Silo") && html.contains("It is marked Keep."));
        assert!(!render(&view, false).contains("ui/box_recording"), "read-only viewers get no button");
    }

    #[test]
    fn reasons_are_said_plainly() {
        assert_eq!(recording_reason("the provider could not be reached: error sending request: client error (Connect): tcp connect error: No route to host (os error 113)"), "The provider could not be reached.");
        assert_eq!(recording_reason("1 stream drop, 1620 s missing; last: the Companion restarted while recording"), "27 minutes are missing. The Companion restarted while recording.");
        assert_eq!(recording_reason("2 stream drops, 40 s missing"), "40 seconds are missing.");
        assert_eq!(recording_reason("the provider's server is not answering"), "The provider's server is not answering.");
        assert_eq!(plain("HTTP 403: <html><body>Forbidden</body></html>"), "HTTP 403");
        assert_eq!(guide_words("parsed 33530 programmes in 1 s"), "33,530 programmes");
        assert_eq!(guide_words("not held yet"), "Not held yet");
    }

    #[test]
    fn a_providers_code_is_never_printed() {
        assert_eq!(plain(r#"waiting to ask again at 14:15 UTC after cohere: HTTP 429: {"error":{"message":"You are using a Trial key, which is \"limited\".\nWait"}}"#),
            "waiting to ask again at 14:15 UTC after cohere: HTTP 429: You are using a Trial key, which is \"limited\". Wait");
        assert_eq!(plain(r#"HTTP 401: {? "error": {? "code": 401,? "message": "API key not valid. Please pass a val"#), "HTTP 401: API key not valid. Please pass a val");
        assert_eq!(plain(r#"HTTP 500: {"oops":1}"#), "HTTP 500", "code with nothing said in it is left out");
        assert_eq!(plain("nothing to unpack"), "nothing to unpack");
    }

    #[test]
    fn a_long_reason_has_a_row_of_its_own() {
        let s = test_state(test_config());
        let mut view = s.page_view();
        view.ai_jobs = vec![crate::sample_pages::job(view.now_ms, "copy-desk", JobState::Queued, 90, None, Some("every provider refused: HTTP 429"))];
        let html = ai_work(&view);
        assert!(html.contains("<tr class=\"note\"><td colspan=\"5\">Waiting 1 h · Every provider refused: HTTP 429</td></tr>"), "{html}");
        assert!(html.contains("<tr class=\"noted\"><td>Copy desk: corrections</td><td class=\"\">1</td>"), "the first column holds the name alone: {html}");
        assert!(html.contains("<th>For</th><th>Asked for</th><th>Written by</th><th>State</th>"));
    }

    #[test]
    fn finished_work_nobody_collects_is_said() {
        let s = test_state(test_config());
        let mut view = s.page_view();
        assert!(!ai_work(&view).contains("collected by a television yet"), "said only when there is some");
        view.ai_uncollected = Some((22, (view.now_ms - 6 * 3_600_000) as u64));
        let html = ai_work(&view);
        assert!(html.contains("<p>22 finished pieces have not been collected by a television yet, the first finished 6 h ago."), "{html}");
        view.ai_uncollected = Some((1, (view.now_ms - 25 * 60_000) as u64));
        assert!(ai_work(&view).contains("<p>1 finished piece has not been collected by a television yet, the first finished 25 min ago."));
    }

    #[test]
    fn a_guide_says_how_often_it_is_checked_and_what_sets_it_apart() {
        let s = test_state(test_config());
        let mut view = s.page_view();
        view.guides = vec![crate::guide_store::GuideRow {
            id: "g4bab17817bf6".into(), name: "Example".into(), parsed: "parsed 10 programmes in 1 s".into(), every_minutes: 480,
            read_at_ms: Some(view.now_ms - 3 * 3_600_000), trouble: Some("error sending request: tcp connect error: No route to host".into()),
            differs: Some("the same login, over https".into()),
        }];
        let html = guides(&view);
        assert!(html.contains("Every 8 hours<div class=\"meta\">Last read 3 h ago</div>"), "{html}");
        assert!(html.contains("The same login, over https") && !html.contains("g4bab1"));
        assert!(html.contains("The last check failed: the provider is not answering. What is held stays in use."));
        assert_eq!((every(60), every(90), every(0)), ("Every hour".into(), "Every 90 minutes".into(), String::new()));
    }

    #[test]
    fn work_done_by_the_hundred_is_one_line() {
        let s = test_state(test_config());
        let mut view = s.page_view();
        view.jobs = (0..40).map(|i| (1_700_000_000_000 + i * 60_000, format!("Betfair listMarketBook: HTTP 200 in {i} ms"))).collect();
        view.jobs.push((1_700_009_000_000, "lineup: saved 1 channels from the editor".into()));
        let html = render(&view, true);
        assert!(html.contains("Betfair prices: 40 steps in 39 minutes"));
        assert!(html.contains("Channel list: saved 1 channel from the editor"));
        assert!(html.contains("The whole log (41 lines)") && html.contains("HTTP 200 in 7 ms"), "nothing is thrown away");
    }

    #[test]
    fn what_needs_doing_is_drawn_only_when_something_does() {
        let s = test_state(test_config());
        s.set_pairing(true, Some("a1b2c3".into()), None);
        let mut view = s.page_view();
        view.card.host.disk_free_mb = 50_000;
        assert_eq!(needs_doing(&view, true), "");
        view.card.host.disk_free_mb = 900;
        assert!(needs_doing(&view, true).contains("900 MB is left"));
        view.card.host.disk_free_mb = 50_000;
        s.update_facts(crate::host::HostFacts { line_mbps: Some(10), ..s.facts() });
        view.slow_line = s.page_view().slow_line;
        assert!(needs_doing(&view, true).contains("network line is running at 10 Mbps"));
        s.update_facts(crate::host::HostFacts { line_mbps: Some(100), ..s.facts() });
        assert_eq!(s.page_view().slow_line, None);
    }

    #[test]
    fn a_tuner_that_does_not_answer_is_not_called_a_provider() {
        assert_eq!(guide_trouble("the tuner did not answer: error sending request: tcp connect error: No route to host"), "the tuner did not answer.");
        assert_eq!(guide_trouble("error sending request: tcp connect error: No route to host"), "the provider is not answering.");
    }
}
