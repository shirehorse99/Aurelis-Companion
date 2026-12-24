//! What each site's page says, as rows. No request is made here and nothing is kept.
//!
//! Channel names and titles leave as the site prints them. The televisions already know that "TNT Sports 1
//! (UK)" and "TNTSports1 HD" are one channel; a second copy of that knowledge here would drift from theirs.
//! The Kotlin originals (`PremierSportsPages`, `SkySportsPage`) still serve a home with no Companion, and both
//! sides are tested against the same saved pages. TNT Sports is read by the televisions only (`TntSchedulePage`).

use chrono::{DateTime, Datelike, Days, NaiveDate, Weekday};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::OnceLock;

/// One programme. Written as a list, because a day of the whole dial has thousands.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(from = "Packed", into = "Packed")]
pub struct Row {
    pub start: i64,
    pub end: i64,
    pub title: String,
    /// `None`: not asked for yet. Empty: asked, and there is none.
    pub picture: Option<String>,
    /// Radio Times' number for the programme; empty elsewhere.
    pub id: String,
    /// Radio Times recommends it.
    pub pick: bool,
}

type Packed = (i64, i64, String, Option<String>, String, bool);

impl From<Packed> for Row {
    fn from(p: Packed) -> Row {
        Row { start: p.0, end: p.1, title: p.2, picture: p.3, id: p.4, pick: p.5 }
    }
}

impl From<Row> for Packed {
    fn from(r: Row) -> Packed {
        (r.start, r.end, r.title, r.picture, r.id, r.pick)
    }
}

pub type Channels = BTreeMap<String, Vec<Row>>;

fn own(start: i64, end: i64, title: String, picture: String) -> Row {
    Row { start, end, title, picture: Some(picture), id: String::new(), pick: false }
}

fn ms(text: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(text).ok().map(|t| t.timestamp_millis())
}

fn between<'a>(text: &'a str, lead: &str, end: char) -> Option<&'a str> {
    let from = text.find(lead)? + lead.len();
    Some(&text[from..from + text[from..].find(end)?])
}

// ---- Premier Sports ------------------------------------------------------------------------------

pub const PREMIER_SPORTS: [&str; 5] = ["football", "rugby-union", "ice-hockey", "motorsport", "cricket"];
const PREMIER_ART: &str = "https://images.premiersports.com/premiersports/ondemand/";
const PIXELS_A_MINUTE: f64 = 3.4;
const HALF_DAY: i64 = 12 * 60;

pub fn is_match(title: &str) -> bool {
    let t = title.to_lowercase();
    t.contains(" v ") || t.contains(" vs ") || t.contains(" at ")
}

/// A title as both of the site's own pages can be matched by it.
fn key(title: &str) -> String {
    title.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ")
}

/// "Round 12" is in every league and "Episode 3" in every series, so neither says whose picture it is.
fn anyones(key: &str) -> bool {
    const FIRST: [&str; 8] = ["round", "week", "episode", "final", "semi", "quarter", "day", "part"];
    let first = key.split(' ').next().unwrap_or("");
    !key.contains(' ') || FIRST.contains(&first)
}

/// Adds a sport page's pictures to `into` by title; the first of a title is the one still to come.
pub fn premier_artwork(page: &str, into: &mut Vec<(String, String)>) {
    let next_lead = |from: usize| ["data-title=\"", "<a title=\""].iter().filter_map(|m| page[from..].find(m).map(|n| (from + n, m.len()))).min();
    let mut at = 0;
    while let Some((from, lead)) = next_lead(at) {
        let start = from + lead;
        let Some(end) = page[start..].find('"').map(|n| start + n) else { return };
        at = end;
        let next = next_lead(end).map_or(page.len(), |(n, _)| n);
        let Some(picture) = page[end..next].find(PREMIER_ART).map(|n| end + n) else { continue };
        let title = plain(&page[start..end]);
        let k = key(&title);
        if k.is_empty() || anyones(&k) || into.iter().any(|(t, _)| key(t) == k) {
            continue;
        }
        let Some(stop) = page[picture..].find('"') else { continue };
        into.push((title, page[picture..picture + stop].to_string()));
    }
}

