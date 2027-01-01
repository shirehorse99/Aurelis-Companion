//! Diagnostics: every check the Companion makes of itself, drawn here rather than by a script in the
//! browser. The script it had until December 2026 could not be parsed, so the page had always been empty.

use crate::diagnostics::{ComponentHealth, SystemHealth};
use crate::dvr::{RecordingEntry, RecordingStatus};
use crate::page_shell::{self, Tab};
use crate::status_page::{escape, when};

/// The checks by the names a household would use.
fn name(key: &str) -> &str {
    match key {
        "core.availability" => "Taking work",
        "storage.disk_space" => "Room on the disk",
        "bundle.household" => "Household settings",
        "dvr.scheduler" => "Recordings",
        "guide.store" => "TV guides",
        "pairing.devices" => "Pairing",
        "keysafe.status" => "Key safe",
        "ha.integration" => "Home Assistant",
        "runtime.memory" => "Free memory",
        other => other,
    }
}

fn word(status: &ComponentHealth) -> (&'static str, &'static str) {
    match status {
        ComponentHealth::Healthy => ("done", "Good"),
        ComponentHealth::Degraded => ("pending", "Needs a look"),
        ComponentHealth::Unhealthy => ("failed", "Not working"),
        ComponentHealth::Unknown => ("", "Off"),
    }
}

fn uptime(ms: u64) -> String {
    let mins = ms / 60_000;
    match (mins / 1440, mins / 60 % 24, mins % 60) {
        (0, 0, m) => format!("{m} min"),
        (0, h, m) => format!("{h} h {m} min"),
        (d, h, _) => format!("{d} d {h} h"),
    }
}

/// What was heard in each of the last recordings, one press away.
fn heard(recordings: &[RecordingEntry]) -> String {
    let mut last: Vec<&RecordingEntry> = recordings.iter().filter(|r| matches!(r.status, RecordingStatus::Finished | RecordingStatus::Partial)).collect();
    last.sort_by_key(|r| std::cmp::Reverse(r.scheduled_start_ms));
    if last.is_empty() {
        return String::new();
    }
    let rows: String = last.iter().take(12).map(|r| format!(
        "<li class=\"pair\"><div>{}<div class=\"meta\">{} · {}</div></div><a href=\"diagnostics/heard?id={}\">What was heard</a></li>",
        escape(&r.title), escape(&r.channel_name), when(r.scheduled_start_ms), escape(&r.id),
    )).collect();
    format!("<section><h2>Adverts left in a recording</h2><p class=\"meta\">For passing on when adverts or trailers are still there, or something is missing. It lists the silences in a recording and how loud it was, and takes up to two minutes.</p><details data-k=\"heard\"><summary>Show the last recordings</summary><ul class=\"rows\">{rows}</ul></details></section>")
}

pub fn render(health: &SystemHealth, recordings: &[RecordingEntry]) -> String {
    let mut h = page_shell::open(Tab::Diagnostics, "pre{overflow:auto;max-height:60vh;margin:.6rem 0 0;font-size:.8rem;white-space:pre-wrap}", "");
    h.push_str(&page_shell::heading("Diagnostics", "", "<a class=\"btn-secondary\" href=\"diagnostics\">Check again</a>"));
    let wrong = health.checks.iter().filter(|c| matches!(c.status, ComponentHealth::Degraded | ComponentHealth::Unhealthy)).count();
    let (class, line) = match wrong {
        0 => ("ok", "Everything checked is working.".to_string()),
        1 => ("warn", "One thing needs a look.".to_string()),
        n => ("warn", format!("{n} things need a look.")),
    };
    h.push_str(&format!(
        "<section class=\"state\"><div><strong class=\"dot {class}\">{line}</strong> <span class=\"meta\">Version {} · running for {} · checked {}</span></div></section>",
        escape(&health.version), uptime(health.uptime_ms), when(health.timestamp_ms),
    ));
    h.push_str("<section><h2>Checks</h2><ul class=\"rows\">");
    let mut checks = health.checks.iter().collect::<Vec<_>>();
    checks.sort_by_key(|c| match c.status {
        ComponentHealth::Unhealthy => 0,
        ComponentHealth::Degraded => 1,
        ComponentHealth::Healthy => 2,
        ComponentHealth::Unknown => 3,
    });
    for c in checks {
        let (badge, says) = word(&c.status);
        h.push_str(&format!(
            "<li class=\"pair\"><div>{}<div class=\"meta\">{}</div></div><span class=\"badge {badge}\">{says}</span></li>",
            escape(name(&c.name)), escape(&c.message),
        ));
    }
    h.push_str("</ul></section>");
    h.push_str(&heard(recordings));
    let report = serde_json::to_string_pretty(health).unwrap_or_else(|e| format!("the report could not be written: {e}"));
    h.push_str(&format!("<section><h2>Full report</h2><p class=\"meta\">For passing on when something is wrong. It holds no keys, addresses or logins.</p><details><summary>Show it</summary><pre>{}</pre></details></section>", escape(&report)));
    h.push_str(crate::overview_page::TIMES_SCRIPT);
    h.push_str(page_shell::CLOSE);
    h
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diagnostics::DiagnosticCheck;

    fn check(name: &str, status: ComponentHealth, message: &str) -> DiagnosticCheck {
        DiagnosticCheck { name: name.into(), status, message: message.into(), details: None, duration_ms: 0, timestamp_ms: 0 }
    }

    #[test]
    fn the_page_holds_its_answers_and_puts_what_is_wrong_first() {
        let health = SystemHealth {
            status: ComponentHealth::Unhealthy,
            version: "0.2.61".into(),
            uptime_ms: 3_900_000,
            checks: vec![check("dvr.scheduler", ComponentHealth::Healthy, "2 to come"), check("guide.store", ComponentHealth::Unhealthy, "<b>none</b> read")],
            timestamp_ms: 0,
        };
        let html = render(&health, &[]);
        assert!(html.contains("One thing needs a look.") && html.contains("running for 1 h 5 min"));
        assert!(html.find("TV guides").unwrap() < html.find("2 to come").unwrap());
        assert!(html.contains("&lt;b&gt;none&lt;/b&gt; read") && !html.contains("<b>none"));
    }

    #[test]
    fn the_last_recordings_each_lead_to_what_was_heard_in_them() {
        let one = |id: &str, title: &str, status: &str, start: i64| -> RecordingEntry {
            serde_json::from_value(serde_json::json!({
                "id": id, "channelId": "c", "channelName": "Sky <Docs>", "title": title, "streamUrl": "http://a/1.ts", "scheduledStartMs": start,
                "scheduledEndMs": start + 1, "status": status, "scheduledByDevice": "Living Room", "createdAtMs": 1,
            })).unwrap()
        };
        let html = heard(&[one("a1", "Earlier", "finished", 1), one("b2", "Later", "partial", 2), one("c3", "To come", "scheduled", 3)]);
        assert!(html.contains("href=\"diagnostics/heard?id=a1\"") && html.contains("Sky &lt;Docs&gt;"), "{html}");
        assert!(html.find("Later").unwrap() < html.find("Earlier").unwrap() && !html.contains("To come"), "{html}");
        assert_eq!(heard(&[one("c3", "To come", "scheduled", 3)]), "");
    }
}
