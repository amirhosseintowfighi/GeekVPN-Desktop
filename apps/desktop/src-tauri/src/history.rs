//! «تاریخچه‌ی اتصال»: the last connections of this computer, newest first,
//! with the server, how long, how much and how each one ended (the Android
//! app's connection history). Written when a connection ends, never polled.

use std::path::PathBuf;
use std::sync::Mutex;

use geek_config::Route;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, State};

use crate::servers::ServersState;
use crate::store::Mode;

pub const CHANGED: &str = "history://changed";
const KEEP: usize = 100;

/// How a connection ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum End {
    /// «قطع» in the app, the tray, the shortcut, or quitting.
    #[default]
    Manual,
    /// «قطع خودکار» ran out.
    Timer,
    /// «سقف مصرف» was reached.
    Cap,
    /// «شبکه‌ها»: a trusted network was joined.
    Network,
    /// The core, sing-box or the helper went away.
    Failed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub server_name: String,
    pub started_ms: u64,
    pub ended_ms: u64,
    pub up: i64,
    pub down: i64,
    pub mode: Mode,
    pub route: Route,
    pub end: End,
    /// The failure's text, for `End::Failed`.
    #[serde(default)]
    pub message: Option<String>,
}

pub struct History {
    path: PathBuf,
    list: Mutex<Vec<Entry>>,
}

impl History {
    pub fn load(path: PathBuf) -> Self {
        let list = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        Self { path, list: Mutex::new(list) }
    }

    pub fn push(&self, app: Option<&AppHandle>, e: Entry) {
        {
            let mut l = self.list.lock().unwrap_or_else(|e| e.into_inner());
            l.insert(0, e);
            l.truncate(KEEP);
            self.save(&l);
        }
        if let Some(app) = app {
            let _ = app.emit(CHANGED, ());
        }
    }

    pub fn list(&self) -> Vec<Entry> {
        self.list.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn clear(&self) {
        let mut l = self.list.lock().unwrap_or_else(|e| e.into_inner());
        l.clear();
        self.save(&l);
    }

    fn save(&self, l: &[Entry]) {
        if let Ok(json) = serde_json::to_vec(l) {
            let tmp = self.path.with_extension("tmp");
            if std::fs::write(&tmp, json).is_ok() {
                let _ = std::fs::rename(&tmp, &self.path);
            }
        }
    }
}

#[tauri::command]
pub fn history_list(state: State<'_, ServersState>) -> Vec<Entry> {
    state.tunnel.history.list()
}

#[tauri::command]
pub fn history_clear(app: AppHandle, state: State<'_, ServersState>) {
    state.tunnel.history.clear();
    let _ = app.emit(CHANGED, ());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(n: u64) -> Entry {
        Entry { server_name: format!("s{n}"), started_ms: n, ended_ms: n + 1, up: 1, down: 2, mode: Mode::Proxy, route: Route::Smart, end: End::Manual, message: None }
    }

    #[test]
    fn keeps_the_newest_hundred_across_a_restart() {
        let dir = std::env::temp_dir().join(format!("geek-history-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("history.json");
        let _ = std::fs::remove_file(&path);
        let h = History::load(path.clone());
        for n in 0..105 {
            h.push(None, entry(n));
        }
        let again = History::load(path);
        let l = again.list();
        assert_eq!(l.len(), KEEP);
        assert_eq!(l[0].server_name, "s104");
        assert_eq!(l[KEEP - 1].server_name, "s5");
        again.clear();
        assert!(History::load(dir.join("history.json")).list().is_empty());
    }
}
