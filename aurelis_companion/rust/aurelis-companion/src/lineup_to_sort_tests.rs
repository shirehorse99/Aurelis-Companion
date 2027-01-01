use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;

use serde_json::{json, Value};

use super::super::{BulkAction, BulkOverrideRequest, SaveOverrideRequest, TabRef};
use super::*;
use crate::household::TempDir;

const DAY: i64 = 24 * 60 * 60 * 1000;

/// A Companion's channel list with a clock that can be moved on.
struct House {
    dir: TempDir,
    clock: Arc<AtomicI64>,
    store: LineupStore,
}

fn open(dir: &TempDir, clock: &Arc<AtomicI64>) -> LineupStore {
    let clock = clock.clone();
    LineupStore::new(dir.0.clone(), Arc::new(move || clock.load(Ordering::SeqCst)))
}

impl House {
    /// With `channels` in it since long ago.
    fn with(channels: Value) -> Self {
        let (dir, clock) = (TempDir::new(), Arc::new(AtomicI64::new(100 * DAY)));
        let store = open(&dir, &clock);
        let house = Self { dir, clock, store };
        house.report(channels);
        house.later(2);
        house
    }

    fn report(&self, channels: Value) {
        self.store.report_channels_from(serde_json::from_value(channels).unwrap(), Some("Lounge")).unwrap();
    }

    fn later(&self, days: i64) {
        self.clock.fetch_add(days * DAY, Ordering::SeqCst);
    }

    fn restart(&mut self) {
        self.store = open(&self.dir, &self.clock);
    }

    fn listed(&self) -> Vec<String> {
        self.store.to_sort().into_iter().map(|r| r.name).collect()
    }

    fn edit(&self, edit: Value) {
        self.store.save_override(serde_json::from_value::<SaveOverrideRequest>(edit).unwrap()).unwrap();
    }

    fn tab(&self, group: &str) -> super::super::TabView {
        self.store.tab_channels(&TabRef { country: "GB".into(), group: group.into(), folder: None }).unwrap()
    }

    fn numbers(&self, group: &str) -> Vec<(String, Option<i32>)> {
        self.tab(group).channels.into_iter().map(|ch| (ch.name, ch.channel_number)).collect()
    }
}

fn channel(id: &str, name: &str, category: &str) -> Value {
    json!({ "id": id, "name": name, "countryCode": "GB", "aurelisCategory": category, "genre": "UK" })
}

fn ids(list: &[&str]) -> Vec<String> {
    list.iter().map(|id| (*id).to_owned()).collect()
}

fn to(category: &str) -> Destination {
    Destination { category: Some(category.into()), ..Default::default() }
}

/// Channels to sort, for the sample pages.
pub(crate) fn sample_to_sort(store: &LineupStore) {
    store.seen.lock().unwrap().new_from_ms = Some(0);
    let new = [("U&Gold Extra", "GB", "ENTERTAINMENT", "UK Entertainment"), ("Sky Sports Darts", "GB", "SPORT", "UK: Sports"), ("BBC Earth", "CA", "DOCUMENTARIES", "CA Docs")];
    let mut list: Vec<Value> = new.iter().enumerate().map(|(i, (name, cc, group, genre))| json!({ "id": format!("new{i}"), "name": name, "countryCode": cc, "aurelisCategory": group, "genre": genre })).collect();
    store.report_channels(serde_json::from_value(json!(list)).unwrap()).unwrap();
    list = ["Univision TLnovelas", "Cine Estelar", "Canal Once", "Multimedios", "De Pelicula Clasico", "Mega TV"].iter().enumerate()
        .map(|(i, name)| json!({ "id": format!("la{i}"), "name": name, "countryCode": "US", "aurelisCategory": "OTHERS", "genre": "USA Latino" })).collect();
    list.push(json!({ "id": "nowhere", "name": "Channel Nine Hundred", "aurelisCategory": "ENTERTAINMENT", "genre": "Misc" }));
    let held: HashSet<String> = list.iter().map(|c| c["id"].as_str().unwrap().to_owned()).collect();
    store.report_channels(serde_json::from_value(json!(list)).unwrap()).unwrap();
    for (key, at) in store.seen.lock().unwrap().known.iter_mut() {
        if store.channels.lock().unwrap().values().any(|ch| held.contains(&ch.id) && seen_key(ch) == *key) {
            *at = 0;
        }
    }
}

