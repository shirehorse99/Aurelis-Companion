//! Channels waiting for somebody to put them in the right group: the ones that are new to the house,
//! and the ones Aurelis could not file (owner, 1 Jan 2027: "list any new channels and channels not in
//! any group in a list in a seperate folder so that they can easily be moved and sorted").
//!
//! The list is this Companion's own. It is no group: a channel on it stays where the televisions draw
//! it until it is moved, and nothing here is sent to them except a move.
//!
//! What is new is decided by the channel's name in its country, never by its id: an id follows the way
//! a television merges its copies, so an update of Aurelis can change thousands of them at once.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use super::{
    apply_sports_folder_country, channel_dial, dial_category_key, dial_country, dial_group, dial_pool, default_dial_base,
    effective_channel, matches_sports_folder, projected_channel_dial, twin_name_key, was_reported_as_adult, write_atomic,
    ChannelOverride, ChannelSummary, DialGroup, LineupStore,
};

const SEEN_FILE: &str = "lineup_seen.json";

/// A Companion that starts with no lineup is given it in pieces, as each television and provider
/// reports for the first time. None of that is new.
const FIRST_DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// Which channels this house has had, so that a new one can be told.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(super) struct Seen {
    /// A channel first seen from this moment on is new. None until there has been a lineup to start from.
    new_from_ms: Option<i64>,
    /// When each channel was first seen, by [`seen_key`]. 0: it was here when the list began.
    known: BTreeMap<String, i64>,
    /// Channels somebody has said are right where they are.
    settled: BTreeSet<String>,
}

/// The channel itself: its country and its name, without case, spaces or punctuation.
fn seen_key(channel: &ChannelSummary) -> String {
    format!("{}|{}", dial_country(channel.country_code.as_deref()), twin_name_key(&channel.name))
}

/// A provider's event channel renames itself for each match, so its name is the match's and not a
/// channel's: it would be new every day.
fn is_named_for_an_event(channel: &ChannelSummary) -> bool {
    static EVENT: OnceLock<regex::Regex> = OnceLock::new();
    let sport = channel.aurelis_category.as_deref().is_some_and(|c| c.starts_with("SPORT"));
    sport && EVENT.get_or_init(|| regex::Regex::new(r"(?i)\w\s+(?:vs?\.?|@)\s+\w|\b\d{1,2}[:.]\d{2}\b").unwrap()).is_match(&channel.name)
}

impl Seen {
    /// What was saved, or a start from the channels this Companion already holds: the day the list
    /// arrives, a lineup of thousands is not thousands of new channels.
    pub(super) fn load(dir: &Path, channels: &HashMap<String, ChannelSummary>) -> Self {
        let saved = match std::fs::read(dir.join(SEEN_FILE)) {
            Ok(bytes) => serde_json::from_slice::<Seen>(&bytes)
                .map_err(|e| eprintln!("lineup: {SEEN_FILE} could not be read ({e}); every channel held now counts as known"))
                .ok(),
            Err(_) => None,
        };
        let mut seen = saved.unwrap_or_default();
        if seen.new_from_ms.is_none() && !channels.is_empty() {
            seen.note(channels, &channels.keys().cloned().collect(), 0);
            seen.new_from_ms = Some(0);
            seen.save(dir);
        }
        seen
    }

    fn save(&self, dir: &Path) {
        let written = serde_json::to_vec(self).map_err(|e| e.to_string()).and_then(|bytes| write_atomic(dir, SEEN_FILE, &bytes));
        if let Err(e) = written {
            eprintln!("lineup: which channels are new could not be saved ({e}); it is tried again when it next changes");
        }
    }

