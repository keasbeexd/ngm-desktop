//! Step 2, by itself: watch NGM Addon's saved data, and when the game rewrites it
//! (logout or /reload), send the update codes NGM Addon left in it to NGM Peon.
//!
//! Idle otherwise: a file watcher, no timers. Waits until the game has
//! finished writing (a few quiet seconds), then sends each code once.

use crate::busy::Busy;
use crate::{companion, peon, saved, store};
use notify::event::{AccessKind, AccessMode, ModifyKind};
use notify::{EventKind, RecursiveMode, Watcher};
use serde::Serialize;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, Manager};

const QUIET: Duration = Duration::from_secs(3);
const REMEMBER: usize = 500; // codes already sent, so a restart doesn't send them again

const TOO_BIG: &str =
    "This guild's update is too big for your NGM Addon version. Update the NGM Addon, then /reload in WoW.";

/// The last send, for the window.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Last {
    /// Unix seconds
    pub at: u64,
    pub ok: bool,
    pub lines: Vec<String>,
}

#[derive(Default)]
pub struct Sync {
    watcher: Mutex<Option<notify::RecommendedWatcher>>,
    pub last: Mutex<Option<Last>>,
    /// the app's addon was just added: the game must restart to load it
    pub helper_new: Mutex<bool>,
    busy: Busy,
}

/// A send older than this counts as hung (each request gives up after 20 s).
const STALE: Duration = Duration::from_secs(5 * 60);

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn fingerprint(code: &str) -> u64 {
    let mut h = DefaultHasher::new();
    code.hash(&mut h);
    h.finish()
}

fn describe(s: &peon::Sent) -> String {
    let what = match (s.stored, s.calendar) {
        (0, false) => "nothing new".to_string(),
        (0, true) => "resets and holidays updated".to_string(),
        (1, c) => format!("1 change taken{}", if c { ", resets and holidays updated" } else { "" }),
        (n, c) => format!(
            "{n} changes taken{}",
            if c { ", resets and holidays updated" } else { "" }
        ),
    };
    let mut line = format!("<{}>: {what}", s.guild);
    if s.ranks {
        line.push_str(", ranks updated");
    }
    if s.role == "member" {
        line.push_str(" (your own characters)");
    }
    if s.refused > 0 {
        line.push_str(&format!(", {} not taken", s.refused));
    }
    line
}

/// One line per guild, however many parts its update came in.
fn add(all: &mut Vec<peon::Sent>, s: peon::Sent) {
    match all.iter_mut().find(|x| x.guild == s.guild && x.role == s.role) {
        Some(x) => {
            x.stored += s.stored;
            x.unchanged += s.unchanged;
            x.refused += s.refused;
            x.ranks |= s.ranks;
            x.calendar |= s.calendar;
        }
        None => all.push(s),
    }
}

/// Did this event write the file? Linux also reports opening and reading it,
/// and the app reads it itself: counting those made every send start the
/// next one, a few seconds apart, until NGM Peon refused (too many requests).
fn written(kind: &EventKind) -> bool {
    match kind {
        EventKind::Create(_) => true,
        EventKind::Modify(ModifyKind::Metadata(_)) => false,
        EventKind::Modify(_) => true,
        EventKind::Access(AccessKind::Close(AccessMode::Write)) => true,
        _ => false,
    }
}

/// Watches this game folder (replacing any earlier watch) and adds the
/// app's addon. Sends whatever's waiting right away.
pub fn start(handle: &AppHandle, forever: &Path) -> Result<(), String> {
    let app = handle.state::<crate::App>();
    *app.sync.watcher.lock().unwrap() = None;
    if companion::ensure(forever)? {
        *app.sync.helper_new.lock().unwrap() = true;
    }
    let (tx, rx) = mpsc::channel::<()>();
    let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        if let Ok(e) = res {
            if written(&e.kind)
                && e.paths
                    .iter()
                    .any(|p| p.file_name().map(|n| n == crate::wow::SAVED).unwrap_or(false))
            {
                let _ = tx.send(());
            }
        }
    })
    .map_err(|e| format!("Couldn't watch the game folder: {e}"))?;
    watcher
        .watch(&forever.join("WTF").join("Account"), RecursiveMode::Recursive)
        .map_err(|e| format!("Couldn't watch the game folder: {e}"))?;
    *app.sync.watcher.lock().unwrap() = Some(watcher);

    // one thread per watch: wait for a change, then for the game to finish
    // writing, then send (it ends when the watch is replaced or dropped)
    let h = handle.clone();
    std::thread::spawn(move || {
        while rx.recv().is_ok() {
            while rx.recv_timeout(QUIET).is_ok() {}
            let h2 = h.clone();
            tauri::async_runtime::spawn(async move { run(&h2).await });
        }
    });
    let h = handle.clone();
    tauri::async_runtime::spawn(async move { run(&h).await });
    Ok(())
}

