//! Custom edition: upstream releases are informational only.
//! No installer is downloaded, cached, or launched by this updater.
pub mod offer;

use std::cell::RefCell;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::Duration;
use crate::events::{AppEvent, EventSender};
use crate::log;
use crate::net::{self, Net};
use offer::Offer;

pub const PAGE: &str = "https://github.com/Rover1218/PixelPerch";
pub const SPONSOR: &str = "https://github.com/sponsors/Rover1218";
pub const UPSTREAM_RELEASES: &str = "https://github.com/Rover1218/PixelPerch/releases";
pub const CUSTOM_PROJECT: &str = "https://github.com/hxru/PixelPerch";
pub const CUSTOM_VERSION: &str = "1.0.7-preview.9";
pub const UPSTREAM_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Only a verified numeric upstream release can select a release page.
pub fn changelog_url() -> String {
    match status() {
        Status::Upstream { version, .. } if offer::version_of(&version).is_some() =>
            format!("{UPSTREAM_RELEASES}/tag/v{version}"),
        _ => UPSTREAM_RELEASES.to_string(),
    }
}
const METADATA: &str = "https://github.com/Rover1218/PixelPerch/releases/latest/download/update.json";
const EVERY: Duration = Duration::from_secs(10 * 60);
const FIRST: Duration = Duration::from_secs(20);
const BLOCKED: &str = "Custom update protection: install a tested custom build manually.";

#[derive(Clone, Debug, PartialEq, Default)]
pub enum Status {
    #[default]
    Unknown,
    Looking,
    Latest,
    // Retained for existing UI consumers; never emitted by this edition.
    Ready(Offer),
    Trouble,
    Upstream { version: String, newer: bool },
}

thread_local! {
    static THREAD: RefCell<Option<(bool, Sender<()>)>> = const { RefCell::new(None) };
    static STATUS: RefCell<Status> = const { RefCell::new(Status::Unknown) };
    static NOTIFIED: RefCell<Option<String>> = const { RefCell::new(None) };
}

pub fn sync(by_itself: bool, tx: &EventSender) {
    THREAD.with_borrow_mut(|t| {
        if t.as_ref().is_some_and(|(b, _)| *b == by_itself) { return; }
        let (ask, asked) = channel();
        let tx = tx.clone();
        net::spawn("upstream-check", move || run(&tx, &asked, by_itself));
        *t = Some((by_itself, ask));
    });
}

pub fn status() -> Status { STATUS.with_borrow(Clone::clone) }

pub fn check_now() {
    if THREAD.with_borrow(|t| t.as_ref().is_some_and(|(_, ask)| ask.send(()).is_ok())) {
        STATUS.set(Status::Looking);
    }
}

/// Even a stale UI action cannot start an installer.
pub fn ask_install() { log::debug(BLOCKED); }

pub fn install() -> Result<(), String> { Err(BLOCKED.into()) }

/// Accept upstream metadata, never an installable offer. Notify once per
/// newer version in this session, including after manual rechecks.
pub fn note(now: Status) -> bool {
    let now = match now { Status::Ready(_) => Status::Trouble, other => other };
    let notify = if let Status::Upstream { version, newer: true } = &now {
        NOTIFIED.with_borrow_mut(|last| {
            if last.as_ref() == Some(version) { false }
            else { *last = Some(version.clone()); true }
        })
    } else { false };
    STATUS.set(now);
    notify
}

fn run(tx: &EventSender, asked: &Receiver<()>, by_itself: bool) {
    let mut wait = FIRST;
    loop {
        let next = if by_itself { asked.recv_timeout(wait) } else { asked.recv().map_err(|_| RecvTimeoutError::Disconnected) };
        if next == Err(RecvTimeoutError::Disconnected) { return; }
        wait = EVERY;
        let now = look().unwrap_or_else(|e| {
            log::debug(&format!("upstream check: {e}"));
            Status::Trouble
        });
        tx.send(AppEvent::Update(now));
    }
}

fn metadata_status(json: serde_json::Value, current: offer::Version) -> Result<Status, String> {
    let version = offer::verified_version(json).ok_or("upstream metadata signature or version is invalid")?;
    let newer = offer::version_of(&version).is_some_and(|v| v > current);
    Ok(Status::Upstream { version, newer })
}

fn look() -> Result<Status, String> {
    let net = Net::new().map_err(|e| e.to_string())?;
    let json = net.json(METADATA).map_err(|e| e.to_string())?.ok_or("no upstream metadata found")?;
    metadata_status(json, offer::current())
}

#[derive(Debug, PartialEq)]
pub enum Finished { New, Not }

/// Old updater markers are not treated as instructions or successful updates.
/// Normal setup housekeeping remains separate from upstream checks.
pub fn finish() -> Option<Finished> {
    if let Some(app) = crate::config::data_dir().parent() {
        crate::setup::install::tidy(app);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_metadata_is_only_informational() {
        let json: serde_json::Value = serde_json::from_str(offer::SIGNED).unwrap();
        assert_eq!(metadata_status(json.clone(), [0, 0, 0]).unwrap(),
            Status::Upstream { version: "0.0.1".into(), newer: true });
        assert_eq!(metadata_status(json, [1, 0, 0]).unwrap(),
            Status::Upstream { version: "0.0.1".into(), newer: false });
        assert!(metadata_status(serde_json::json!({"version":"99.0.0"}), [0,0,0]).is_err());
    }

    #[test]
    fn even_a_signed_install_offer_cannot_be_installed() {
        let json = serde_json::from_str(offer::SIGNED).unwrap();
        let offer::Found::Newer(o) = offer::read(json, [0,0,0]) else { panic!() };
        assert!(!note(Status::Ready(o)));
        assert_eq!(status(), Status::Trouble);
        assert!(install().is_err());
    }

    #[test]
    fn upstream_notice_is_once_per_version() {
        let s = Status::Upstream { version: "9.9.9".into(), newer: true };
        assert!(note(s.clone()));
        STATUS.set(Status::Looking);
        assert!(!note(s));
    }
}