#[test]
fn the_day_the_list_arrives_only_channels_in_no_group_are_on_it() {
    let mut house = House::with(json!([channel("bbc1", "BBC One", "ENTERTAINMENT"), channel("odd", "Cine Estelar", "OTHERS")]));
    // A Companion from before this list holds a lineup and no record of when it came.
    std::fs::remove_file(house.dir.0.join(SEEN_FILE)).unwrap();
    house.restart();
    assert_eq!(house.listed(), ["Cine Estelar"]);
    assert_eq!(house.store.to_sort_count(), ToSortCount { new: 0, ungrouped: 1 });

    // The next one a television finds is new, in whatever group it was put, and comes first.
    house.report(json!([channel("bbc1", "BBC One", "ENTERTAINMENT"), channel("odd", "Cine Estelar", "OTHERS"), channel("dave", "U&Dave Extra", "ENTERTAINMENT")]));
    assert_eq!(house.listed(), ["U&Dave Extra", "Cine Estelar"]);
    let row = &house.store.to_sort()[0];
    assert_eq!((row.new_since_ms, row.ungrouped, row.group.as_str()), (Some(102 * DAY), false, "ENTERTAINMENT"));

    // It is still new after a restart, and however long it takes somebody to look.
    house.later(20);
    house.report(json!([channel("bbc1", "BBC One", "ENTERTAINMENT"), channel("odd", "Cine Estelar", "OTHERS"), channel("dave", "U&Dave Extra", "ENTERTAINMENT")]));
    house.restart();
    assert_eq!(house.listed(), ["U&Dave Extra", "Cine Estelar"]);
}

#[test]
fn a_first_lineup_that_comes_in_pieces_is_not_new() {
    let house = House::with(json!([]));
    house.later(30);
    // The aerial first, the provider when its list has loaded.
    house.report(json!([channel("bbc1", "BBC One", "ENTERTAINMENT")]));
    house.clock.fetch_add(60_000, Ordering::SeqCst);
    house.report(json!([channel("bbc1", "BBC One", "ENTERTAINMENT"), channel("sky", "Sky Max", "ENTERTAINMENT")]));
    assert!(house.listed().is_empty(), "{:?}", house.listed());
    house.later(2);
    house.report(json!([channel("bbc1", "BBC One", "ENTERTAINMENT"), channel("sky", "Sky Max", "ENTERTAINMENT"), channel("new", "Sky Mix", "ENTERTAINMENT")]));
    assert_eq!(house.listed(), ["Sky Mix"]);
}

#[test]
fn a_channel_the_house_has_had_is_not_new() {
    let house = House::with(json!([channel("bbc1", "BBC One", "ENTERTAINMENT"), channel("cn", "Cartoon Network", "CHILDREN"), channel("gold", "U&Gold", "ENTERTAINMENT")]));
    // An update of Aurelis merges differently: every id is another one, and a name is spaced another way.
    house.report(json!([channel("x1", "BBC ONE", "ENTERTAINMENT"), channel("x2", "Cartoon Network", "CHILDREN"), channel("x3", "U & Gold", "ENTERTAINMENT")]));
    assert!(house.listed().is_empty(), "{:?}", house.listed());

    // Away for a month, then back.
    house.report(json!([channel("x1", "BBC One", "ENTERTAINMENT")]));
    house.later(30);
    house.report(json!([channel("x1", "BBC One", "ENTERTAINMENT"), channel("x2", "Cartoon Network", "CHILDREN")]));
    assert!(house.listed().is_empty(), "{:?}", house.listed());

    // Its country is read better than before: the same channel, once.
    let in_country = |id: &str, cc: &str| json!({ "id": id, "name": "Cartoon Network", "countryCode": cc, "aurelisCategory": "CHILDREN" });
    house.report(json!([channel("x1", "BBC One", "ENTERTAINMENT"), in_country("x4", "US")]));
    assert!(house.listed().is_empty(), "{:?}", house.listed());
    // A second country's channel of that name beside it is another channel.
    house.report(json!([channel("x1", "BBC One", "ENTERTAINMENT"), in_country("x4", "US"), in_country("x5", "CA")]));
    assert_eq!(house.store.to_sort().into_iter().map(|r| r.country).collect::<Vec<_>>(), ["CA"]);
}

