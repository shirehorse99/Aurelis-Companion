//! The frame every page of the Companion is drawn in: the head, the bar across the top and its tabs.
//! It was written out by hand on seven pages, and by December 2026 no two of them agreed: Folders was
//! called three things, Diagnostics was missing from one page and the spreadsheet from four.
//! A new page takes its frame from here and its tab from [`Tab`].

use crate::status_page::{escape, PRODUCT_NAME};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tab {
    Overview,
    Channels,
    Folders,
    Sources,
    AiModels,
    Diagnostics,
}

impl Tab {
    const ALL: [Tab; 6] = [Tab::Overview, Tab::Channels, Tab::Folders, Tab::Sources, Tab::AiModels, Tab::Diagnostics];

    pub fn name(self) -> &'static str {
        match self {
            Tab::Overview => "Overview",
            Tab::Channels => "Channels",
            Tab::Folders => "Folders",
            Tab::Sources => "Sources",
            Tab::AiModels => "AI models",
            Tab::Diagnostics => "Diagnostics",
        }
    }

    /// Relative, so it works under Home Assistant's ingress path.
    fn href(self) -> &'static str {
        match self {
            Tab::Overview => "./",
            Tab::Channels => "lineup",
            Tab::Folders => "sports-extra",
            Tab::Sources => "sources",
            Tab::AiModels => "ai-models",
            Tab::Diagnostics => "diagnostics",
        }
    }
}

/// A television with a signal over it, drawn in the page's own accent colour.
const MARK: &str = "<svg class=\"mark\" viewBox=\"0 0 24 24\" aria-hidden=\"true\"><rect x=\"2.5\" y=\"7\" width=\"19\" height=\"13\" rx=\"3\"/><path d=\"m8 2.5 4 4.5 4-4.5M9.8 10.8v5.4l4.6-2.7z\"/></svg>";

/// Everything down to and including `<main>`. `css` is the page's own rules, after the shared ones;
/// `main_class` widens the pages that need it (`wide`).
pub fn open(tab: Tab, css: &str, main_class: &str) -> String {
    let mut h = String::with_capacity(32 * 1024);
    h.push_str("<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">");
    h.push_str("<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">");
    h.push_str("<meta name=\"color-scheme\" content=\"light dark\">");
    if tab == Tab::Overview {
        h.push_str(&format!("<title>{PRODUCT_NAME}</title>"));
    } else {
        h.push_str(&format!("<title>{} · {PRODUCT_NAME}</title>", escape(tab.name())));
    }
    h.push_str("<style>");
    h.push_str(include_str!("status_page.css"));
    h.push_str(css);
    h.push_str("</style></head><body>");
    h.push_str(&format!("<header class=\"top\"><a class=\"brand\" href=\"./\">{MARK}<span>{PRODUCT_NAME}</span></a><nav class=\"nav-tabs\" aria-label=\"Companion\">"));
    for t in Tab::ALL {
        let (class, current) = if t == tab { ("nav-tab active", " aria-current=\"page\"") } else { ("nav-tab", "") };
        h.push_str(&format!("<a href=\"{}\" class=\"{class}\"{current}>{}</a>", t.href(), t.name()));
    }
    h.push_str("</nav></header>");
    h.push_str(&format!("<main class=\"{main_class}\">"));
    h
}

/// The page's heading, with whatever belongs on the same line to its right.
pub fn heading(title: &str, note: &str, right: &str) -> String {
    let note = if note.is_empty() { String::new() } else { format!("<p class=\"lede\">{note}</p>") };
    format!("<div class=\"page-head\"><div><h1>{}</h1>{note}</div>{right}</div>", escape(title))
}

/// The two ways of looking at the channel list, side by side in the heading of both.
pub fn channel_views(spreadsheet: bool) -> String {
    let one = |href: &str, name: &str, on: bool| {
        let (class, current) = if on { ("on", " aria-current=\"page\"") } else { ("", "") };
        format!("<a href=\"{href}\" class=\"{class}\"{current}>{name}</a>")
    };
    format!(
        "<div class=\"views\" role=\"group\" aria-label=\"View\">{}{}</div>",
        one("lineup", "As on the television", !spreadsheet),
        one("lineup?view=table", "Spreadsheet", spreadsheet),
    )
}

pub const CLOSE: &str = "</main></body></html>";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_page_has_the_same_tabs_and_marks_its_own() {
        for tab in Tab::ALL {
            let h = open(tab, "", "");
            for t in Tab::ALL {
                assert!(h.contains(&format!(">{}</a>", t.name())), "{tab:?} has no tab for {t:?}");
            }
            assert_eq!(h.matches("aria-current=\"page\"").count(), 1);
            assert!(h.contains(&format!("class=\"nav-tab active\" aria-current=\"page\">{}</a>", tab.name())));
            assert!(!h.contains("href=\"/") && !h.contains("<script"), "ingress needs relative links; Sources allows no script");
        }
    }

    /// A page that writes its own frame drifts from the rest, which is how the tabs came apart.
    #[test]
    fn no_page_writes_its_own_frame() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            let name = p.file_name().unwrap().to_string_lossy().to_string();
            if !name.ends_with(".rs") || name == "page_shell.rs" {
                continue;
            }
            let src = std::fs::read_to_string(&p).unwrap();
            assert!(!src.contains(concat!("<nav class=\\\"nav-", "tabs")), "{name} writes its own tabs; use page_shell");
            assert!(!src.contains(concat!("<!doctype", " html>")), "{name} writes its own page head; use page_shell");
        }
    }

    /// Folders and Diagnostics used colours nobody had defined, so parts of both were invisible.
    #[test]
    fn every_colour_a_page_uses_is_defined() {
        let shared = include_str!("status_page.css");
        let re = regex::Regex::new(r"var\(--([a-z-]+)").unwrap();
        for (name, css) in [
            ("status_page.css", shared),
            ("lineup_tv.css", include_str!("lineup_tv.css")),
            ("folders", crate::sports_extra_page::SPORTS_EXTRA_CSS),
        ] {
            for c in re.captures_iter(css) {
                let var = format!("--{}:", &c[1]);
                assert!(shared.contains(&var) || css.contains(&var), "{name} uses {var} which nothing defines");
            }
            assert!(!css.contains("Canvas"), "{name} uses the browser's own page colours; use the palette");
        }
    }
}
