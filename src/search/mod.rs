//! Quick search: apps, Windows' settings pages and files by name, as you
//! type. Everything is looked up on this PC; only "Search the web" goes
//! out, and only when it is picked.

pub mod calc;
pub mod index;
pub mod pages;
pub mod panel;
pub mod recent;
pub mod shell;

use std::collections::HashMap;

use crate::i18n::{tr, trf};
use pages::PAGES;

/// An app from Windows' Applications folder.
#[derive(Clone, Debug, PartialEq)]
pub struct AppItem {
    pub name: String,
    pub id: String,
}

/// What a result opens.
#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    App(String),
    /// A settings page's address.
    Page(&'static str),
    /// A file's or folder's path.
    File(String),
    /// The words to look for on the web.
    Web(String),
    /// A calculated answer, copied on selection.
    Answer(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    /// A settings page's in English (see `shown_name`).
    pub name: String,
    /// What it is: "App", "Settings" (in English, see `shown_detail`), or
    /// the folder a file is in.
    pub detail: String,
    pub target: Target,
}

impl Found {
    /// The name as shown: a settings page's in the current language.
    pub fn shown_name(&self) -> &str {
        match self.target {
            Target::Page(_) => tr(&self.name),
            _ => &self.name,
        }
    }

    /// What it is, as shown: a file's folder as it is, "App" and
    /// "Settings" in the current language.
    pub fn shown_detail(&self) -> &str {
        match self.target {
            Target::File(_) => &self.detail,
            _ => tr(&self.detail),
        }
    }
}

/// News from the background.
#[derive(Debug)]
pub enum News {
    Apps(Vec<AppItem>),
    /// Paths for question number `asked`, newest first; `None` when Windows'
    /// search can't be asked.
    Files { asked: u64, paths: Option<Vec<String>> },
    /// An icon's pixels (premultiplied BGRA), by what it belongs to.
    Icon { of: String, size: (u32, u32), pixels: Vec<u8> },
}

/// Most results kept.
const MOST: usize = 14;
/// Where a file stands against an app that matches as well.
const PAGE_AFTER: u32 = 2;
const FILE_AFTER: u32 = 4;
/// Files of one name shown at most.
const SAME_NAME: usize = 2;

/// How well `name` answers `query`, lower being better; `None`: not at all.
pub fn score(name: &str, query: &str) -> Option<u32> {
    let (name, query) = (name.to_lowercase(), query.trim().to_lowercase());
    if query.is_empty() {
        return None;
    }
    if name == query {
        return Some(0);
    }
    if name.starts_with(&query) {
        return Some(10);
    }
    let words: Vec<&str> = name.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    let asked: Vec<&str> = query.split_whitespace().collect();
    if asked.iter().all(|q| words.iter().any(|w| w.starts_with(q))) {
        return Some(20);
    }
    let initials: String = words.iter().filter_map(|w| w.chars().next()).collect();
    if query.chars().count() > 1 && initials.starts_with(&query) {
        return Some(30);
    }
    // One or two letters inside a word match nearly everything.
    (query.chars().count() > 2 && asked.iter().all(|q| name.contains(q))).then_some(50)
}

/// A path's last part, and the folder it is in.
pub fn split_path(path: &str) -> (&str, &str) {
    path.rsplit_once('\\').map_or((path, ""), |(dir, name)| (name, dir))
}

/// A folder with its middle left out: the drive and the last two names.
fn short_folder(dir: &str) -> String {
    let parts: Vec<&str> = dir.split('\\').collect();
    match parts.as_slice() {
        [drive, _, .., a, b] => format!("{drive}\\…\\{a}\\{b}"),
        _ => dir.to_string(),
    }
}

/// The results for `query`, the best first. `files` are paths that already
/// match, the newest first.
pub fn rank(apps: &[AppItem], files: &[String], query: &str) -> Vec<Found> {
    let query = query.trim();
    if query.is_empty() {
        return Vec::new();
    }
    let of_apps = apps.iter().filter_map(|a| {
        let s = score(&a.name, query)?;
        Some((s, Found { name: a.name.clone(), detail: k!("App").into(), target: Target::App(a.id.clone()) }))
    });
    let of_pages = PAGES.iter().filter_map(|p| {
        // What it is also called counts a little less than its name.
        // Its name in the language shown, or in English.
        let named = score(tr(p.name), query).into_iter().chain(score(p.name, query)).min();
        let s = named.or_else(|| p.also.split(',').filter_map(|w| score(w, query)).min().map(|s| s + 5))?;
        Some((s + PAGE_AFTER, Found { name: p.name.into(), detail: k!("Settings").into(), target: Target::Page(p.address) }))
    });
    let mut seen: HashMap<String, usize> = HashMap::new();
    let of_files = files.iter().filter_map(|path| {
        let (name, dir) = split_path(path);
        let times = seen.entry(name.to_lowercase()).or_default();
        *times += 1;
        // A file's whole name is no better than the start of an app's.
        let s = score(name, query).unwrap_or(40).max(10);
        (*times <= SAME_NAME).then(|| (s + FILE_AFTER, Found { name: name.into(), detail: short_folder(dir), target: Target::File(path.clone()) }))
    });
    let mut all: Vec<(u32, Found)> = of_apps.chain(of_pages).chain(of_files).collect();
    // Equals keep their order (files: the newest first).
    all.sort_by_key(|(s, _)| *s);
    let web = Found { name: trf("Search the web for “{}”", &[&query]), detail: String::new(), target: Target::Web(query.into()) };
    let answer = calc::eval(query).map(|v| Found { name: format!("= {}", calc::shown(v)), detail: k!("Copy").into(), target: Target::Answer(calc::shown(v)) });
    answer.into_iter().chain(all.into_iter().map(|(_, f)| f).take(MOST)).chain([web]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(name: &str) -> AppItem {
        AppItem { name: name.into(), id: format!("id-{name}") }
    }

    #[test]
    fn the_closer_the_name_the_better_the_score() {
        let s = |q| score("Visual Studio Code", q);
        assert_eq!(s("visual studio code"), Some(0));
        assert!(s("vis") < s("code") && s("code") < s("vsc") && s("vsc") < s("udio"));
        assert!(s("stu co").is_some());
        assert_eq!((s("xyz"), s(""), s("  ")), (None, None, None));
        // Two letters somewhere inside are no match.
        assert_eq!(s("di"), None);
    }

    #[test]
    fn a_sum_is_answered_first_and_words_are_not() {
        let r = rank(&[app("Calculator")], &[], "6*7");
        assert_eq!((r[0].name.as_str(), &r[0].target), ("= 42", &Target::Answer("42".into())));
        assert!(rank(&[app("Calculator")], &[], "calc").iter().all(|f| !matches!(f.target, Target::Answer(_))));
    }

    #[test]
    fn letters_beyond_english_match_too() {
        assert_eq!(score("Éditeur", "éd"), Some(10));
        assert_eq!(score("ক্যালকুলেটর", "ক্যাল"), Some(10));
    }

    #[test]
    fn an_app_stands_before_a_file_of_the_same_name_and_the_web_is_last() {
        let files = ["D:\\a\\notes.txt".to_string(), "D:\\b\\Notepad guide.pdf".to_string()];
        let r = rank(&[app("Paint"), app("Notepad")], &files, "note");
        let kinds: Vec<&str> = r.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(kinds, ["Notepad", "notes.txt", "Notepad guide.pdf", "Search the web for “note”"]);
        assert_eq!(r[1].detail, "D:\\a");
    }

    #[test]
    fn files_of_one_name_dont_push_out_the_settings_page() {
        let files: Vec<String> = (0..20).map(|i| format!("D:\\{i}\\Bluetooth")).collect();
        let r = rank(&[], &files, "bluetooth");
        assert_eq!(r[0].target, Target::Page("ms-settings:bluetooth"));
        assert_eq!(r.iter().filter(|f| f.name == "Bluetooth").count(), 2);
    }

    #[test]
    fn long_folders_keep_their_ends() {
        assert_eq!(short_folder("D:\\a"), "D:\\a");
        assert_eq!(short_folder("D:\\a\\b"), "D:\\a\\b");
        assert_eq!(short_folder("D:\\a\\b\\c\\d"), "D:\\…\\c\\d");
    }

    #[test]
    fn settings_pages_are_found_by_what_people_call_them() {
        let first = |q: &str| rank(&[], &[], q)[0].target.clone();
        assert_eq!(first("bluetooth"), Target::Page("ms-settings:bluetooth"));
        assert_eq!(first("wifi"), Target::Page("ms-settings:network-wifi"));
        assert_eq!(first("uninstall"), Target::Page("ms-settings:appsfeatures"));
        assert_eq!(first("microphone"), Target::Page(crate::taskbar::tray::MIC_SETTINGS));
    }

    #[test]
    fn nothing_typed_finds_nothing_and_long_lists_are_cut() {
        assert!(rank(&[app("Paint")], &[], " ").is_empty());
        let many: Vec<AppItem> = (0..40).map(|i| app(&format!("Paint {i}"))).collect();
        assert_eq!(rank(&many, &[], "paint").len(), MOST + 1);
    }

    #[test]
    fn a_path_splits_into_name_and_folder() {
        assert_eq!(split_path("C:\\a\\b.txt"), ("b.txt", "C:\\a"));
        assert_eq!(split_path("b.txt"), ("b.txt", ""));
    }
}