/// Every programme of `days` that has a picture, by channel. The guide holds times and no pictures, the
/// sport pages pictures and no times; the title joins them.
pub fn premier_guide(page: &str, artwork: &[(String, String)], days: &[NaiveDate]) -> Channels {
    static BLOCK: OnceLock<Regex> = OnceLock::new();
    let block = BLOCK.get_or_init(|| Regex::new(r#"width: ([\d.]+)px;?"?\s*(?:data-program='([^']*)')?"#).expect("a fixed pattern"));
    const DAY: &str = "class=\"all-channels-container";
    let pictures: HashMap<String, &str> = artwork.iter().map(|(t, p)| (key(t), p.as_str())).collect();
    let mut out = Channels::new();
    let Some(first) = page.find(DAY) else { return out };
    let channels: Vec<String> = page[..first].split("channel_logos/uk/").skip(1).map(|c| c.split(".png").next().unwrap_or("").replace('-', " ")).collect();
    let by_id: HashMap<&str, &str> = page[first..].split(DAY).skip(1).filter_map(|d| between(d, "id=\"", '"').map(|id| (id, d))).collect();
    for day in days {
        let id = day.format("%a_%b_%-d").to_string().to_lowercase();
        let Some(rows) = by_id.get(id.as_str()) else { continue };
        for (row, channel) in rows.split("<div class=\"channel\"").skip(1).zip(&channels) {
            let mut pixels = 0.0;
            for b in block.captures_iter(row) {
                let drawn_at = (pixels / PIXELS_A_MINUTE) as i64;
                if let Some(r) = b.get(2).and_then(|p| premier_row(p.as_str(), drawn_at, &pictures, *day)) {
                    out.entry(channel.clone()).or_default().push(r);
                }
                pixels += b[1].parse::<f64>().unwrap_or(0.0);
            }
        }
    }
    out
}

fn premier_row(programme: &str, drawn_at: i64, pictures: &HashMap<String, &str>, day: NaiveDate) -> Option<Row> {
    static TIMES: OnceLock<Regex> = OnceLock::new();
    let times = TIMES.get_or_init(|| Regex::new(r"(\d{1,2}):(\d{2}) - (\d{1,2}):(\d{2})").expect("a fixed pattern"));
    let json: Value = serde_json::from_str(&plain(programme)).ok()?;
    let title = json["title"].as_str()?;
    let picture = pictures.get(&key(title))?;
    let t = times.captures(json["timings"].as_str()?)?;
    let n = |i: usize| t[i].parse::<i64>().unwrap_or(0);
    // The times are on a twelve-hour clock that does not say which half; where the block is drawn does.
    let early = n(1) % 12 * 60 + n(2);
    let start = if (drawn_at - early).abs() <= (drawn_at - early - HALF_DAY).abs() { early } else { early + HALF_DAY };
    let length = match (n(3) % 12 * 60 + n(4) - early).rem_euclid(HALF_DAY) {
        0 => HALF_DAY,
        m => m,
    };
    let from = uk_to_utc_ms(day, start);
    // The television reads the match out of this, so the league must not run into the side at home.
    let title = match json["league_title"].as_str().map(str::trim).filter(|l| !l.is_empty()) {
        Some(league) => format!("{league}: {title}"),
        None => title.to_string(),
    };
    Some(own(from, from + length * 60_000, title, picture.to_string()))
}

fn plain(html: &str) -> String {
    html.replace("&quot;", "\"").replace("&#039;", "'").replace("&#x27;", "'").replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
}

/// `minute` minutes into `day` on a British clock. Summer time runs between the last Sundays of March and October.
pub fn uk_to_utc_ms(day: NaiveDate, minute: i64) -> i64 {
    let last_sunday = |month: u32| {
        let last = NaiveDate::from_ymd_opt(day.year(), month, 31).expect("March and October have 31 days");
        last - Days::new(u64::from(last.weekday().days_since(Weekday::Sun)))
    };
    let at = day.and_hms_opt(0, 0, 0).expect("midnight").and_utc().timestamp_millis() + minute * 60_000;
    let changes = |d: NaiveDate| d.and_hms_opt(1, 0, 0).expect("one o'clock").and_utc().timestamp_millis();
    if (changes(last_sunday(3))..changes(last_sunday(10)) + 3_600_000).contains(&at) { at - 3_600_000 } else { at }
}

// ---- Sky Sports ----------------------------------------------------------------------------------

const SKY_PICTURE: &str = "https://img001-eu-mo-prd.delivery.skycdp.com/select/image?width=768&ratio=16x9&rule=Sky_Tile&partnerIdentifier=sky-uk&companyId=5126264092084961105&entityId=";

/// What is on now, a tile a channel: its picture first and the channel's logo last.
pub fn sky(page: &str) -> Channels {
    let mut out = Channels::new();
    for tile in page.split("data-start-time=\"").skip(1) {
        let row = (|| {
            let start = tile.split('"').next()?.parse::<i64>().ok()? * 1_000;
            let seconds = between(tile, "data-duration=\"", '"')?.parse::<i64>().ok()?;
            let entity = &tile[tile.find("select/image?entityId")? + "select/image?entityId".len()..];
            let entity = entity.strip_prefix("&#x3D;").or_else(|| entity.strip_prefix('=')).unwrap_or(entity);
            let entity: String = entity.chars().take_while(char::is_ascii_digit).collect();
            let heading = &tile[tile.find("<h3")?..];
            let heading = &heading[heading.find('>')? + 1..];
            let title = plain(&untagged(&heading[..heading.find("</h3>")?])).replace(':', ": ").split_whitespace().collect::<Vec<_>>().join(" ");
            let logo = between(&tile[tile.find("ui-tile-programme__logo")?..], "alt=\"", '"')?;
            let sound = !entity.is_empty() && !title.is_empty() && logo.to_lowercase().starts_with("sky sports");
            sound.then(|| (logo.to_string(), own(start, start + seconds * 1_000, title, format!("{SKY_PICTURE}{entity}"))))
        })();
        if let Some((channel, row)) = row {
            out.entry(channel).or_default().push(row);
        }
    }
    out
}

fn untagged(html: &str) -> String {
    let mut out = String::new();
    let mut inside = false;
    for c in html.chars() {
        match c {
            '<' => inside = true,
            '>' if inside => {
                inside = false;
                out.push(' ');
            }
            c if !inside => out.push(c),
            _ => {}
        }
    }
    out
}

// ---- Radio Times ---------------------------------------------------------------------------------

/// Its channels, each with its number, and the numbers of the programmes it recommends.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Dial {
    pub channels: BTreeMap<String, String>,
    pub picks: HashSet<String>,
}

fn is_number(id: &str) -> bool {
    (2..=32).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub fn radio_times_dial(page: &str) -> Result<Dial, String> {
    let from = page.find("id=\"__NEXT_DATA__\"").ok_or("the page has no listings in it")?;
    let from = from + page[from..].find('>').ok_or("the page's listings are cut short")? + 1;
    let end = from + page[from..].find("</script>").ok_or("the page's listings are cut short")?;
    let v: Value = serde_json::from_str(&page[from..end]).map_err(|e| format!("the page's listings are not JSON: {e}"))?;
    let props = &v["props"]["pageProps"];
    let channels: BTreeMap<String, String> = props["channels"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["media"] == "video")
        .filter_map(|c| {
            let id = c["scheduleUrl"].as_str()?.strip_prefix("/api/broadcast/broadcast/channels/")?.strip_suffix("/schedule")?;
            is_number(id).then(|| (c["title"].as_str().unwrap_or("").trim().to_string(), id.to_string()))
        })
        .filter(|(name, _)| !name.is_empty())
        .collect();
    if channels.is_empty() {
        return Err("the page names no television channels".to_string());
    }
    let picks = props["recommendedItems"].as_array().into_iter().flatten().filter_map(Value::as_str).filter(|id| is_number(id)).map(str::to_string).collect();
    Ok(Dial { channels, picks })
}

/// One channel's day. Titles and times only: its words are not to be given to an AI (its robots.txt says
/// `ai-input = no`), so they are not even kept.
pub fn radio_times_schedule(body: &str, picks: &HashSet<String>) -> Result<Vec<Row>, String> {
    let v: Value = serde_json::from_str(body).map_err(|e| format!("the schedule is not JSON: {e}"))?;
    let list = v.as_array().ok_or("the schedule is not a list")?;
    Ok(list
        .iter()
        .filter_map(|p| {
            let id = p["id"].as_str().filter(|id| is_number(id))?;
            let (start, end) = (ms(p["start"].as_str()?)?, ms(p["end"].as_str()?)?);
            let title = p["title"].as_str().map(str::trim).filter(|t| !t.is_empty())?;
            (end > start).then(|| Row { start, end, title: title.to_string(), picture: None, id: id.to_string(), pick: picks.contains(id) })
        })
        .collect())
}

/// The programme's picture, or empty when it has none.
pub fn radio_times_picture(body: &str) -> Result<String, String> {
    let v: Value = serde_json::from_str(body).map_err(|e| format!("the programme is not JSON: {e}"))?;
    Ok(v["image"]["url"].as_str().filter(|u| u.starts_with("http")).unwrap_or("").to_string())
}

// ---- DAZN ----------------------------------------------------------------------------------------

/// One match and the picture drawn of it: when it starts, then the sport, the competition and the title as the site
/// prints them, the picture, and the site. Whose match it is, the televisions work out: they know every way a side is written.
pub type Meeting = (i64, String, String, String, String, String);

const DAZN_PICTURE: &str = "https://image.discovery.indazn.com/eu/v3/eu/none";

/// The matches of one day. DAZN lists events and names no channel.
pub fn dazn(body: &str) -> Result<Vec<Meeting>, String> {
    let v: Value = serde_json::from_str(body).map_err(|e| format!("the day is not JSON: {e}"))?;
    let tiles = v["Tiles"].as_array().ok_or("the day has no list of events")?;
    let mut out: Vec<Meeting> = Vec::new();
    for t in tiles {
        let text = |v: &Value| v["Title"].as_str().unwrap_or("").trim().to_string();
        let (title, sport, id) = (text(t), text(&t["Sport"]), t["Image"]["Id"].as_str().unwrap_or(""));
        let Some(start) = t["Start"].as_str().and_then(ms) else { continue };
        if ![" vs. ", " v ", " @ "].iter().any(|by| title.contains(by)) || sport.is_empty() || sport == "Live TV" {
            continue;
        }
        if id.is_empty() || id.len() > 120 || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
            continue;
        }
        // The same match is listed once for each side's own commentary.
        if !out.iter().any(|m| m.0 == start && m.1 == sport && m.3 == title) {
            out.push((start, sport, text(&t["Competition"]), title, format!("{DAZN_PICTURE}/{id}/fill/none/top/none/80/640/360/jpg/image"), "DAZN".to_string()));
        }
    }
    Ok(out)
}

// ---- HBO Max -------------------------------------------------------------------------------------

const HBO_PICTURE: &str = "https://beam-images.warnermediacdn.com/";

/// The week ahead on TNT Sports, as HBO Max streams it: matches, and races and meetings that have no two sides.
/// "Aston Villa - Leeds United" is written with a dash there, and leaves here with a "v".
pub fn hbo_max(html: &str) -> Result<Vec<Meeting>, String> {
    let data = between(html, r#"<script id="__NEXT_DATA__" type="application/json">"#, '<').ok_or("the page holds no data this could read")?;
    let v: Value = serde_json::from_str(data).map_err(|e| format!("the page's data is not JSON: {e}"))?;
    let shelves = v["props"]["pageProps"]["mappedData"].as_object().ok_or("the page's data has no shelves")?;
    let mut out: Vec<Meeting> = Vec::new();
    for e in shelves.values().filter_map(|s| s["items"].as_array()).flatten().filter(|e| e["__typename"] == "Event") {
        let (Some(start), Some(title), Some(sport), Some(picture)) =
            (e["scheduleDates"]["startDate"].as_str().and_then(ms), e["title"]["full"].as_str(), e["sport"].as_str(), e["images"]["default"].as_str())
        else { continue };
        if !picture.starts_with(HBO_PICTURE) {
            continue;
        }
        let title = if title.contains('|') { title.trim().to_string() } else { title.trim().replacen(" - ", " v ", 1) };
        if !out.iter().any(|m| m.0 == start && m.3 == title) {
            let by = if picture.contains('?') { '&' } else { '?' };
            out.push((start, sport.to_string(), e["league"].as_str().unwrap_or("").to_string(), title, format!("{picture}{by}w=768"), "HBO Max".to_string()));
        }
    }
    Ok(out)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub const DAZN: &str = include_str!("../../../core/data/src/test/resources/broadcasters/dazn_2026-12-23.txt");
    pub const HBO_MAX: &str = include_str!("../../../core/data/src/test/resources/broadcasters/hbo_max_2026-12-23.txt");

    // The very pages the televisions' parsers are tested on.
    pub const PREMIER_GUIDE: &str = include_str!("../../../core/data/src/test/resources/broadcasters/premier_guide_2026-12-22.txt");
    pub const PREMIER_MATCHES: &str = include_str!("../../../core/data/src/test/resources/broadcasters/premier_sports_2026-12-22.txt");
    pub const SKY: &str = include_str!("../../../core/data/src/test/resources/broadcasters/sky_sports_2026-12-22.txt");

    /// Radio Times' page cut down to three channels, as it was on 22 Dec 2026.
    pub const DIAL: &str = r#"<html><script id="__NEXT_DATA__" type="application/json">{"props":{"pageProps":{"channels":[
        {"id":"htpp","title":"BBC One London","media":"video","scheduleUrl":"/api/broadcast/broadcast/channels/htpp/schedule"},
        {"id":"htz9","title":"Sky Sports Main Event","media":"video","scheduleUrl":"/api/broadcast/broadcast/channels/htz9/schedule"},
        {"id":"x","title":"Odd","media":"video","scheduleUrl":"/somewhere/else?a=1"},
        {"id":"r4","title":"BBC Radio 4","media":"audio","scheduleUrl":"/api/broadcast/broadcast/channels/r4r4/schedule"}],
        "recommendedItems":["b-ia3qr7","b-2bjayn"]}}}</script></html>"#;
    pub const BBC_ONE: &str = r#"[
        {"id":"b-elxjbr","type":"episode","title":"EastEnders","start":"2026-12-22T19:30:00Z","end":"2026-12-22T20:00:00Z"},
        {"id":"b-ia3qr7","type":"episode","title":"The Secret Diary of Adrian Mole Aged 13 3/4","start":"2026-12-22T20:00:00Z","end":"2026-12-22T20:30:00Z"},
        {"type":"offAir","title":"Channel Off Air","start":null,"end":null}]"#;

    fn utc(text: &str) -> i64 {
        ms(text).unwrap()
    }

    #[test]
    fn dazn_gives_each_match_once_as_the_site_prints_it() {
        let found = dazn(DAZN).unwrap();
        let of = |sport: &str| found.iter().filter(|m| m.1 == sport).map(|m| m.3.as_str()).collect::<Vec<_>>();
        assert_eq!(of("Ice Hockey"), ["Devils @ Rangers", "Blues @ Lightning"]);
        assert_eq!(of("Basketball"), ["Malaga vs. Juventus"], "the sport is what tells it from a football match");
        assert!(of("Live TV").is_empty(), "a channel that never ends is not a match");
        assert!(found.iter().all(|m| m.0 >= utc("2026-12-23T00:00:00Z") && m.4.starts_with("https://image.discovery.indazn.com/eu/v3/eu/none/") && m.4.ends_with("/640/360/jpg/image")));
        assert!(dazn("<html>").is_err());
        assert!(dazn(r#"{"Tiles":[{"Title":"A vs. B","Start":"2026-12-23T12:00:00Z","Sport":{"Title":"Football"},"Image":{"Id":"../../x"}}]}"#).unwrap().is_empty(), "an address is never made out of anything odd");
    }

    #[test]
    fn hbo_max_gives_tnt_sports_week_ahead_with_its_pictures() {
        let found = hbo_max(HBO_MAX).unwrap();
        let villa = &found[0];
        assert_eq!((villa.0, villa.1.as_str(), villa.2.as_str(), villa.3.as_str()), (utc("2026-12-26T11:00:00Z"), "Football", "Premier League", "Aston Villa v Leeds United"));
        assert!(villa.4.starts_with(HBO_PICTURE) && villa.4.ends_with("&w=768"), "the site's own copies are 4K");
        assert!(found.iter().any(|m| m.3 == "Bormio | Men's Downhill" && m.1 == "Alpine Skiing"));
        assert!(found.iter().all(|m| !m.3.to_lowercase().contains("reload")), "what fills the time between has no sport and no picture of its own");
        assert!(hbo_max("<html></html>").is_err());
    }

    #[test]
    fn premier_sports_pictures_are_joined_to_its_times_and_the_right_half_of_the_day() {
        let mut art = Vec::new();
        premier_artwork(PREMIER_MATCHES, &mut art);
        assert!(art.iter().any(|(t, p)| key(t) == "kilmarnock v rangers" && p.starts_with("https://images.premiersports.com/premiersports/ondemand/PS00022539/")));
        assert!(!art.iter().any(|(t, _)| key(t) == "laliga" || key(t) == "round 12"), "every league's is nobody's");

        let named = |t: &str, p: &str| (t.to_string(), p.to_string());
        let art = vec![named("Stade Francais v Toulouse", "a"), named("Sharks v Bulls", "b"), named("Bordeuax Begles v Pau", "c"), named("Celta Vigo v Atletico Madrid", "d")];
        let guide = premier_guide(PREMIER_GUIDE, &art, &[NaiveDate::from_ymd_opt(2026, 12, 22).unwrap()]);
        let rugby = guide.iter().find(|(c, _)| key(c).replace(' ', "").contains("rugby")).map(|(_, r)| r).expect("the rugby channel");
        let times = |p: &str| rugby.iter().filter(|r| r.picture.as_deref() == Some(p)).map(|r| (r.start, r.end)).collect::<Vec<_>>();
        assert_eq!(times("a"), [(utc("2026-12-22T21:00:00Z"), utc("2026-12-22T22:45:00Z"))]);
        assert_eq!(times("b"), [(utc("2026-12-22T01:45:00Z"), utc("2026-12-22T03:30:00Z")), (utc("2026-12-22T15:00:00Z"), utc("2026-12-22T17:00:00Z"))]);
        assert_eq!(rugby.iter().find(|r| r.picture.as_deref() == Some("b")).unwrap().title, "URC: Sharks v Bulls");
        assert_eq!(times("c"), [(utc("2026-12-22T22:45:00Z"), utc("2026-12-23T00:30:00Z"))], "past midnight");
    }

    #[test]
    fn sky_sports_says_what_is_on_now() {
        let read = sky(SKY);
        let trophy = &read.iter().find(|(c, _)| c.contains('+') || c.to_lowercase().contains("plus")).expect("Sky Sports+").1[0];
        assert_eq!(trophy.title, "Live EFL Trophy: Barnet v Leicester");
        assert_eq!((trophy.start, trophy.end), (utc("2026-12-22T18:50:00Z"), utc("2026-12-22T21:00:00Z")));
        assert!(trophy.picture.as_deref().unwrap().ends_with("entityId=4813190244034755112"));
    }

    #[test]
    fn radio_times_lists_channels_and_marks_what_it_recommends() {
        let dial = radio_times_dial(DIAL).unwrap();
        assert_eq!(dial.channels.keys().map(String::as_str).collect::<Vec<_>>(), ["BBC One London", "Sky Sports Main Event"], "television only, and no address of another shape");
        let rows = radio_times_schedule(BBC_ONE, &dial.picks).unwrap();
        assert_eq!(rows.iter().map(|r| (r.title.as_str(), r.pick)).collect::<Vec<_>>(), [("EastEnders", false), ("The Secret Diary of Adrian Mole Aged 13 3/4", true)]);
        assert!(radio_times_dial("<html>Access denied</html>").is_err());
        assert!(radio_times_schedule(r#"{"statusCode":400}"#, &dial.picks).is_err());
        assert_eq!(radio_times_picture(r#"{"image":{"url":"https://images.immediate.co.uk/a.jpg"},"description":"words"}"#).unwrap(), "https://images.immediate.co.uk/a.jpg");
        assert_eq!(radio_times_picture(r#"{"image":null}"#).unwrap(), "");
    }

    #[test]
    fn a_row_is_kept_as_a_short_list_and_british_summer_time_is_an_hour_ahead() {
        let r = Row { start: 1, end: 2, title: "T".into(), picture: None, id: "b-1".into(), pick: true };
        assert_eq!(serde_json::to_string(&r).unwrap(), r#"[1,2,"T",null,"b-1",true]"#);
        assert_eq!(serde_json::from_str::<Row>(r#"[1,2,"T",null,"b-1",true]"#).unwrap(), r);
        let at = |y, m, d| uk_to_utc_ms(NaiveDate::from_ymd_opt(y, m, d).unwrap(), 20 * 60);
        assert_eq!(at(2026, 12, 22), utc("2026-12-22T20:00:00Z"));
        assert_eq!(at(2027, 7, 1), utc("2027-07-01T19:00:00Z"));
        assert_eq!(at(2027, 3, 28), utc("2027-03-28T19:00:00Z"), "the day the clocks go forward");
        assert_eq!(at(2027, 10, 31), utc("2027-10-31T20:00:00Z"), "the day they go back");
    }
}