    /// Takes note of the lineup as it is now. `held` is the ids that were in it before. Answers with the
    /// names that are new.
    fn note(&mut self, channels: &HashMap<String, ChannelSummary>, held: &HashSet<String>, now: i64) -> Vec<String> {
        if channels.is_empty() {
            return Vec::new();
        }
        let new_from = *self.new_from_ms.get_or_insert(now + FIRST_DAY_MS);
        let here: HashSet<String> = channels.values().map(seen_key).collect();
        // Every country a name was known in before this, so that one moved between countries by a
        // better reading of its name is not taken for another channel.
        let mut known_in: HashMap<String, Vec<String>> = HashMap::new();
        for key in self.known.keys() {
            if let Some((_, name)) = key.split_once('|') {
                known_in.entry(name.to_owned()).or_default().push(key.clone());
            }
        }
        let mut new = Vec::new();
        for channel in channels.values() {
            let key = seen_key(channel);
            if self.known.contains_key(&key) || is_named_for_an_event(channel) {
                continue;
            }
            let (_, name) = key.split_once('|').unwrap_or_default();
            let was = known_in.get_mut(name).and_then(|keys| {
                keys.iter().position(|other| !here.contains(other)).map(|i| keys.swap_remove(i))
            });
            let (at, settled) = match &was {
                // It is that one, in its right country now, so it is no longer known in the old one.
                Some(other) => (self.known.remove(other).unwrap_or(0), self.settled.remove(other)),
                None if now < new_from || held.contains(&channel.id) => (0, false),
                None => (now, false),
            };
            if settled {
                self.settled.insert(key.clone());
            }
            if was.is_none() && at > 0 {
                new.push(channel.name.clone());
            }
            self.known.insert(key, at);
        }
        new.sort();
        new
    }

    fn new_since(&self, channel: &ChannelSummary) -> Option<i64> {
        self.known.get(&seen_key(channel)).copied().filter(|at| *at > 0)
    }
}

/// One channel on the list: see [`LineupStore::to_sort`].
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToSort {
    pub id: String,
    pub name: String,
    /// "UNKNOWN" when it has none.
    pub country: String,
    /// The category it is drawn in for now ("ENTERTAINMENT", "HC_3"), and the folder.
    pub group: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    /// What its provider files it under.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub logo: Option<String>,
    /// When it was first seen, if it is new to the house.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_since_ms: Option<i64>,
    /// Aurelis found no category for it, or no country.
    pub ungrouped: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct ToSortCount {
    pub new: usize,
    /// The rest: in no group, and not new.
    pub ungrouped: usize,
}

impl ToSortCount {
    pub fn of(rows: &[ToSort]) -> Self {
        let new = rows.iter().filter(|r| r.new_since_ms.is_some()).count();
        Self { new, ungrouped: rows.len() - new }
    }
}

/// Where channels are being moved to. What is left out stays as it is.
#[derive(Debug, Clone, Default)]
pub struct Destination {
    /// A category's key ("NEWS", "HC_3") and a folder in it.
    pub category: Option<String>,
    pub folder: Option<String>,
    pub country: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Moved {
    pub moved: usize,
    /// Channels no television has any more.
    pub gone: usize,
}

/// Every id that is the same channel as each of `ids` (see [`super::TabView::twins`]), those first.
fn with_twins<'a>(
    channels: &'a HashMap<String, ChannelSummary>,
    overrides: &HashMap<String, ChannelOverride>,
    ids: &[String],
) -> Vec<Vec<&'a ChannelSummary>> {
    let key = |channel: &ChannelSummary| {
        let me = effective_channel(channel, overrides.get(&channel.id));
        (dial_group(&me), twin_name_key(&me.name))
    };
    let mut same: HashMap<_, Vec<&ChannelSummary>> = HashMap::new();
    for channel in channels.values() {
        same.entry(key(channel)).or_default().push(channel);
    }
    let mut taken = HashSet::new();
    ids.iter().filter_map(|id| channels.get(id)).filter_map(|channel| {
        let all = same.get(&key(channel)).cloned().unwrap_or_else(|| vec![channel]);
        taken.insert(all.iter().map(|c| c.id.as_str()).min()?).then_some(all)
    }).collect()
}

impl LineupStore {
    /// Told of each report once the lineup holds it: see [`Seen::note`].
    pub(super) fn note_new_channels(&self, channels: &HashMap<String, ChannelSummary>, held: &HashSet<String>, reporter: Option<&str>) {
        let mut seen = self.seen.lock().unwrap();
        let before = seen.known.len();
        let new = seen.note(channels, held, (self.wall)());
        if !new.is_empty() {
            let some = new.iter().take(5).map(String::as_str).collect::<Vec<_>>().join(", ");
            let more = if new.len() > 5 { format!(" and {} more", new.len() - 5) } else { String::new() };
            eprintln!("lineup: {} new to the house from '{}', on the list to sort: {some}{more}", new.len(), reporter.unwrap_or("a television"));
        }
        if seen.known.len() != before {
            seen.save(&self.dir);
        }
    }