#[test]
fn a_match_is_not_a_new_channel() {
    let house = House::with(json!([channel("bbc1", "BBC One", "ENTERTAINMENT")]));
    house.report(json!([
        channel("bbc1", "BBC One", "ENTERTAINMENT"),
        channel("e1", "EFL 04: Crewe v Barrow", "SPORT_EXTRA"),
        channel("e2", "Peacock 11 | Lakers @ Bulls", "SPORT_EXTRA"),
        channel("e3", "Event 3 19:45", "SPORT"),
        channel("s", "Sky Sports Darts", "SPORT"),
        channel("t", "Tom vs Jerry", "CHILDREN")
    ]));
    assert_eq!(house.listed(), ["Sky Sports Darts", "Tom vs Jerry"]);
}

#[test]
fn what_has_been_dealt_with_is_not_listed() {
    let all = json!([
        channel("moved", "Cine One", "OTHERS"), channel("hidden", "Cine Two", "OTHERS"), channel("left", "Cine Three", "OTHERS"),
        channel("adult", "Cine Four", "ADULT"), channel("still", "Cine Five", "OTHERS"),
        { "id": "stateless", "name": "Cine Six", "aurelisCategory": "MOVIES" }
    ]);
    let mut house = House::with(all.clone());
    assert_eq!(house.listed(), ["Cine Five", "Cine One", "Cine Three", "Cine Two", "Cine Six"], "no adult channel");
    house.edit(json!({ "channelId": "moved", "category": "MOVIES" }));
    house.edit(json!({ "channelId": "hidden", "hidden": true }));
    let served = house.store.overrides_etag();
    assert_eq!(house.store.leave_in_place(&ids(&["left"])), Ok(1));
    assert_eq!(house.listed(), ["Cine Five", "Cine Six"]);
    assert_eq!(house.store.overrides_etag(), served, "the list is this page's own: the televisions hear nothing of it");
    house.restart();
    house.report(all);
    assert_eq!(house.listed(), ["Cine Five", "Cine Six"]);
    // Put back to automatic, it is in no group again.
    house.store.delete_override("moved").unwrap();
    assert_eq!(house.listed(), ["Cine Five", "Cine One", "Cine Six"]);
    assert!(house.store.leave_in_place(&[]).is_err());
}

#[test]
fn channels_moved_together_go_to_the_end_of_a_group_in_order() {
    let mut news = channel("n1", "Sky News", "NEWS");
    news["channelNumber"] = json!(501);
    // Its provider's number is one the group has given to another channel.
    let mut clash = channel("a", "Cine One", "OTHERS");
    clash["channelNumber"] = json!(501);
    let house = House::with(json!([news, channel("n2", "BBC News", "NEWS"), clash, channel("b", "Cine Two", "OTHERS")]));
    house.store.report_channels_from(serde_json::from_value(json!([channel("b-other", "Cine Two", "OTHERS")])).unwrap(), Some("Bedroom")).unwrap();
    house.store.set_tab_order(&TabRef { country: "GB".into(), group: "NEWS".into(), folder: None }, &ids(&["n2", "n1"])).unwrap();
    assert_eq!(house.listed(), ["Cine One", "Cine Two"], "two televisions' ids of one channel are one row");

    let told = house.store.generation.load(Ordering::SeqCst);
    assert_eq!(house.store.file_channels(&ids(&["a", "b", "never-was"]), &to("NEWS")), Ok(Moved { moved: 2, gone: 1 }));
    assert_eq!(house.store.generation.load(Ordering::SeqCst), told + 1, "the televisions change once");
    let named = |n: &str, d| (n.to_owned(), Some(d));
    assert_eq!(house.numbers("NEWS"), [named("BBC News", 501), named("Sky News", 502), named("Cine One", 503), named("Cine Two", 504)]);
    assert_eq!(house.store.get_override("b-other").unwrap().channel_number, Some(504), "the other television's id goes too");
    assert!(house.listed().is_empty());
}

#[test]
fn a_group_nobody_has_ordered_stays_in_its_own_order() {
    let mut one = channel("a", "Cine One", "OTHERS");
    one["channelNumber"] = json!(7);
    let mut other = channel("m", "Film4", "MOVIES");
    other["channelNumber"] = json!(7);
    let house = House::with(json!([one, channel("b", "Cine Two", "OTHERS"), other]));
    // Others has been put in order, so its channels carry numbers of the household's.
    house.store.set_tab_order(&TabRef { country: "GB".into(), group: "OTHERS".into(), folder: Some("UK".into()) }, &ids(&["b", "a"])).unwrap();
    assert!(house.store.get_override("a").unwrap().channel_number.is_some());
    house.store.file_channels(&ids(&["a", "b"]), &to("MOVIES")).unwrap();
    let view = house.tab("MOVIES");
    assert_eq!(view.channels.len(), 3);
    assert!(!view.tab.managed, "an old group's number must not put this one in order");
}

