//! One login on one server is one guide, whatever scheme or port its address was written with.
//!
//! A television has two addresses for one provider: the one typed in Settings, and the one the provider's own
//! login check gives it. The Companion took each for a guide of its own, and downloaded, kept and listed both
//! (SimplyVPS on ports 80 and 2086, 24 Dec 2026). The first repair was on the televisions and waited for the
//! provider to answer; it was down, so the double stayed (25 Dec 2026). The rule is therefore kept here, where
//! every television's list arrives, and it asks nothing of the provider: it is applied to what is registered and
//! to what is read back from the disk.
//!
//! The spare address is not thrown away. It is tried when the first does not answer, and a television that still
//! asks by it is given the same guide.

use crate::guide_store::Source;

/// How many addresses of one login are kept, the first included.
pub const MAX_ADDRESSES: usize = 4;
/// How many ids one guide answers to, its own included.
const MAX_IDS: usize = 8;

/// Whose guide on which server an address is for: the host, the page and the login, never the scheme or port.
/// None when the address carries no login: two services on one computer differ by their port alone, and those are
/// two guides. It holds the login, so it is never printed.
fn login_of(url: &str) -> Option<String> {
    let u = reqwest::Url::parse(url).ok()?;
    let mut asked: Vec<(String, String)> = u.query_pairs().map(|(k, v)| (k.into_owned(), v.into_owned())).collect();
    let given = |name: &str| asked.iter().any(|(k, v)| k == name && !v.is_empty());
    let has_login = (given("username") && given("password")) || (!u.username().is_empty() && u.password().is_some());
    if !has_login {
        return None;
    }
    asked.sort();
    let page: Vec<&str> = u.path().split('/').filter(|p| !p.is_empty()).collect();
    Some(format!("{:?}", (u.host_str()?.to_ascii_lowercase(), page, asked, u.username(), u.password())))
}

/// Two providers a household gave different names are two guides, even on one server; an older television sends none.
fn names_agree(a: &str, b: &str) -> bool {
    let (a, b) = (a.trim(), b.trim());
    a.is_empty() || b.is_empty() || a.to_lowercase() == b.to_lowercase()
}

impl Source {
    /// Every id a television may ask for this guide by, its own first.
    pub fn ids(&self) -> impl Iterator<Item = &String> {
        std::iter::once(&self.id).chain(&self.other_ids)
    }

    /// Every address it can be fetched from, in the order they are tried.
    pub fn addresses(&self) -> impl Iterator<Item = &String> {
        std::iter::once(&self.url).chain(&self.other_urls)
    }

    fn is_same_guide(&self, other: &Source) -> bool {
        let known = self.ids().any(|id| other.ids().any(|o| o == id));
        (known || names_agree(&self.name, &other.name)) && login_of(&self.url).is_some_and(|l| login_of(&other.url) == Some(l))
    }

    /// Takes in what `other` knows of the same guide, after what is known here.
    fn take_in(&mut self, other: &Source) {
        for id in other.ids() {
            if !self.ids().any(|i| i == id) && self.other_ids.len() + 1 < MAX_IDS {
                self.other_ids.push(id.clone());
            }
        }
        for url in other.addresses() {
            if !self.addresses().any(|u| u == url) && self.other_urls.len() + 1 < MAX_ADDRESSES {
                self.other_urls.push(url.clone());
            }
        }
        if self.name.trim().is_empty() {
            self.name = other.name.clone();
        }
    }

    /// Puts one of its addresses first: the one that answered. False when it is first already, or not one of them.
    pub fn answer_from(&mut self, url: &str) -> bool {
        let Some(at) = self.other_urls.iter().position(|u| u == url) else { return false };
        let answered = self.other_urls.remove(at);
        self.other_urls.insert(0, std::mem::replace(&mut self.url, answered));
        true
    }

    /// Makes one of its ids the one it is kept under.
    fn known_by(&mut self, id: &str) {
        if let Some(at) = self.other_ids.iter().position(|i| i == id) {
            let chosen = self.other_ids.remove(at);
            self.other_ids.insert(0, std::mem::replace(&mut self.id, chosen));
        }
    }
}

