//! The guide channels the Companion holds, for the spreadsheet view's per-channel "TV guide"
//! choice. Read from each stored guide's own `<channel>` elements (id and first display name),
//! cached beside the body and rebuilt whenever the body is newer than the cache.

use serde::Serialize;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct GuideChannel {
    pub id: String,
    pub name: String,
}

/// `<channel id="…">` elements and their first `<display-name>`, in document order, each id once.
/// Entities in names are decoded for the five XML ones; anything else is left as written.
pub fn scan(xml: &str) -> Vec<GuideChannel> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut rest = xml;
    while let Some(at) = rest.find("<channel") {
        rest = &rest[at + 8..];
        // `<channel ` or `<channel>` only, never `<channels…`.
        if !rest.starts_with(|c: char| c.is_whitespace() || c == '>') {
            continue;
        }
        let Some(tag_end) = rest.find('>') else { break };
        let id = attr(&rest[..tag_end], "id");
        let body_end = if rest[..tag_end].ends_with('/') { tag_end } else { rest.find("</channel>").unwrap_or(rest.len()) };
        let body = &rest[tag_end.min(body_end)..body_end];
        let name = body.find("<display-name").and_then(|d| {
            let s = &body[d..];
            let open = s.find('>')? + 1;
            let close = s.find("</display-name>")?;
            (open <= close).then(|| decode(s[open..close].trim()))
        });
        if let Some(id) = id.filter(|i| !i.is_empty()) {
            if seen.insert(id.clone()) {
                let name = name.filter(|n| !n.is_empty()).unwrap_or_else(|| id.clone());
                out.push(GuideChannel { id, name });
            }
        }
        rest = &rest[body_end..];
    }
    out
}

fn attr(tag: &str, name: &str) -> Option<String> {
    for quote in ['"', '\''] {
        let key = format!("{name}={quote}");
        let mut from = 0;
        while let Some(i) = tag[from..].find(&key) {
            let at = from + i;
            if at == 0 || tag[..at].ends_with(char::is_whitespace) {
                let v = &tag[at + key.len()..];
                return v.find(quote).map(|end| decode(&v[..end]));
            }
            from = at + key.len();
        }
    }
    None
}

fn decode(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

fn cache_path(body: &Path) -> PathBuf {
    let mut name = body.as_os_str().to_owned();
    name.push(".channels.json");
    PathBuf::from(name)
}

/// The channels of the guide stored at `body`, from the cache when it is not older than the body.
/// Err names why, never the guide's address.
pub fn channels_of(body: &Path) -> Result<Vec<GuideChannel>, String> {
    let body_time = std::fs::metadata(body).and_then(|m| m.modified()).map_err(|e| format!("no stored guide ({e})"))?;
    let cache = cache_path(body);
    if let Ok(t) = std::fs::metadata(&cache).and_then(|m| m.modified()) {
        if t >= body_time {
            if let Ok(list) = std::fs::read(&cache).map_err(|e| e.to_string()).and_then(|b| serde_json::from_slice(&b).map_err(|e| e.to_string())) {
                return Ok(list);
            }
        }
    }
    let bytes = std::fs::read(body).map_err(|e| format!("cannot read the stored guide ({e})"))?;
    let list = scan(&String::from_utf8_lossy(&bytes));
    if let Ok(json) = serde_json::to_vec(&list) {
        let _ = std::fs::write(&cache, json);
    }
    Ok(list)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channels_are_read_with_their_first_display_name_once_each() {
        let xml = r#"<tv><channel id="bbc1.uk"><display-name lang="en">BBC One &amp; HD</display-name><display-name>BBC1</display-name></channel>
<channel id='itv.uk'><icon src="x"/></channel><channel id="bbc1.uk"><display-name>dup</display-name></channel>
<channels>no</channels><programme channel="bbc1.uk" start="1"><title>T</title></programme></tv>"#;
        assert_eq!(
            scan(xml),
            vec![
                GuideChannel { id: "bbc1.uk".into(), name: "BBC One & HD".into() },
                GuideChannel { id: "itv.uk".into(), name: "itv.uk".into() },
            ]
        );
    }

    #[test]
    fn the_cache_is_rebuilt_when_the_guide_is_newer() {
        let dir = std::env::temp_dir().join(format!("gc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let body = dir.join("g");
        std::fs::write(&body, r#"<channel id="a"><display-name>A</display-name></channel>"#).unwrap();
        assert_eq!(channels_of(&body).unwrap()[0].name, "A");
        std::thread::sleep(std::time::Duration::from_millis(1100));
        std::fs::write(&body, r#"<channel id="b"><display-name>B</display-name></channel>"#).unwrap();
        assert_eq!(channels_of(&body).unwrap()[0].id, "b");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