#[test]
fn a_move_reaches_folders_and_countries() {
    let us = |id: &str, name: &str| json!({ "id": id, "name": name, "countryCode": "US", "aurelisCategory": "OTHERS", "genre": "USA Latino" });
    let house = House::with(json!([us("a", "Canal Once"), us("b", "Mega TV"), us("c", "Cine Estelar"), { "id": "d", "name": "Nowhere TV", "aurelisCategory": "MOVIES" }]));
    let latino = house.store.add_household_folder("INTERNATIONAL", None, "Latino").unwrap();
    let place = |folder: Option<&str>, country: Option<&str>| Destination { category: Some("INTERNATIONAL".into()), folder: folder.map(str::to_owned), country: country.map(str::to_owned) };
    house.store.file_channels(&ids(&["a"]), &place(Some(&latino), None)).unwrap();
    house.store.file_channels(&ids(&["b"]), &place(Some(&latino), Some("GB"))).unwrap();
    let at = |id: &str| {
        let ch = house.store.get_channels().into_iter().find(|ch| ch.id == id).unwrap();
        let group = dial_group(&ch);
        (group.country, group.category, group.folder)
    };
    assert_eq!(at("a"), ("US".into(), "International".into(), Some(latino.clone())));
    assert_eq!(at("b"), ("GB".into(), "International".into(), Some(latino.clone())));

    // A country alone: it keeps its group, and is no longer without one.
    assert_eq!(house.listed(), ["Nowhere TV", "Cine Estelar"]);
    house.store.file_channels(&ids(&["d"]), &Destination { country: Some("GB".into()), ..Default::default() }).unwrap();
    assert_eq!(at("d"), ("GB".into(), "Movies".into(), None));
    assert_eq!(house.listed(), ["Cine Estelar"]);

    // A folder that gives its channels a country: one that leaves it stays in that country.
    house.store.save_folder_country("INTERNATIONAL", &latino, "CA", false).unwrap();
    assert_eq!(at("a").0, "CA");
    house.store.file_channels(&ids(&["a"]), &to("MOVIES")).unwrap();
    assert_eq!(at("a"), ("CA".into(), "Movies".into(), None));
}

#[test]
fn a_move_that_cannot_be_made_changes_nothing() {
    let house = House::with(json!([channel("a", "Cine One", "OTHERS")]));
    let before = house.store.get_overrides();
    let gone = Destination { category: Some("MOVIES".into()), folder: Some("Deleted".into()), country: None };
    for (list, place, why) in [
        (ids(&["a"]), to("HC_9"), "deleted"),
        (ids(&["a"]), gone, "deleted or renamed"),
        (ids(&["a"]), Destination::default(), "Choose where"),
        (ids(&["never-was"]), to("MOVIES"), "No television has"),
        (Vec::new(), to("MOVIES"), "Tick at least one"),
    ] {
        let said = house.store.file_channels(&list, &place).unwrap_err();
        assert!(said.contains(why), "{said}");
    }
    assert_eq!(house.store.get_overrides(), before);
    assert_eq!(house.listed(), ["Cine One"]);
}

/// "Entertainment" was read as Local's key, so a folder in it never gave its channels its country.
#[test]
fn a_folder_in_entertainment_gives_its_channels_its_country() {
    for (key, label) in super::super::AURELIS_GROUPS {
        let category = super::super::tab_category(label);
        let back = dial_category_key(category).unwrap();
        assert!(back == *key || *key == "LOCAL" && back == "ENTERTAINMENT", "{key} became {back}");
    }
    let house = House::with(json!([channel("a", "Cine One", "OTHERS")]));
    let folder = house.store.save_folder_country("ENTERTAINMENT", "Abroad", "CA", true).unwrap();
    house.store.file_channels(&ids(&["a"]), &Destination { folder: Some(folder), ..to("ENTERTAINMENT") }).unwrap();
    assert_eq!(house.store.get_channels()[0].country_code.as_deref(), Some("CA"));
}