/// Sends every code not sent yet. Nothing without a key or a game folder.
/// True when something was sent (or tried, or a send is already under way).
/// NGM Peon's news is checked either way.
pub async fn run(handle: &AppHandle) -> bool {
    let app = handle.state::<crate::App>();
    let sent = match app.sync.busy.take(STALE) {
        None => true, // already sending
        Some(_held) => {
            let result = send(&app).await;
            let sent = result.is_some();
            if let Some(last) = result {
                *app.sync.last.lock().unwrap() = Some(last);
                let _ = handle.emit("synced", ());
            }
            sent
        }
    };
    // NGM Peon's news, fresh for the next login (also when nothing was sent)
    crate::news::fetch(handle).await;
    sent
}

async fn send(app: &crate::App) -> Option<Last> {
    let key = store::key()?;
    let forever: PathBuf = app.settings.lock().unwrap().wow.clone()?;
    let mut lines = Vec::new();
    let mut taken = Vec::new();
    let mut ok = true;
    let mut any = false;
    'files: for file in saved::files(&forever) {
        // a guild's update may come in parts: after one that failed, the rest
        // wait, since the last tells NGM Peon it has everything
        let mut failed = Vec::new();
        for code in saved::codes(&file) {
            let f = fingerprint(&code);
            if app.settings.lock().unwrap().sent.contains(&f) {
                continue;
            }
            let guild = saved::guild_of(&code);
            if failed.contains(&guild) {
                continue;
            }
            any = true;
            if code.len() > saved::MAX_CODE {
                ok = false;
                lines.push(TOO_BIG.into());
                failed.push(guild);
                continue;
            }
            let done = |app: &crate::App| {
                let mut st = app.settings.lock().unwrap();
                st.sent.push(f);
                let extra = st.sent.len().saturating_sub(REMEMBER);
                st.sent.drain(..extra);
                let _ = store::save(&app.dir, &st);
            };
            match peon::update(&key, &code).await {
                Ok(s) => {
                    add(&mut taken, s);
                    done(app);
                }
                // an alt's guild without NGM Peon (or not linked there):
                // said once, not a failure, and not sent again
                Err(peon::Error::NotHere(m)) => {
                    let line = format!("{m} Skipped.");
                    if !lines.contains(&line) {
                        lines.push(line);
                    }
                    done(app);
                }
                Err(e) => {
                    ok = false;
                    lines.push(e.to_string());
                    if matches!(e, peon::Error::NotConnected(_)) {
                        store::forget_key();
                        break 'files;
                    }
                    failed.push(guild);
                }
            }
        }
    }
    lines.splice(0..0, taken.iter().map(describe));
    any.then(|| Last { at: now(), ok, lines })
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::event::{CreateKind, DataChange, MetadataKind, RenameMode};

    fn sent(stored: u32, calendar: bool) -> peon::Sent {
        peon::Sent {
            guild: "Nootropic".into(),
            role: "gm".into(),
            stored,
            unchanged: 0,
            refused: 0,
            ranks: false,
            calendar,
        }
    }

    #[test]
    fn says_what_was_taken_resets_and_holidays_too() {
        assert_eq!(describe(&sent(0, false)), "<Nootropic>: nothing new");
        assert_eq!(describe(&sent(0, true)), "<Nootropic>: resets and holidays updated");
        assert_eq!(
            describe(&sent(1, true)),
            "<Nootropic>: 1 change taken, resets and holidays updated"
        );
        assert_eq!(describe(&sent(3, false)), "<Nootropic>: 3 changes taken");
        // an older NGM Peon doesn't send the field
        let old: peon::Sent =
            serde_json::from_str(r#"{"guild":"G","role":"gm","stored":0,"unchanged":0,"refused":0,"ranks":false}"#)
                .unwrap();
        assert!(!old.calendar);
    }

    #[test]
    fn an_update_in_parts_is_one_line() {
        let mut all = Vec::new();
        for s in [sent(2, false), sent(0, false), sent(3, true)] {
            add(&mut all, s);
        }
        assert_eq!(all.len(), 1);
        assert_eq!(
            describe(&all[0]),
            "<Nootropic>: 5 changes taken, resets and holidays updated"
        );
    }

    #[test]
    fn only_writes_count_not_reads() {
        // the game writing its saved data
        assert!(written(&EventKind::Create(CreateKind::File)));
        assert!(written(&EventKind::Modify(ModifyKind::Data(DataChange::Any))));
        assert!(written(&EventKind::Modify(ModifyKind::Name(RenameMode::To))));
        assert!(written(&EventKind::Access(AccessKind::Close(AccessMode::Write))));
        // the app (or anything else) only reading it
        assert!(!written(&EventKind::Access(AccessKind::Open(AccessMode::Any))));
        assert!(!written(&EventKind::Access(AccessKind::Close(AccessMode::Read))));
        assert!(!written(&EventKind::Modify(ModifyKind::Metadata(MetadataKind::Any))));
    }
}
