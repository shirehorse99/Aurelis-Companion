//! The household's own categories and folders (owner, 26 Nov 2026: "being able to add new
//! categories and sub folders … and delete … and rename").
//!
//! * A **household category** is a guide tab of its own on every television. Its key
//!   (`HC_<n>`) never changes; its name can. A channel is filed into it through the
//!   override's `category` field, exactly as into a built-in one.
//! * A **folder** is a `::` path inside any category, built-in or household. A channel is
//!   filed into it through the override's folder field (`sports_extra_group` on the wire,
//!   which for Sports Extra has always meant this).
//! * **Built-in categories are padlocked**: never renamed, never deleted. Their folders,
//!   Sports Extra's included, can be.
//!
//! This module is the list alone. Moving channels when a folder is renamed or a category
//! deleted is [`crate::lineup::LineupStore`]'s job, because it owns the overrides.

use std::{collections::{BTreeMap, BTreeSet}, path::Path};

use serde::{Deserialize, Serialize};

use crate::lineup::AURELIS_GROUPS;

pub const HOUSEHOLD_GROUPS_FILE: &str = "household_groups.json";
pub const HOUSEHOLD_KEY_PREFIX: &str = "HC_";
const MAX_NAME_CHARS: usize = 40;
const MAX_FOLDER_DEPTH: usize = 3;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HouseholdCategory {
    pub key: String,
    pub name: String,
    /// Countries it was deleted from (owner, 12 Dec 2026: deleting New York from the GB list
    /// deleted it from the US list too). It stays everywhere else.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub removed_from: BTreeSet<String>,
    /// The countries whose lists show it (owner, 12 Dec 2026: New York made in the US list showed
    /// in the GB list). Empty for a category made before this: listed everywhere.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub countries: BTreeSet<String>,
}