/// 42 numbers of the household's list were each held by two televisions' ids of one channel, and the
/// Spreadsheet refused every move of anything because of them (found 1 Jan 2027).
#[test]
fn twins_on_one_number_do_not_stop_the_spreadsheets_moves() {
    let numbered = |id: &str, name: &str, category: &str, n: i32| { let mut c = channel(id, name, category); c["channelNumber"] = json!(n); c };
    let house = House::with(json!([
        numbered("fox", "Fox Sports 501", "SPORT", 401), numbered("fox-other", "FOX Sports 501", "SPORT", 401),
        numbered("cine", "Cine One", "OTHERS", 9), numbered("film", "Film4", "MOVIES", 9), channel("b", "Cine Two", "OTHERS")
    ]));
    let file = |list: &[&str], key: &str| house.store.bulk_update(BulkOverrideRequest {
        channel_ids: ids(list), action: BulkAction::SetGroup { category: Some(key.into()), sports_extra_group: None },
    });
    assert_eq!(file(&["b"], "MOVIES"), Ok(1));
    assert_eq!(file(&["fox", "fox-other"], "NEWS"), Ok(2));
    let said = file(&["cine"], "MOVIES").unwrap_err();
    assert!(said.contains("Film4") && said.contains("Cine One"), "a real clash is still refused: {said}");
}

#[tokio::test]
async fn the_page_lists_them_and_moves_them() {
    use axum::body::{to_bytes, Body};
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    let dir = TempDir::new();
    let mut config = crate::state::test_config();
    config.data_dir = dir.0.clone();
    let state = Arc::new(crate::state::test_state(config));
    state.lineup.report_channels(serde_json::from_value(json!([
        channel("a", "</script>Cine One", "OTHERS"), channel("b", "Cine Two", "OTHERS"), channel("c", "Cine Three", "OTHERS"), channel("bbc1", "BBC One", "ENTERTAINMENT")
    ])).unwrap()).unwrap();
    let app = crate::router(state.clone());
    let send = |method: &str, uri: &str, body: Option<Value>, origin: &str, from: &str| {
        let request = Request::builder().method(method).uri(uri).header("host", "ha.local:8765").header("origin", origin)
            .header("content-type", "application/json")
            .extension(axum::extract::ConnectInfo(from.parse::<std::net::SocketAddr>().unwrap()))
            .body(body.map_or(Body::empty(), |v| Body::from(v.to_string()))).unwrap();
        let app = app.clone();
        async move {
            let answer = app.oneshot(request).await.unwrap();
            let status = answer.status();
            (status, String::from_utf8(to_bytes(answer.into_body(), 4 << 20).await.unwrap().to_vec()).unwrap())
        }
    };
    let (here, itself) = ("http://ha.local:8765", "127.0.0.1:8765");

    let (_, html) = send("GET", "/lineup?list=to-sort", None, here, itself).await;
    assert!(html.contains("\"toSort\":[") && html.contains("id=\"sort-view\"") && !html.contains("</script>Cine"));
    let (_, html) = send("GET", "/lineup", None, here, itself).await;
    assert!(!html.contains("\"toSort\":[") && html.contains("\"toSortCount\":{\"new\":0,\"ungrouped\":3}"));
    assert!(crate::status_page::render(&state.page_view(), true).contains("3 channels in no group. <a href=\"lineup?list=to-sort\">Sort them</a>"));

    let r#move = json!({ "action": "move", "ids": ["a", "b"], "moveToGroup": "MOVIES" });
    for (origin, from) in [("http://evil.example", itself), (here, "203.0.113.7:5000")] {
        let (status, _) = send("POST", "/ui/to_sort", Some(r#move.clone()), origin, from).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{origin} {from}");
    }
    let (status, body) = send("POST", "/ui/to_sort", Some(r#move), here, itself).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let answer: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(answer["message"], "Moved 2 channels to Movies.");
    assert_eq!(answer["toSort"].as_array().unwrap().len(), 1);
    assert!(answer["tabs"].as_array().unwrap().iter().any(|t| t["group"] == "MOVIES" && t["count"] == 2));

    let (_, body) = send("POST", "/ui/to_sort", Some(json!({ "action": "leave", "ids": ["c"] })), here, itself).await;
    assert!(body.contains("Cine Three stays where it is.") && body.contains("\"toSort\":[]"), "{body}");
    assert!(!crate::status_page::render(&state.page_view(), true).contains("to-sort"), "nothing waiting, nothing said");
    for (bad, why) in [
        (json!({ "action": "move", "ids": ["c"], "moveToGroup": "NONSENSE" }), "from the list"),
        (json!({ "action": "move", "ids": ["c"], "countryCode": "Britain" }), "two-letter"),
        (json!({ "action": "burn", "ids": ["c"] }), "Unknown action"),
    ] {
        let (status, body) = send("POST", "/ui/to_sort", Some(bad), here, itself).await;
        assert!(status == StatusCode::BAD_REQUEST && body.contains(why), "{body}");
    }
}
