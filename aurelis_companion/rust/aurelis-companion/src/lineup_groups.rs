//! The household's own categories and folders, as [`LineupStore`] keeps them: the list
//! ([`crate::household_groups`]) and what happens to channels when it changes.
//!
//! A child of `lineup` so it can reach the store's maps; the list's own rules (names,
//! padlocked built-ins, nesting) live in `household_groups`.

use std::collections::HashMap;

use super::{
    channel_dial, tab_category, ChannelOverride, LineupStore, AURELIS_GROUPS,
};
use crate::household_groups::{folder_contains, folder_parent, is_household_key, HouseholdCategory, HouseholdGroups};

/// What a change to the list did, in words the editor can show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupsChange {
    pub message: String,
    pub moved: usize,
}

/// How a dial group names a category key: a built-in's label, a household key as itself.
fn dial_category(key: &str) -> Option<String> {
    if is_household_key(key) {
        return Some(key.to_owned());
    }
    AURELIS_GROUPS.iter().find(|&&(k, _)| k == key).map(|&(_, label)| tab_category(label).to_owned())
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

impl LineupStore {
    pub fn household_groups(&self) -> HouseholdGroups {
        self.groups.lock().unwrap().clone()
    }

    /// Changes the list and saves it; nothing else.
    fn edit_groups<T>(&self, edit: impl FnOnce(&mut HouseholdGroups) -> Result<T, String>) -> Result<T, String> {
        let mut groups = self.groups.lock().unwrap();
        let mut next = groups.clone();
        let out = edit(&mut next)?;
        next.save(&self.dir)?;
        *groups = next;
        self.invalidate_served();
        Ok(out)
    }

    /// Re-files every channel in `category` whose folder is `path` or inside it: `to` gives
    /// the new folder for an old one. Channels a television reported and overrides for channels
    /// no television has reported lately are both moved. Returns how many moved.
    fn refile_folder(&self, category: &str, path: &str, to: impl Fn(&str) -> String) -> Result<usize, String> {
        let Some(dial) = dial_category(category) else { return Ok(0) };
        let channels = self.channels.lock().unwrap();
        let mut overrides = self.overrides.lock().unwrap();
        let mut updated: HashMap<String, ChannelOverride> = overrides.clone();
        let now = (self.wall)();
        let mut moved = 0;
        let mut ids: Vec<String> = channels.keys().cloned().collect();
        ids.extend(overrides.keys().filter(|id| !channels.contains_key(*id)).cloned());
        for id in ids {
            let (group, _) = channel_dial(channels.get(&id), overrides.get(&id));
            if group.category != dial {
                continue;
            }
            let Some(folder) = group.folder.as_deref().filter(|f| folder_contains(path, f)) else { continue };
            let row = updated.entry(id.clone()).or_insert_with(|| ChannelOverride::new(id.clone(), now));
            row.sports_extra_group = Some(to(folder));
            row.updated_at_ms = now;
            moved += 1;
        }
        if moved > 0 {
            self.persist_overrides(&updated)?;
            *overrides = updated;
        }
        Ok(moved)
    }

    pub fn add_household_category(&self, name: &str) -> Result<HouseholdCategory, String> {
        self.add_household_category_with_pin(name, false)
    }

    pub fn add_household_category_with_pin(&self, name: &str, protected: bool) -> Result<HouseholdCategory, String> {
        self.edit_groups(|groups| {
            let category = groups.add_category(name)?;
            if protected {
                groups.pin_protected_categories.insert(category.key.clone());
            }
            Ok(category)
        })
    }

    pub fn set_category_pin_protection(&self, key: &str, protected: bool) -> Result<(), String> {
        self.edit_groups(|groups| {
            if key != "ADULT" && groups.category(key).is_none() {
                return Err("Choose Adult or a custom category.".into());
            }
            if protected {
                groups.pin_protected_categories.insert(key.to_owned());
            } else {
                groups.pin_protected_categories.remove(key);
            }
            Ok(())
        })
    }

    pub fn rename_household_category(&self, key: &str, name: &str) -> Result<HouseholdCategory, String> {
        self.edit_groups(|g| g.rename_category(key, name))
    }

    pub fn move_household_category(&self, key: &str, index: usize) -> Result<(), String> {
        self.edit_groups(|g| g.move_category(key, index))
    }

    /// Saves the order of the categories displayed for one country in Companion.
    pub fn save_category_order(&self, country: &str, categories: Vec<String>) -> Result<(), String> {
        let country = super::dial_country(Some(country));
        let tabs = self.tabs();
        self.edit_groups(|groups| {
            let mut known: std::collections::HashSet<_> = tabs.iter()
                .filter(|tab| tab.country == country)
                .map(|tab| tab.group.as_str())
                .collect();
            known.extend(groups.categories.iter().filter(|c| c.listed_in(&country)).map(|category| category.key.as_str()));
            if groups.folders.iter().any(|folder| folder.category == "SPORT_EXTRA"
                && folder.country.as_deref().is_none_or(|value| value == country) && !super::is_adult_group(&folder.path))
            {
                known.insert("SPORT_EXTRA");
            }
            let received: std::collections::HashSet<_> = categories.iter().map(String::as_str).collect();
            if known != received || categories.is_empty() || received.len() != categories.len() {
                return Err("The categories for this country have changed. Reload the page and try again.".into());
            }
            groups.category_order.insert(country, categories);
            Ok(())
        })
    }

    /// Saves the order of one category's folders for one country, as the Channels page lists them.
    pub fn save_folder_order(&self, category: &str, country: &str, order: Vec<String>) -> Result<(), String> {
        let country = super::dial_country(Some(country));
        self.edit_groups(|groups| groups.save_folder_order(category, &country, order))
    }

    /// Deletes a household category. Its channels go back to the groups Aurelis would put them
    /// in, without their dial numbers (which belonged to this category's list).
    pub fn delete_household_category(&self, key: &str) -> Result<GroupsChange, String> {
        let name = self.household_groups().category(key).map(|c| c.name.clone());
        let moved = {
            let mut overrides = self.overrides.lock().unwrap();
            let mut updated = overrides.clone();
            let now = (self.wall)();
            let mut moved = 0;
            for row in updated.values_mut() {
                let first = row.category.as_deref().and_then(|csv| csv.split(',').next()).map(str::trim);
                if first == Some(key) {
                    row.category = None;
                    row.sports_extra_group = None;
                    row.channel_number = None;
                    row.position = None;
                    row.updated_at_ms = now;
                    moved += 1;
                }
            }
            updated.retain(|_, row| !row.is_empty());
            if moved > 0 {
                self.persist_overrides(&updated)?;
                *overrides = updated;
            }
            moved
        };
        let deleted = self.edit_groups(|g| g.delete_category(key))?;
        let name = name.unwrap_or(deleted.name);
        Ok(GroupsChange {
            message: if moved == 0 {
                format!("Deleted {name}.")
            } else {
                format!("Deleted {name}. {} went back to the groups Aurelis puts them in, without dial numbers.", plural(moved, "channel", "channels"))
            },
            moved,
        })
    }

    /// Deletes a household category from one country's list: that country's channels in it go back
    /// to their automatic groups; every other country keeps the category and its channels.
    pub fn delete_household_category_in(&self, key: &str, country: &str) -> Result<GroupsChange, String> {
        let country = super::dial_country(Some(country));
        let name = self.household_groups().category(key).map(|c| c.name.clone());
        let moved = {
            let channels = self.channels.lock().unwrap();
            let mut overrides = self.overrides.lock().unwrap();
            let mut updated = overrides.clone();
            let now = (self.wall)();
            let mut moved = 0;
            for (id, row) in updated.iter_mut() {
                let first = row.category.as_deref().and_then(|csv| csv.split(',').next()).map(str::trim);
                if first != Some(key) {
                    continue;
                }
                let (group, _) = channel_dial(channels.get(id), Some(row));
                if group.country != country {
                    continue;
                }
                row.category = None;
                row.sports_extra_group = None;
                row.channel_number = None;
                row.position = None;
                row.updated_at_ms = now;
                moved += 1;
            }
            updated.retain(|_, row| !row.is_empty());
            if moved > 0 {
                self.persist_overrides(&updated)?;
                *overrides = updated;
            }
            moved
        };
        let removed = self.edit_groups(|g| g.remove_category_from(key, &country))?;
        let name = name.unwrap_or(removed.name);
        Ok(GroupsChange {
            message: if moved == 0 {
                format!("Removed {name} from {country}. Other countries keep it.")
            } else {
                format!("Removed {name} from {country}; {} went back to the groups Aurelis puts them in. Other countries keep it.", plural(moved, "channel", "channels"))
            },
            moved,
        })
    }

    /// Adds a category, or puts back one of that name taken out of [country]'s list.
    pub fn add_or_restore_household_category(&self, name: &str, country: &str, protected: Option<bool>) -> Result<HouseholdCategory, String> {
        let country = super::dial_country(Some(country));
        let existing = self.household_groups().categories.into_iter()
            .find(|c| c.name.eq_ignore_ascii_case(name.trim()) && !c.listed_in(&country));
        if let Some(c) = existing {
            self.edit_groups(|g| { g.restore_category_in(&c.key, &country); Ok(()) })?;
            return Ok(c);
        }
        let made = match protected {
            Some(true) => self.add_household_category_with_pin(name, true),
            _ => self.add_household_category(name),
        }?;
        // A new category belongs to the country whose list it was made in.
        self.edit_groups(|g| {
            if let Some(c) = g.categories.iter_mut().find(|c| c.key == made.key) {
                c.countries.insert(country.clone());
            }
            Ok(())
        })?;
        Ok(made)
    }

    pub fn add_household_folder(&self, category: &str, parent: Option<&str>, name: &str) -> Result<String, String> {
        self.edit_groups(|g| g.add_folder(category, parent, name))
    }

    /// Creates a Sports Extra folder or changes the country on an existing one.
    pub fn save_sports_folder_country(&self, name: &str, country: &str, create: bool) -> Result<String, String> {
        self.save_folder_country("SPORT_EXTRA", name, country, create)
    }

    /// Creates a folder in any category, or changes the country on an existing one.
    pub fn save_folder_country(&self, category: &str, name: &str, country: &str, create: bool) -> Result<String, String> {
        let label = super::dial_label_of_key(category).ok_or("Choose a category.")?;
        let country = country.trim();
        if !country.is_empty() && !(country.len() == 2 && country.bytes().all(|c| c.is_ascii_alphabetic())) {
            return Err("Enter a two-letter country code, such as GB or US.".into());
        }
        let country = (!country.is_empty()).then(|| crate::lineup::dial_country(Some(country)));
        let channels = self.channels.lock().unwrap();
        let overrides = self.overrides.lock().unwrap();
        self.edit_groups(|groups| {
            let path = if create {
                groups.add_folder(category, None, name)?
            } else {
                name.to_owned()
            };
            let mut has_channels = false;
            for id in channels.keys().chain(overrides.keys().filter(|id| !channels.contains_key(*id))) {
                let (group, _) = channel_dial(channels.get(id), overrides.get(id));
                if group.category != label || group.folder.as_deref() != Some(path.as_str()) {
                    continue;
                }
                has_channels = true;
                break;
            }
            if !has_channels && !groups.folders_of(category).contains(&path) {
                return Err("That folder no longer exists. Reload the page.".into());
            }
            groups.set_folder_country(category, &path, country.as_deref());
            Ok(path)
        })
    }

    pub fn save_sports_folder_order(&self, country: &str, order: Vec<String>) -> Result<(), String> {
        self.save_category_folder_order("SPORT_EXTRA", country, order)
    }

    /// Saves one category's folder order for one country.
    pub fn save_category_folder_order(&self, category: &str, country: &str, order: Vec<String>) -> Result<(), String> {
        let country = super::dial_country(Some(country));
        if country != "UNKNOWN" && !(country.len() == 2 && country.bytes().all(|c| c.is_ascii_alphabetic())) {
            return Err("Choose a country.".into());
        }
        let known: std::collections::HashSet<_> = self.tabs().into_iter()
            .filter(|tab| tab.country == country && tab.group == category)
            .filter_map(|tab| tab.folder)
            .collect();
        let received: std::collections::HashSet<_> = order.iter().cloned().collect();
        if known != received || order.is_empty() || received.len() != order.len() {
            return Err("The folders for this country have changed. Reload the page and try again.".into());
        }
        self.edit_groups(|groups| {
            if category == "SPORT_EXTRA" {
                groups.sports_folder_order.insert(country, order);
            } else {
                groups.folder_order.insert(format!("{category}|{country}"), order);
            }
            Ok(())
        })
    }

    /// Adds unassigned Sports Extra channels to a folder in one write.
    pub fn add_unassigned_sports_channels(&self, path: &str, country: Option<&str>, ids: &[String]) -> Result<usize, String> {
        self.add_unassigned_channels("SPORT_EXTRA", path, country, ids)
    }

    /// Files channels of a category that sit in no folder into one of its folders, in one write.
    pub fn add_unassigned_channels(&self, category: &str, path: &str, country: Option<&str>, ids: &[String]) -> Result<usize, String> {
        let label = super::dial_label_of_key(category).ok_or("Choose a category.")?;
        if ids.is_empty() {
            return Err("Select at least one channel.".into());
        }
        let channels = self.channels.lock().unwrap();
        let mut overrides = self.overrides.lock().unwrap();
        let groups = self.household_groups();
        let assigned = groups.folder_country(category, path);
        let country = country.map(|value| crate::lineup::dial_country(Some(value)))
            .filter(|value| value != "UNKNOWN");
        let listed = groups.folders_of(category).iter().any(|folder| folder == path);
        let reported = channels.values().any(|channel| {
            let (group, _) = channel_dial(Some(channel), overrides.get(&channel.id));
            group.category == label && group.folder.as_deref() == Some(path)
                && country.as_ref().is_none_or(|country| *country == group.country)
        });
        if !listed && !reported {
            return Err("That folder no longer exists. Reload the page.".into());
        }

        let now = (self.wall)();
        let mut updated = overrides.clone();
        let mut added = 0;
        for id in ids {
            let channel = channels.get(id).ok_or("A selected channel is no longer available.")?;
            let (group, _) = channel_dial(Some(channel), updated.get(id));
            if group.category == label && group.folder.as_deref() == Some(path) {
                continue;
            }
            if group.category != label || group.folder.is_some() {
                return Err("A selected channel is no longer unassigned. Reload the page.".into());
            }
            let row = updated.entry(id.clone()).or_insert_with(|| ChannelOverride::new(id.clone(), now));
            row.sports_extra_group = Some(path.to_owned());
            if assigned.is_none() {
                if let Some(country) = &country {
                    row.country_code = Some(country.clone());
                }
            }
            row.updated_at_ms = now;
            added += 1;
        }
        if added > 0 {
            self.persist_overrides(&updated)?;
            *overrides = updated;
        }
        Ok(added)
    }

    /// Renames a folder: the list, and every channel filed in it or in a folder inside it.
    pub fn rename_household_folder(&self, category: &str, path: &str, name: &str) -> Result<GroupsChange, String> {
        if category == "OTHERS" && !self.household_groups().folders_of(category).iter().any(|f| f == path) {
            return Err("Others' folders are the providers' own genres. Move the channels into a folder of your own instead.".into());
        }
        let renamed = self.edit_groups(|g| g.rename_folder(category, path, name))?;
        let moved = self.refile_folder(category, path, |old| format!("{renamed}{}", &old[path.len()..]))?;
        Ok(GroupsChange { message: format!("Renamed to {renamed}; {} moved with it.", plural(moved, "channel", "channels")), moved })
    }

    /// Deletes a folder and the folders inside it. Their channels move up to the folder it sat
    /// in, or to the category itself.
    pub fn delete_household_folder(&self, category: &str, path: &str) -> Result<GroupsChange, String> {
        if category == "OTHERS" && !self.household_groups().folders_of(category).iter().any(|f| f == path) {
            return Err("Others' folders are the providers' own genres, so they cannot be deleted.".into());
        }
        let parent = folder_parent(path).map(str::to_owned);
        // Empty means "no folder": a Sports Extra channel would otherwise fall back to the bank
        // its television worked out, which is the folder being deleted.
        let moved = self.refile_folder(category, path, |_| parent.clone().unwrap_or_default())?;
        self.edit_groups(|g| {
            g.delete_folder(category, path);
            Ok(())
        })?;
        let to = parent.as_deref().map_or_else(|| "the category itself".to_owned(), |p| p.replace("::", " / "));
        Ok(GroupsChange { message: format!("Deleted the folder; {} moved to {to}.", plural(moved, "channel", "channels")), moved })
    }
}

#[cfg(test)]
mod tests {
    use super::super::{ChannelSummary, LineupStore, TabRef};
    
    fn store() -> (LineupStore, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("lg-{}-{}", std::process::id(), rand_suffix()));
        let _ = std::fs::remove_dir_all(&dir);
        (LineupStore::new(dir.clone(), std::sync::Arc::new(|| 5_000)), dir)
    }

    /// One folder per test: a clock reading can repeat across threads, a counter cannot.
    fn rand_suffix() -> usize {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
    }

    fn channel(id: &str, name: &str, category: &str, bank: Option<&str>) -> ChannelSummary {
        ChannelSummary {
            epg_id: None,
            id: id.into(),
            name: name.into(),
            original_name: None,
            genre: Some("UK: Entertainment".into()),
            original_genre: None,
            country_code: Some("GB".into()),
            channel_number: None,
            source_id: None,
            source_type: None,
            logo_url: None,
            hidden: None,
            updated_at_ms: 0,
            aurelis_category: Some(category.into()),
            sports_extra_group: bank.map(str::to_owned),
            reported_by: None,
        }
    }

    fn file(store: &LineupStore, id: &str, category: &str, folder: Option<&str>) {
        let mut overrides = store.overrides.lock().unwrap();
        let row = overrides.entry(id.into()).or_insert_with(|| super::ChannelOverride::new(id.into(), 1));
        row.category = Some(category.into());
        row.sports_extra_group = folder.map(str::to_owned);
        row.channel_number = Some(901);
        let snapshot = overrides.clone();
        store.persist_overrides(&snapshot).unwrap();
    }

    fn tab(country: &str, group: &str, folder: Option<&str>) -> TabRef {
        TabRef { country: country.into(), group: group.into(), folder: folder.map(str::to_owned) }
    }

    /// Owner, 12 Dec 2026: "deleting the new york folder in gb list deleted new york folder in us list".
    #[test]
    fn deleting_a_category_from_one_country_keeps_it_in_the_others() {
        let (store, _dir) = store();
        let ny = store.add_household_category("New York").unwrap();
        store.report_channels(vec![
            channel("gb1", "NY One", "ENTERTAINMENT", None),
            channel("us1", "NY Two", "ENTERTAINMENT", None),
        ]).unwrap();
        for (id, cc) in [("gb1", "GB"), ("us1", "US")] {
            store.save_override(super::super::SaveOverrideRequest { channel_id: id.into(), category: Some(ny.key.clone()), country_code: Some(cc.into()), ..Default::default() }).unwrap();
        }
        let change = store.delete_household_category_in(&ny.key, "GB").unwrap();
        assert_eq!(change.moved, 1);
        let groups = store.household_groups();
        assert!(groups.category(&ny.key).is_some(), "the US keeps New York");
        assert!(store.get_override("us1").and_then(|r| r.category).as_deref() == Some(ny.key.as_str()));
        assert!(store.get_override("gb1").and_then(|r| r.category).is_none());
        let usa = store.add_or_restore_household_category("USA 1", "US", None).unwrap();
        let groups = store.household_groups();
        let usa = groups.category(&usa.key).unwrap();
        assert!(usa.listed_in("US") && !usa.listed_in("GB"), "made in the US list, shown only there");
        let back = store.add_or_restore_household_category("new york", "GB", None).unwrap();
        assert_eq!(back.key, ny.key);
        assert!(store.household_groups().category(&ny.key).unwrap().listed_in("GB"));
        // Made before lists were per country, with no channel: no country lists it.
        let old = store.add_household_category("Old").unwrap();
        assert!(!store.household_groups().category(&old.key).unwrap().listed_in("US"));
        store.add_or_restore_household_category("old", "US", None).unwrap();
        assert!(store.household_groups().category(&old.key).unwrap().listed_in("US"));
    }

    #[test]
    fn a_household_category_is_a_tab_with_its_name_after_the_built_ins() {
        let (store, dir) = store();
        store.report_channels(vec![channel("a", "Film4", "MOVIES", None), channel("b", "Dave", "ENTERTAINMENT", None)]).unwrap();
        let mine = store.add_household_category("Dad's films").unwrap();
        file(&store, "a", &mine.key, None);
        let tabs = store.tabs();
        let labels: Vec<(&str, &str)> = tabs.iter().map(|t| (t.group.as_str(), t.label.as_str())).collect();
        assert_eq!(labels, vec![("ENTERTAINMENT", "Entertainment"), (mine.key.as_str(), "Dad's films")]);
        let view = store.tab_channels(&tab("GB", &mine.key, None)).unwrap();
        assert_eq!(view.channels.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["a"]);
        // The televisions are sent the list, and the key survives the payload's clean-up.
        let served = store.served_lineup();
        assert_eq!(served.groups.categories, vec![mine.clone()]);
        assert!(served.overrides.iter().any(|o| o.category.as_deref() == Some(mine.key.as_str())));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn renaming_a_category_moves_nothing_and_changes_the_lineup() {
        let (store, dir) = store();
        store.report_channels(vec![channel("a", "Film4", "MOVIES", None)]).unwrap();
        let mine = store.add_household_category("Films").unwrap();
        file(&store, "a", &mine.key, None);
        let before = store.overrides_etag();
        store.rename_household_category(&mine.key, "Cinema").unwrap();
        assert_ne!(store.overrides_etag(), before);
        assert_eq!(store.tabs()[0].label, "Cinema");
        assert!(store.rename_household_category("NEWS", "Headlines").is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn deleting_a_category_sends_its_channels_home_without_numbers() {
        let (store, dir) = store();
        store.report_channels(vec![channel("a", "Film4", "MOVIES", None)]).unwrap();
        let mine = store.add_household_category("Films").unwrap();
        file(&store, "a", &mine.key, Some("Old"));
        let change = store.delete_household_category(&mine.key).unwrap();
        assert_eq!(change.moved, 1);
        assert!(change.message.contains("1 channel went back"), "{}", change.message);
        assert!(store.overrides.lock().unwrap().get("a").is_none(), "nothing else was set, so the row goes");
        assert_eq!(store.tabs()[0].label, "Movies");
        assert!(store.household_groups().categories.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_folder_in_a_built_in_category_is_a_tab_and_renaming_it_carries_its_channels() {
        let (store, dir) = store();
        store.report_channels(vec![channel("a", "BBC News", "NEWS", None), channel("b", "Sky News", "NEWS", None)]).unwrap();
        store.add_household_folder("NEWS", None, "Rolling").unwrap();
        file(&store, "a", "NEWS", Some("Rolling"));
        let tabs = store.tabs();
        assert!(tabs.iter().any(|t| t.group == "NEWS" && t.folder.as_deref() == Some("Rolling") && t.count == 1));
        let change = store.rename_household_folder("NEWS", "Rolling", "24 hour").unwrap();
        assert_eq!(change.moved, 1);
        assert_eq!(store.overrides.lock().unwrap()["a"].sports_extra_group.as_deref(), Some("24 hour"));
        assert_eq!(store.household_groups().folders_of("NEWS"), vec!["24 hour"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_sports_extra_bank_can_be_renamed_and_deleted() {
        let (store, dir) = store();
        store.report_channels(vec![
            channel("a", "Sky Sports+ 1", "SPORT_EXTRA", Some("Sky Sports+")),
            channel("b", "Sky Sports+ 2", "SPORT_EXTRA", Some("Sky Sports+")),
            channel("c", "EFL 1", "SPORT_EXTRA", Some("EFL::League One")),
        ]).unwrap();
        let change = store.rename_household_folder("SPORT_EXTRA", "Sky Sports+", "Sky Extra").unwrap();
        assert_eq!(change.moved, 2);
        assert!(store.tabs().iter().any(|t| t.folder.as_deref() == Some("Sky Extra") && t.count == 2));
        // Deleting a nested bank moves its channels up a level.
        let change = store.delete_household_folder("SPORT_EXTRA", "EFL::League One").unwrap();
        assert_eq!(change.moved, 1);
        assert!(change.message.contains("EFL"), "{}", change.message);
        assert_eq!(store.overrides.lock().unwrap()["c"].sports_extra_group.as_deref(), Some("EFL"));
        // Deleting a top-level one leaves them in Sports Extra itself, not back in the bank.
        store.delete_household_folder("SPORT_EXTRA", "Sky Extra").unwrap();
        assert_eq!(store.overrides.lock().unwrap()["a"].sports_extra_group.as_deref(), Some(""));
        assert!(store.tabs().iter().any(|t| t.group == "SPORT_EXTRA" && t.folder.is_none() && t.count == 2));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn others_genres_are_the_providers_and_cannot_be_renamed() {
        let (store, dir) = store();
        assert!(store.rename_household_folder("OTHERS", "Polish", "Poland").is_err());
        assert!(store.delete_household_folder("OTHERS", "Polish").is_err());
        let _ = std::fs::remove_dir_all(dir);
    }
}
