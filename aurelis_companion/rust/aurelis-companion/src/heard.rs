//! What the Companion heard in a recording, written out for somebody to read: every silence, and how loud
//! it was ten times a second. For when adverts are left in, or a scene is missing (owner, 1 Jan 2027: "the
//! adverts are taken out, some adverts which are owned by the channel ... these are still left in"). The
//! rules in `adverts.rs` were each worked out from a file like this, and until now one could only be had by
//! copying a recording off the computer.
//!
//! It holds times and levels: nothing of what was said, no address and no login.

use crate::adverts;
use crate::state::AppState;
use crate::ts_file::{self, Reading, SECOND};
use axum::extract::{ConnectInfo, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use std::collections::HashMap;
use std::fmt::Write;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

/// One file at a time: each is read from end to end, and a television may be reading from the same disk.
static LISTENING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn plain(status: StatusCode, says: impl Into<String>) -> Response {
    (status, [(header::CONTENT_TYPE, "text/plain; charset=utf-8")], says.into()).into_response()
}

/// `/diagnostics/heard?id=<recording>`, for whoever may see Diagnostics.
pub async fn route(State(state): State<Arc<AppState>>, peer: Option<ConnectInfo<SocketAddr>>, headers: HeaderMap, Query(q): Query<HashMap<String, String>>) -> Response {
    if !crate::lineup_editor_request(peer, &headers) {
        return plain(StatusCode::FORBIDDEN, "Diagnostics is only available from Home Assistant or this machine");
    }
    let Some(entry) = q.get("id").and_then(|id| state.dvr.get(id)) else {
        return plain(StatusCode::NOT_FOUND, "There is no such recording");
    };
    let Ok(_one) = LISTENING.try_lock() else {
        return plain(StatusCode::TOO_MANY_REQUESTS, "Another recording is being listened to. Try again in a minute");
    };
    let path = state.dvr.file_path(&entry.id);
    let (dvr, id) = (state.dvr.clone(), entry.id.clone());
    let job = tokio::task::spawn_blocking(move || {
        let file = std::fs::File::open(path).map_err(|e| format!("its file could not be opened: {e}"))?;
        ts_file::read_with_levels(file, |_| {
            std::thread::sleep(Duration::from_millis(10));
            if dvr.get(&id).is_some() { Ok(()) } else { Err("it was deleted".into()) }
        })
    });
    match job.await {
        Ok(Ok(reading)) => {
            let taken = entry.download.as_ref().and_then(|d| d.adverts.as_ref()).map_or(0, |a| a.breaks);
            plain(StatusCode::OK, write(&format!("{} on {}, {} breaks already taken out", entry.title, entry.channel_name, taken), &reading))
        }
        Ok(Err(why)) => plain(StatusCode::INTERNAL_SERVER_ERROR, format!("It could not be listened to: {why}")),
        Err(e) => plain(StatusCode::INTERNAL_SERVER_ERROR, format!("Listening to it failed: {e}")),
    }
}

/// A level as one character: `0` is silence, and each step up the digits and then the alphabet is 2 dB.
fn mark(peak: f32) -> char {
    let steps = if peak > 0.0 { ((20.0 * peak.log10() + 72.0) / 2.0).clamp(0.0, 35.0) as u32 } else { 0 };
    char::from_digit(steps, 36).unwrap_or('?').to_ascii_uppercase()
}

fn write(name: &str, r: &Reading) -> String {
    let s = |t: i64| (t - r.from) as f64 / SECOND as f64;
    let mut out = format!("{name}\n{:.3} seconds, {} pictures, {} whole ones, {} frames of sound, {} unread\n", s(r.to), r.pictures, r.keys.len(), r.sound, r.bad_sound);
    if let Some(at) = r.joined {
        let _ = writeln!(out, "its clock jumps at {:.3}", s(at));
    }
    for b in adverts::breaks(&r.silences) {
        let _ = writeln!(out, "break {:.3} {:.3} exact {}", s(b.first.0), s(b.last.1), b.exact);
    }
    out.push_str("\nsilences: from, to, length, whole pictures in it\n");
    for q in &r.silences {
        let keys: Vec<String> = r.keys.iter().filter(|k| k.at >= q.0 - SECOND / 10 && k.at <= q.1 + SECOND / 10).map(|k| format!("{:.3}", s(k.at))).collect();
        let _ = writeln!(out, "{:.3} {:.3} {:.3} {}", s(q.0), s(q.1), (q.1 - q.0) as f64 / SECOND as f64, keys.join(" "));
    }
    let _ = writeln!(out, "\nlevels: ten a second from {:.3}, 2 dB a step, a minute to a line", s(r.levels_from));
    for minute in r.levels.chunks(600) {
        out.extend(minute.iter().map(|p| mark(*p)));
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adverts::tests::{made, JOINS};

    #[test]
    fn what_was_heard_is_written_out_with_its_silences_and_levels() {
        let reading = ts_file::read_with_levels(&made(200.0, &JOINS)[..], |_| Ok(())).unwrap();
        let page = write("Vera on ITV1", &reading);
        assert!(page.starts_with("Vera on ITV1\n"), "{page}");
        let silences = page.split("silences:").nth(1).unwrap().split("\n\n").next().unwrap();
        assert_eq!(silences.lines().count(), 1 + JOINS.len(), "{silences}");
        let levels: String = page.split("a minute to a line\n").nth(1).unwrap().split_whitespace().collect();
        assert!((1990..=2010).contains(&levels.len()), "{}", levels.len());
        // Quiet in the middle of a join and loud a second either side of it.
        assert_eq!(&levels[799..801], "00", "{}", &levels[790..810]);
        assert!(levels[785..790].chars().all(|c| c != '0') && levels[810..815].chars().all(|c| c != '0'), "{}", &levels[780..820]);
    }

    #[test]
    fn a_level_is_one_character_and_two_decibels() {
        assert_eq!([0.0, 0.001, 0.01, 0.1, 1.0].map(mark), ['0', '6', 'G', 'Q', 'Z']);
    }

    /// The same file read as the adverts are looked for keeps no levels: two hours of them would only be thrown away.
    #[test]
    fn levels_are_only_kept_when_asked_for() {
        assert!(ts_file::read(&made(30.0, &[])[..], |_| Ok(())).unwrap().levels.is_empty());
    }

    /// The same for a file on this computer:
    /// `READ_TS=<file> cargo test -p aurelis-companion --release writes_what_is_heard -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn writes_what_is_heard_in_a_real_file() {
        let path = std::env::var("READ_TS").unwrap();
        println!("{}", write(&path, &ts_file::read_with_levels(std::fs::File::open(&path).unwrap(), |_| Ok(())).unwrap()));
    }

    /// Its silences and its print, as JSON, for looking at a file outside.
    #[test]
    #[ignore]
    fn writes_the_print_of_a_real_file() {
        let r = ts_file::read(std::fs::File::open(std::env::var("READ_TS").unwrap()).unwrap(), |_| Ok(())).unwrap();
        println!("{}", serde_json::json!({"from": r.from, "to": r.to, "silences": r.silences, "print_from": r.print.from, "print": r.print.steps, "seams": r.seams,
            "keys": r.keys.iter().map(|k| k.at).collect::<Vec<_>>()}));
    }

    /// Which of its clips are heard again, and where.
    #[test]
    #[ignore]
    fn writes_what_is_heard_again_in_a_real_file() {
        let r = ts_file::read(std::fs::File::open(std::env::var("READ_TS").unwrap()).unwrap(), |_| Ok(())).unwrap();
        let (s, began) = (|t: i64| (t - r.from) as f64 / ts_file::SECOND as f64, std::time::Instant::now());
        let found = crate::again::clips(&r.silences, &r.print, |_| true);
        println!("{:.0} s long, {} silences, looked in {:.2} s", s(r.to), r.silences.len(), began.elapsed().as_secs_f64());
        for c in found {
            println!("{:.2} to {:.2} ({:.2}) heard at {:?}", s(c.before.1), s(c.after.0), s(c.after.0) - s(c.before.1), c.heard.iter().map(|h| (s(*h) * 100.0).round() / 100.0).collect::<Vec<_>>());
        }
        println!("seams {:?}", r.seams.iter().map(|h| (s(*h) * 100.0).round() / 100.0).collect::<Vec<_>>());
    }
}