    /// The channels waiting to be sorted, the newest first, then those in no group.
    ///
    /// Not listed: a channel somebody has moved or hidden here, one they have said is right where it
    /// is, and an adult one, which has its own category whatever is chosen.
    pub fn to_sort(&self) -> Vec<ToSort> {
        let channels = self.channels.lock().unwrap();
        let overrides = self.overrides.lock().unwrap();
        let household = self.household_groups();
        let seen = self.seen.lock().unwrap();
        let mut rows: HashMap<(DialGroup, String), ToSort> = HashMap::new();
        for channel in channels.values() {
            let row = overrides.get(&channel.id);
            let placed = row.is_some_and(|row| row.category.is_some() || row.sports_extra_group.as_deref().is_some_and(|f| !f.is_empty()));
            if placed {
                continue;
            }
            let new_since_ms = seen.new_since(channel);
            // Nearly every channel is neither, and this is asked each time a page is drawn. Norway's
            // code is also how "No event" was once read, which is put right further down.
            let country = dial_country(row.and_then(|row| row.country_code.as_deref()).or(channel.country_code.as_deref()));
            let may_be_ungrouped = matches!(country.as_str(), "UNKNOWN" | "NO")
                || channel.aurelis_category.as_deref().is_none_or(|c| c.eq_ignore_ascii_case("OTHERS") || super::aurelis_group_key(c).is_none());
            if !(may_be_ungrouped || new_since_ms.is_some()) || was_reported_as_adult(channel) || seen.settled.contains(&seen_key(channel)) {
                continue;
            }
            let mut me = effective_channel(channel, row);
            apply_sports_folder_country(&mut me, &household);
            let group = dial_group(&me);
            let ungrouped = group.category == "Others" || group.country == "UNKNOWN";
            if me.hidden == Some(true) || !(ungrouped || new_since_ms.is_some()) {
                continue;
            }
            let found = ToSort {
                id: me.id.clone(),
                country: group.country.clone(),
                group: dial_category_key(&group.category).unwrap_or_else(|| "OTHERS".into()),
                // Others is drawn by the provider's own names for things, which are no folders of the house's.
                folder: group.folder.clone().filter(|_| group.category != "Others"),
                provider: me.original_genre.clone().or_else(|| me.genre.clone()).filter(|g| !g.trim().is_empty()),
                logo: me.logo_url.clone().filter(|url| super::is_valid_logo_url(url)),
                new_since_ms,
                ungrouped,
                name: me.name.clone(),
            };
            // The same channel from two televisions is one row, and its id is the same one each time.
            let held = rows.entry((group, twin_name_key(&me.name))).or_insert_with(|| found.clone());
            if found.id < held.id {
                *held = found;
            }
        }
        let mut rows: Vec<ToSort> = rows.into_values().collect();
        rows.sort_by_cached_key(|r| (std::cmp::Reverse(r.new_since_ms), r.country.clone(), r.provider.clone(), r.name.to_lowercase(), r.id.clone()));
        rows
    }

    pub fn to_sort_count(&self) -> ToSortCount {
        ToSortCount::of(&self.to_sort())
    }

    /// Takes channels off the list: they are right where they are. Answers with how many.
    pub fn leave_in_place(&self, ids: &[String]) -> Result<usize, String> {
        let channels = self.channels.lock().unwrap();
        let overrides = self.overrides.lock().unwrap();
        let found = with_twins(&channels, &overrides, ids);
        if found.is_empty() {
            return Err("Tick at least one channel first.".into());
        }
        let mut seen = self.seen.lock().unwrap();
        seen.settled.extend(found.iter().flatten().map(|channel| seen_key(channel)));
        seen.save(&self.dir);
        Ok(found.len())
    }