/// Each guide once: a second address of a login goes in with the first.
pub fn one_per_login(sources: Vec<Source>) -> Vec<Source> {
    let mut out: Vec<Source> = Vec::new();
    for s in sources {
        match out.iter_mut().find(|o| o.is_same_guide(&s)) {
            Some(o) => o.take_in(&s),
            None => out.push(s),
        }
    }
    out
}

/// What is to be kept of a television's list, given what is kept now. A guide already known keeps its other ids and
/// addresses, so a television that asks by the old one is answered and a move to an address that does not work is
/// not the end of it. Its order of addresses, and the id it is kept under, change only when the list says something new.
pub fn merged(incoming: Vec<Source>, now: &[Source]) -> Vec<Source> {
    let mut out = one_per_login(incoming);
    for s in &mut out {
        let offered: Vec<String> = s.ids().cloned().collect();
        let mut first: Option<&Source> = None;
        for known in now.iter().filter(|k| k.is_same_guide(s)).collect::<Vec<_>>() {
            let nothing_new = s.addresses().all(|u| known.addresses().any(|k| k == u));
            if first.is_none() && nothing_new {
                let (id, others) = (s.id.clone(), std::mem::take(&mut s.other_ids));
                *s = Source { name: s.name.clone(), refresh_minutes: s.refresh_minutes, id, other_ids: others, url: known.url.clone(), other_urls: known.other_urls.clone() };
            }
            s.take_in(known);
            first.get_or_insert(known);
        }
        // The id it is kept under is one a television still sends; the one in use, if that is sent.
        if let Some(known) = first.filter(|k| offered.contains(&k.id)) {
            s.known_by(&known.id);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(id: &str, name: &str, url: &str) -> Source {
        Source { id: id.into(), name: name.into(), url: url.into(), refresh_minutes: 1440, ..Default::default() }
    }
    fn login(port: &str) -> String {
        format!("http://p.example{port}/xmltv.php?username=me&password=pw")
    }
    fn shape(s: &[Source]) -> Vec<(String, Vec<String>)> {
        s.iter().map(|s| (s.id.clone(), s.ids().skip(1).cloned().collect())).collect()
    }

    /// The very case, as the television's list had it: SimplyVPS on 80, Resoluted, SimplyVPS on 2086.
    #[test]
    fn one_login_on_two_ports_is_one_guide() {
        let list = vec![
            at("a", "SimplyVPS", &login("")),
            at("r", "Resoluted", "http://r.example/xmltv.php?username=me&password=pw"),
            at("b", "SimplyVPS", &login(":2086")),
        ];
        let kept = one_per_login(list);
        assert_eq!(shape(&kept), vec![("a".into(), vec!["b".into()]), ("r".into(), vec![])]);
        assert_eq!(kept[0].addresses().cloned().collect::<Vec<_>>(), vec![login(""), login(":2086")], "the spare address is kept to fall back on");
    }

    #[test]
    fn however_the_same_login_is_written() {
        let first = at("a", "SimplyVPS", &login(""));
        for (why, url) in [
            ("over https", "https://p.example/xmltv.php?username=me&password=pw"),
            ("https on another port", "https://p.example:2083/xmltv.php?username=me&password=pw"),
            ("the port written out", "http://p.example:80/xmltv.php?username=me&password=pw"),
            ("the host in capitals", "http://P.EXAMPLE:8080/xmltv.php?username=me&password=pw"),
            ("the login the other way round", "http://p.example:8080/xmltv.php?password=pw&username=me"),
            ("a doubled slash", "http://p.example:8080//xmltv.php?username=me&password=pw"),
            ("a letter written as a code", "http://p.example:8080/xmltv.php?username=%6De&password=pw"),
        ] {
            for name in ["SimplyVPS", "simplyvps ", ""] {
                assert_eq!(one_per_login(vec![first.clone(), at("b", name, url)]).len(), 1, "{why}, called {name:?}");
            }
        }
    }

    #[test]
    fn what_is_really_another_guide_stays_one() {
        let first = at("a", "SimplyVPS", &login(""));
        for (why, other) in [
            ("another user", at("b", "SimplyVPS", "http://p.example:2086/xmltv.php?username=you&password=pw")),
            ("another password", at("b", "SimplyVPS", "http://p.example:2086/xmltv.php?username=me&password=other")),
            ("another server", at("b", "SimplyVPS", "http://q.example/xmltv.php?username=me&password=pw")),
            ("another page", at("b", "SimplyVPS", "http://p.example:2086/other.php?username=me&password=pw")),
            ("another name", at("b", "Second panel", &login(":2086"))),
        ] {
            assert_eq!(one_per_login(vec![first.clone(), other]).len(), 2, "{why}");
        }
        // Two services on one computer at home: no login, and only the port tells them apart.
        let home = |id: &str, port: &str| at(id, "Home", &format!("http://192.168.1.5:{port}/epg.xml"));
        assert_eq!(one_per_login(vec![home("a", "8409"), home("b", "9191")]).len(), 2);
        let half = |id: &str, port: &str| at(id, "Home", &format!("http://192.168.1.5:{port}/epg.xml?username=&password="));
        assert_eq!(one_per_login(vec![half("a", "8409"), half("b", "9191")]).len(), 2, "an empty login is none");
    }

    #[test]
    fn a_list_that_says_nothing_new_changes_nothing() {
        let list = || vec![at("a", "SimplyVPS", &login("")), at("b", "SimplyVPS", &login(":2086"))];
        let mut now = one_per_login(list());
        assert!(now[0].answer_from(&login(":2086")), "the second address is the one that answered");
        for _ in 0..3 {
            let next = merged(list(), &now);
            assert_eq!(next, now, "an older television goes on sending both");
            now = next;
        }
        let other_way = merged(vec![at("b", "SimplyVPS", &login(":2086")), at("a", "SimplyVPS", &login(""))], &now);
        assert_eq!(other_way, now, "the order they are sent in is not news");
        assert_eq!(merged(vec![at("a", "SimplyVPS", &login(""))], &now), now, "nor is one of them alone");
    }

    #[test]
    fn a_television_that_settles_on_the_other_address_is_asked_by_that_one() {
        let now = one_per_login(vec![at("a", "SimplyVPS", &login("")), at("b", "SimplyVPS", &login(":2086"))]);
        let next = merged(vec![at("b", "SimplyVPS", &login(":2086"))], &now);
        assert_eq!(shape(&next), vec![("b".into(), vec!["a".into()])], "kept under the id that is sent, and still answering to the old one");
        assert_eq!(next[0].addresses().count(), 2);
    }

    #[test]
    fn a_new_address_goes_first_and_the_old_ones_stay_behind_it() {
        let mut now = vec![at("a", "SimplyVPS", &login(""))];
        for port in ["8080", "2086", "2095", "8880", "2052"] {
            now = merged(vec![at(&format!("i{port}"), "SimplyVPS", &login(&format!(":{port}")))], &now);
            assert_eq!(now.len(), 1);
            assert_eq!((now[0].id.as_str(), now[0].url.as_str()), (format!("i{port}").as_str(), login(&format!(":{port}")).as_str()));
        }
        assert_eq!(now[0].addresses().count(), MAX_ADDRESSES, "they do not pile up");
        assert!(now[0].addresses().any(|u| *u == login(":8880")), "the newest are the ones kept: {}", now[0].other_urls.len());
    }

    #[test]
    fn a_provider_given_a_new_name_is_still_that_guide() {
        let now = one_per_login(vec![at("a", "SimplyVPS", &login("")), at("b", "SimplyVPS", &login(":2086"))]);
        let next = merged(vec![at("a", "Simply", &login(""))], &now);
        assert_eq!((next.len(), next[0].name.as_str(), next[0].other_ids.len()), (1, "Simply", 1));
    }

    #[test]
    fn a_guide_taken_off_the_list_goes() {
        let now = one_per_login(vec![at("a", "SimplyVPS", &login("")), at("r", "Resoluted", "http://r.example/x.xml")]);
        assert_eq!(shape(&merged(vec![at("r", "Resoluted", "http://r.example/x.xml")], &now)), vec![("r".into(), vec![])]);
        assert!(merged(Vec::new(), &now).is_empty());
    }
}