impl HouseholdCategory {
    /// Whether [country]'s list shows it even with no channel there. A category made before lists
    /// were per country names no country, so it shows only where it has channels (owner, 12 Dec
    /// 2026: "its in every country").
    pub fn listed_in(&self, country: &str) -> bool {
        !self.removed_from.contains(country) && self.countries.contains(country)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HouseholdFolder {
    /// A built-in group key ("SPORT_EXTRA") or a household key ("HC_3").
    pub category: String,
    /// "Premier League" or "Football::Premier League".
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HouseholdGroups {
    #[serde(default)]
    pub categories: Vec<HouseholdCategory>,
    #[serde(default)]
    pub folders: Vec<HouseholdFolder>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub sports_folder_order: BTreeMap<String, Vec<String>>,
    /// Folder order of every other category, keyed `CATEGORY|CC` (owner, 11 Dec 2026: "be able
    /// to order those sub folders"). Sports Extra keeps [Self::sports_folder_order].
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub folder_order: BTreeMap<String, Vec<String>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub category_order: BTreeMap<String, Vec<String>>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub pin_protected_categories: BTreeSet<String>,
    /// The next key's number. Never reused, so a deleted category's key cannot come back
    /// meaning something else on a television that missed the deletion.
    #[serde(default = "first_key")]
    pub next_key: u32,
}

fn first_key() -> u32 {
    1
}

pub fn is_household_key(key: &str) -> bool {
    key.strip_prefix(HOUSEHOLD_KEY_PREFIX).is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
}

fn builtin_label(key: &str) -> Option<&'static str> {
    AURELIS_GROUPS.iter().find(|&&(k, _)| k == key).map(|&(_, label)| label)
}

/// A name a person typed, cleaned, or the reason it cannot be used.
fn clean_name(raw: &str, what: &str) -> Result<String, String> {
    let name = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.is_empty() {
        return Err(format!("Give the {what} a name."));
    }
    if name.chars().count() > MAX_NAME_CHARS {
        return Err(format!("Keep the {what}'s name to {MAX_NAME_CHARS} characters."));
    }
    if name.contains("::") || name.contains(',') {
        return Err(format!("A {what}'s name cannot contain \"::\" or a comma."));
    }
    Ok(name)
}

/// The last part of a folder path, as a television labels the tab.
pub fn folder_leaf(path: &str) -> &str {
    path.rsplit("::").next().unwrap_or(path)
}

/// The folder a path sits in, if it is nested.
pub fn folder_parent(path: &str) -> Option<&str> {
    path.rsplit_once("::").map(|(parent, _)| parent)
}

/// `path` is `folder` or inside it.
pub fn folder_contains(folder: &str, path: &str) -> bool {
    path == folder || path.strip_prefix(folder).is_some_and(|rest| rest.starts_with("::"))
}

impl HouseholdGroups {
    pub fn load(dir: &Path) -> Self {
        std::fs::read(dir.join(HOUSEHOLD_GROUPS_FILE)).ok()
            .and_then(|bytes| serde_json::from_slice::<Self>(&bytes).ok())
            .unwrap_or_else(|| Self { next_key: first_key(), ..Self::default() })
    }

    pub fn save(&self, dir: &Path) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        crate::bundle_store::write_atomic(dir, HOUSEHOLD_GROUPS_FILE, &bytes)
    }

    pub fn category(&self, key: &str) -> Option<&HouseholdCategory> {
        self.categories.iter().find(|c| c.key == key)
    }

    /// The name a category key is shown under, built-in or household.
    pub fn label(&self, key: &str) -> Option<String> {
        builtin_label(key).map(str::to_owned).or_else(|| self.category(key).map(|c| c.name.clone()))
    }

    /// A category that exists: a built-in one, or one of the household's.
    pub fn knows(&self, key: &str) -> bool {
        builtin_label(key).is_some() || self.category(key).is_some()
    }

    fn name_taken(&self, name: &str, except: Option<&str>) -> bool {
        AURELIS_GROUPS.iter().any(|&(k, label)| label.eq_ignore_ascii_case(name) || k.eq_ignore_ascii_case(name))
            || self.categories.iter().any(|c| Some(c.key.as_str()) != except && c.name.eq_ignore_ascii_case(name))
    }

    fn refuse_builtin(key: &str, action: &str) -> Result<(), String> {
        if let Some(label) = builtin_label(key) {
            return Err(format!("{label} is built in, so it cannot be {action}. Its folders can be."));
        }
        Ok(())
    }

    pub fn add_category(&mut self, raw: &str) -> Result<HouseholdCategory, String> {
        let name = clean_name(raw, "category")?;
        if self.name_taken(&name, None) {
            return Err(format!("There is already a category called {name}."));
        }
        let category = HouseholdCategory { key: format!("{HOUSEHOLD_KEY_PREFIX}{}", self.next_key.max(1)), name, removed_from: BTreeSet::new(), countries: BTreeSet::new() };
        self.next_key = self.next_key.max(1) + 1;
        self.categories.push(category.clone());
        Ok(category)
    }

    pub fn rename_category(&mut self, key: &str, raw: &str) -> Result<HouseholdCategory, String> {
        Self::refuse_builtin(key, "renamed")?;
        let name = clean_name(raw, "category")?;
        if self.name_taken(&name, Some(key)) {
            return Err(format!("There is already a category called {name}."));
        }
        let category = self.categories.iter_mut().find(|c| c.key == key)
            .ok_or_else(|| "That category no longer exists.".to_owned())?;
        category.name = name;
        Ok(category.clone())
    }

    /// Removes a household category and its folders. The caller moves its channels first.
    pub fn delete_category(&mut self, key: &str) -> Result<HouseholdCategory, String> {
        Self::refuse_builtin(key, "deleted")?;
        let index = self.categories.iter().position(|c| c.key == key)
            .ok_or_else(|| "That category no longer exists.".to_owned())?;
        self.folders.retain(|f| f.category != key);
        self.pin_protected_categories.remove(key);
        self.category_order.retain(|_, categories| {
            categories.retain(|category| category != key);
            !categories.is_empty()
        });
        Ok(self.categories.remove(index))
    }

    /// Takes a household category out of one country's list; it stays in every other country.
    pub fn remove_category_from(&mut self, key: &str, country: &str) -> Result<HouseholdCategory, String> {
        Self::refuse_builtin(key, "deleted")?;
        let category = self.categories.iter_mut().find(|c| c.key == key)
            .ok_or_else(|| "That category no longer exists.".to_owned())?;
        category.removed_from.insert(country.to_owned());
        category.countries.remove(country);
        let out = category.clone();
        if let Some(order) = self.category_order.get_mut(country) {
            order.retain(|k| k != key);
            if order.is_empty() {
                self.category_order.remove(country);
            }
        }
        Ok(out)
    }

    /// Puts a category taken out of [country]'s list back into it.
    pub fn restore_category_in(&mut self, key: &str, country: &str) -> bool {
        self.categories.iter_mut().find(|c| c.key == key).is_some_and(|c| {
            let removed = c.removed_from.remove(country);
            c.countries.insert(country.to_owned()) || removed
        })
    }

    /// Moves a household category to `index` among the household's categories.
    pub fn move_category(&mut self, key: &str, index: usize) -> Result<(), String> {
        Self::refuse_builtin(key, "moved")?;
        let from = self.categories.iter().position(|c| c.key == key)
            .ok_or_else(|| "That category no longer exists.".to_owned())?;
        let category = self.categories.remove(from);
        self.categories.insert(index.min(self.categories.len()), category);
        Ok(())
    }

    fn folder_exists(&self, category: &str, path: &str) -> bool {
        self.folders.iter().any(|f| f.category == category && f.path.eq_ignore_ascii_case(path))
    }

    /// Adds a folder to `category`, inside `parent` when given. Returns its path.
    pub fn add_folder(&mut self, category: &str, parent: Option<&str>, raw: &str) -> Result<String, String> {
        if !self.knows(category) || category == "HIDDEN" {
            return Err("Choose a category for the folder.".into());
        }
        let name = clean_name(raw, "folder")?;
        let parent = parent.map(str::trim).filter(|p| !p.is_empty());
        let path = match parent {
            Some(parent) => format!("{parent}::{name}"),
            None => name,
        };
        if path.split("::").count() > MAX_FOLDER_DEPTH {
            return Err(format!("Folders go {MAX_FOLDER_DEPTH} deep at most."));
        }
        if self.folder_exists(category, &path) {
            return Err("There is already a folder of that name there.".into());
        }
        // A parent a television made (a Sports Extra bank) is recorded too, so the list can
        // show the new folder under it.
        if let Some(parent) = parent {
            if !self.folder_exists(category, parent) {
                self.folders.push(HouseholdFolder { category: category.into(), path: parent.into(), country: None });
            }
        }
        self.folders.push(HouseholdFolder { category: category.into(), path: path.clone(), country: None });
        Ok(path)
    }

    /// Renames the folder at `path` (and so every folder inside it). Returns the new path.
    /// A folder a television made and the list does not hold (a Sports Extra bank) can be
    /// renamed too: it is added under its new name.
    pub fn rename_folder(&mut self, category: &str, path: &str, raw: &str) -> Result<String, String> {
        let name = clean_name(raw, "folder")?;
        let renamed = match folder_parent(path) {
            Some(parent) => format!("{parent}::{name}"),
            None => name,
        };
        if renamed != path && !renamed.eq_ignore_ascii_case(path) && self.folder_exists(category, &renamed) {
            return Err("There is already a folder of that name there.".into());
        }
        let mut found = false;
        for folder in self.folders.iter_mut().filter(|f| f.category == category) {
            if folder_contains(path, &folder.path) {
                folder.path = format!("{renamed}{}", &folder.path[path.len()..]);
                found = true;
            }
        }
        if !found {
            self.folders.push(HouseholdFolder { category: category.into(), path: renamed.clone(), country: None });
        }
        let prefix = format!("{category}|");
        let lists = self.folder_order.iter_mut().filter(|(k, _)| k.starts_with(&prefix)).map(|(_, v)| v)
            .chain(self.sports_folder_order.values_mut().filter(|_| category == "SPORT_EXTRA"));
        for ordered in lists {
            for folder in ordered.iter_mut().filter(|folder| folder_contains(path, folder)) {
                *folder = format!("{renamed}{}", &folder[path.len()..]);
            }
        }
        Ok(renamed)
    }

    /// Removes the folder at `path` and every folder inside it. The caller moves channels.
    pub fn delete_folder(&mut self, category: &str, path: &str) {
        self.folders.retain(|f| !(f.category == category && folder_contains(path, &f.path)));
        if category == "SPORT_EXTRA" {
            self.sports_folder_order.retain(|_, folders| {
                folders.retain(|folder| !folder_contains(path, folder));
                !folders.is_empty()
            });
        }
        let prefix = format!("{category}|");
        self.folder_order.retain(|key, folders| {
            if key.starts_with(&prefix) {
                folders.retain(|folder| !folder_contains(path, folder));
            }
            !folders.is_empty()
        });
    }

    /// Saves the order of one category's folders for one country. Blank and repeated paths are
    /// dropped; a folder left out keeps its place after the ordered ones.
    pub fn save_folder_order(&mut self, category: &str, country: &str, order: Vec<String>) -> Result<(), String> {
        if !self.knows(category) || category == "HIDDEN" {
            return Err("Choose a category.".into());
        }
        let mut seen = std::collections::HashSet::new();
        let order: Vec<String> = order.into_iter().map(|p| p.trim().to_owned())
            .filter(|p| !p.is_empty() && seen.insert(p.to_lowercase())).collect();
        if order.is_empty() {
            return Err("There are no folders to order.".into());
        }
        if category == "SPORT_EXTRA" {
            self.sports_folder_order.insert(country.to_owned(), order);
        } else {
            self.folder_order.insert(format!("{category}|{country}"), order);
        }
        Ok(())
    }

    /// Every saved folder order, keyed `CATEGORY|CC`, Sports Extra's included: what the
    /// televisions are sent.
    pub fn all_folder_orders(&self) -> BTreeMap<String, Vec<String>> {
        let mut all = self.folder_order.clone();
        for (country, folders) in &self.sports_folder_order {
            all.insert(format!("SPORT_EXTRA|{country}"), folders.clone());
        }
        all
    }

    /// Where one category's folder sits in its country's saved order (usize::MAX when unordered).
    pub fn folder_rank(&self, category: &str, country: &str, path: &str) -> usize {
        if category == "SPORT_EXTRA" {
            return self.sports_folder_rank(country, path);
        }
        self.folder_order.get(&format!("{category}|{country}"))
            .and_then(|folders| folders.iter().position(|folder| folder == path))
            .unwrap_or(usize::MAX)
    }

    /// The country a household gave one category's folder; its channels are listed there.
    pub fn folder_country(&self, category: &str, path: &str) -> Option<&str> {
        self.folders.iter()
            .find(|folder| folder.category == category && folder.path.eq_ignore_ascii_case(path))
            .and_then(|folder| folder.country.as_deref())
    }

    pub fn set_folder_country(&mut self, category: &str, path: &str, country: Option<&str>) {
        if let Some(folder) = self.folders.iter_mut()
            .find(|folder| folder.category == category && folder.path.eq_ignore_ascii_case(path))
        {
            folder.country = country.map(str::to_owned);
        } else if let Some(country) = country {
            self.folders.push(HouseholdFolder { category: category.into(), path: path.into(), country: Some(country.into()) });
        }
    }

    pub fn sports_folder_rank(&self, country: &str, path: &str) -> usize {
        self.sports_folder_order.get(country)
            .and_then(|folders| folders.iter().position(|folder| folder == path))
            .unwrap_or(usize::MAX)
    }

    pub fn sports_folder_country(&self, path: &str) -> Option<&str> {
        self.folders.iter()
            .find(|folder| folder.category == "SPORT_EXTRA" && folder.path.eq_ignore_ascii_case(path))
            .and_then(|folder| folder.country.as_deref())
    }

    pub fn set_sports_folder_country(&mut self, path: &str, country: Option<&str>) {
        if let Some(folder) = self.folders.iter_mut()
            .find(|folder| folder.category == "SPORT_EXTRA" && folder.path.eq_ignore_ascii_case(path))
        {
            folder.country = country.map(str::to_owned);
        } else if let Some(country) = country {
            self.folders.push(HouseholdFolder {
                category: "SPORT_EXTRA".into(),
                path: path.into(),
                country: Some(country.into()),
            });
        }
    }

    /// Folders of one category, in the order they were made, parents before children.
    pub fn folders_of(&self, category: &str) -> Vec<String> {
        let mut paths: Vec<String> = self.folders.iter().filter(|f| f.category == category).map(|f| f.path.clone()).collect();
        paths.sort_by_key(|p| p.to_lowercase());
        paths.dedup();
        paths
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_choice_names_its_category() {
        assert_eq!(crate::lineup::folder_category_key("TV_EXTRA").as_deref(), Some("TV_EXTRA"));
        assert_eq!(crate::lineup::folder_category_key("HC_3").as_deref(), Some("HC_3"));
        assert_eq!(crate::lineup::folder_category_key("HC_"), None);
        assert_eq!(crate::lineup::folder_category_key("Nonsense"), None);
    }

    #[test]
    fn folder_order_is_kept_per_category_and_country_and_follows_renames() {
        let mut g = HouseholdGroups::default();
        g.add_folder("TV_EXTRA", None, "Zeta").unwrap();
        g.add_folder("TV_EXTRA", None, "Alpha").unwrap();
        g.save_folder_order("TV_EXTRA", "GB", vec!["Zeta".into(), "Alpha".into(), "zeta".into(), " ".into()]).unwrap();
        g.save_folder_order("SPORT_EXTRA", "GB", vec!["EFL".into(), "Football".into()]).unwrap();
        let all = g.all_folder_orders();
        assert_eq!(all["TV_EXTRA|GB"], vec!["Zeta".to_string(), "Alpha".to_string()]);
        assert_eq!(all["SPORT_EXTRA|GB"], vec!["EFL".to_string(), "Football".to_string()]);
        g.rename_folder("TV_EXTRA", "Zeta", "Omega").unwrap();
        assert_eq!(g.all_folder_orders()["TV_EXTRA|GB"][0], "Omega");
        g.delete_folder("TV_EXTRA", "Alpha");
        assert_eq!(g.all_folder_orders()["TV_EXTRA|GB"], vec!["Omega".to_string()]);
        assert!(g.save_folder_order("HIDDEN", "GB", vec!["x".into()]).is_err());
    }

    fn groups() -> HouseholdGroups {
        HouseholdGroups { next_key: 1, ..HouseholdGroups::default() }
    }

    #[test]
    fn a_new_category_gets_a_key_that_is_never_reused() {
        let mut g = groups();
        let a = g.add_category("  Christmas   films ").unwrap();
        assert_eq!(a, HouseholdCategory { key: "HC_1".into(), name: "Christmas films".into(), removed_from: BTreeSet::new(), countries: BTreeSet::new() });
        g.delete_category("HC_1").unwrap();
        assert_eq!(g.add_category("Kids' favourites").unwrap().key, "HC_2");
        assert!(is_household_key("HC_2"));
        assert!(!is_household_key("HC_"));
        assert!(!is_household_key("NEWS"));
    }

    #[test]
    fn names_are_checked_against_built_ins_and_each_other() {
        let mut g = groups();
        assert!(g.add_category("news").unwrap_err().contains("already"));
        assert!(g.add_category("").unwrap_err().contains("name"));
        assert!(g.add_category("a::b").is_err());
        assert!(g.add_category(&"x".repeat(41)).is_err());
        g.add_category("Mum").unwrap();
        assert!(g.add_category("MUM").is_err());
        let dad = g.add_category("Dad").unwrap();
        assert!(g.rename_category(&dad.key, "mum").is_err());
        assert_eq!(g.rename_category(&dad.key, "Dad's").unwrap().name, "Dad's");
    }

    #[test]
    fn built_in_categories_are_padlocked() {
        let mut g = groups();
        assert!(g.rename_category("NEWS", "Headlines").unwrap_err().contains("built in"));
        assert!(g.delete_category("SPORT_EXTRA").unwrap_err().contains("built in"));
        assert!(g.move_category("MOVIES", 0).is_err());
        // Their folders are not.
        assert_eq!(g.add_folder("SPORT_EXTRA", None, "Darts").unwrap(), "Darts");
        assert_eq!(g.rename_folder("SPORT_EXTRA", "Darts", "Darts & Snooker").unwrap(), "Darts & Snooker");
        g.delete_folder("SPORT_EXTRA", "Darts & Snooker");
        assert!(g.folders_of("SPORT_EXTRA").is_empty());
    }

    #[test]
    fn folders_nest_and_rename_carries_their_children() {
        let mut g = groups();
        let kids = g.add_category("Kids").unwrap().key;
        g.add_folder(&kids, None, "Cartoons").unwrap();
        assert_eq!(g.add_folder(&kids, Some("Cartoons"), "Classic").unwrap(), "Cartoons::Classic");
        assert!(g.add_folder(&kids, Some("Cartoons"), "classic").is_err());
        assert_eq!(g.rename_folder(&kids, "Cartoons", "Animation").unwrap(), "Animation");
        assert_eq!(g.folders_of(&kids), vec!["Animation", "Animation::Classic"]);
        assert!(g.add_folder(&kids, Some("Animation::Classic"), "Old").is_ok());
        assert!(g.add_folder(&kids, Some("Animation::Classic::Old"), "Older").unwrap_err().contains("deep"));
        g.delete_folder(&kids, "Animation");
        assert!(g.folders_of(&kids).is_empty());
    }

    #[test]
    fn a_bank_a_television_made_can_be_renamed_and_nested_into() {
        let mut g = groups();
        assert_eq!(g.rename_folder("SPORT_EXTRA", "Sky Sports+", "Sky Extra").unwrap(), "Sky Extra");
        assert_eq!(g.add_folder("SPORT_EXTRA", Some("EFL"), "League One").unwrap(), "EFL::League One");
        assert_eq!(g.folders_of("SPORT_EXTRA"), vec!["EFL", "EFL::League One", "Sky Extra"]);
    }

    #[test]
    fn deleting_a_category_takes_its_folders_and_folders_need_a_real_category() {
        let mut g = groups();
        let k = g.add_category("Mine").unwrap().key;
        g.add_folder(&k, None, "One").unwrap();
        g.delete_category(&k).unwrap();
        assert!(g.folders.is_empty());
        assert!(g.add_folder(&k, None, "Two").is_err());
        assert!(g.add_folder("HIDDEN", None, "Two").is_err());
    }

    #[test]
    fn it_survives_a_restart() {
        let dir = std::env::temp_dir().join(format!("hg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut g = HouseholdGroups::load(&dir);
        assert_eq!(g.next_key, 1);
        g.add_category("Saved").unwrap();
        g.save(&dir).unwrap();
        let back = HouseholdGroups::load(&dir);
        assert_eq!(back, g);
        assert_eq!(back.label("HC_1").as_deref(), Some("Saved"));
        assert_eq!(back.label("NEWS").as_deref(), Some("News"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