    /// Moves channels to a category, a folder or a country, all in one write, so the televisions change
    /// once. A channel that arrives in a group the household has put in order goes to the end of it: with
    /// the number it came with it would land anywhere, or on a number another channel has.
    pub fn file_channels(&self, ids: &[String], to: &Destination) -> Result<Moved, String> {
        let now = (self.wall)();
        let channels = self.channels.lock().unwrap();
        let mut overrides = self.overrides.lock().unwrap();
        let household = self.household_groups();
        let folder = to.folder.as_deref().map(str::trim).filter(|f| !f.is_empty());
        if to.category.is_none() && to.country.is_none() {
            return Err("Choose where to move them first.".into());
        }
        if let Some(key) = &to.category {
            if !household.knows(key) {
                return Err("That category has been deleted. Choose another.".into());
            }
            let reported = || key == "SPORT_EXTRA" && channels.values().filter_map(|ch| ch.sports_extra_group.as_deref())
                .any(|bank| folder.is_some_and(|f| matches_sports_folder(bank, f)));
            if folder.is_some_and(|f| !household.folders_of(key).iter().any(|known| known == f)) && !reported() {
                return Err("That folder has been deleted or renamed. Choose another.".into());
            }
        }
        let gone = ids.iter().filter(|id| !channels.contains_key(*id)).count();
        let sets = with_twins(&channels, &overrides, ids);
        if sets.is_empty() {
            return Err(if gone > 0 { "No television has those channels any more. Reload the page." } else { "Tick at least one channel first." }.into());
        }
        let moving: HashSet<&str> = sets.iter().flatten().map(|ch| ch.id.as_str()).collect();

        // What is in each group already, without the ones being moved: whether the household has put it
        // in order, and the highest number in use.
        let mut ordered: HashSet<DialGroup> = HashSet::new();
        let mut highest: HashMap<DialGroup, i64> = HashMap::new();
        for id in channels.keys().chain(overrides.keys().filter(|id| !channels.contains_key(*id))) {
            if moving.contains(id.as_str()) {
                continue;
            }
            let row = overrides.get(id);
            let (group, number) = projected_channel_dial(channels.get(id), row, &household);
            if let Some(number) = number {
                let top = highest.entry(dial_pool(&group)).or_insert(0);
                *top = (*top).max(i64::from(number));
            }
            if channels.contains_key(id) && row.is_some_and(|row| row.channel_number.is_some() || row.position.is_some()) {
                ordered.insert(group);
            }
        }

        let mut updated = overrides.clone();
        for set in &sets {
            // One number for the channel, whichever television's id it is under.
            let mut given: HashMap<DialGroup, i32> = HashMap::new();
            for channel in set {
                let (from, _) = projected_channel_dial(Some(channel), overrides.get(&channel.id), &household);
                let row = updated.entry(channel.id.clone()).or_insert_with(|| ChannelOverride::new(channel.id.clone(), now));
                if let Some(key) = &to.category {
                    row.category = Some(key.clone());
                    row.sports_extra_group = folder.map(str::to_owned);
                }
                if let Some(country) = &to.country {
                    let country = dial_country(Some(country));
                    row.country_code = (country != dial_country(channel.country_code.as_deref())).then_some(country);
                } else if channel_dial(Some(channel), Some(row)).0.country != from.country {
                    // Its folder gave it its country: it keeps that one when it leaves.
                    row.country_code = Some(from.country.clone());
                }
                let (group, _) = projected_channel_dial(Some(channel), Some(row), &household);
                if group != from {
                    row.channel_number = None;
                    row.position = None;
                    if ordered.contains(&group) && group.country != "UNKNOWN" {
                        let number = match given.get(&group) {
                            Some(number) => *number,
                            None => {
                                let top = highest.entry(dial_pool(&group)).or_insert(0);
                                *top = (*top + 1).max(default_dial_base(&group));
                                i32::try_from(*top).map_err(|_| format!("No more dial numbers in {group}."))?
                            }
                        };
                        given.insert(group, number);
                        row.channel_number = Some(number);
                    }
                }
                row.updated_at_ms = now;
                if row.is_empty() {
                    updated.remove(&channel.id);
                }
            }
        }
        self.persist_overrides(&updated)?;
        *overrides = updated;
        Ok(Moved { moved: sets.len(), gone })
    }
}

#[cfg(test)]
#[path = "lineup_to_sort_tests.rs"]
pub(crate) mod tests;
