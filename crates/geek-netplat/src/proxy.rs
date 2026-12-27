use serde::{Deserialize, Serialize};

use crate::{NetError, ProxySpec};

/// What the system proxy looked like before GeekVPN changed it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Snapshot {
    /// GNOME and relatives: the `org.gnome.system.proxy` keys, verbatim.
    Gnome { values: Vec<(String, String, String)> },
    /// KDE: kioslaverc's `[Proxy Settings]` entries, verbatim (None = unset).
    Kde { tool: String, values: Vec<(String, Option<String>)> },
    /// Windows: the Internet Settings registry values (None = absent).
    Windows { values: Vec<(String, Option<RegValue>)> },
    /// macOS: per network service, the three proxies' `networksetup` state.
    Macos { services: Vec<MacService> },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum RegValue {
    Dword(u32),
    Str(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MacService {
    pub name: String,
    /// (kind, enabled, host, port) for web, secureweb and socksfirewall.
    pub proxies: Vec<(String, bool, String, String)>,
    pub bypass: Vec<String>,
}

/// Points the system proxy at GeekVPN's local ports and returns what was there.
/// A change that fails half-way is undone before the error is returned.
pub fn apply_system_proxy(spec: &ProxySpec) -> Result<Snapshot, NetError> {
    apply_with(&System, spec, None)
}

/// As [`apply_system_proxy`], but what was there is on disk in `journal`
/// before anything changes, so a crash at any point can be undone on the
/// next start. A journal already on disk is the user's own settings from an
/// earlier run that was never undone: it is kept, and returned, rather than
/// replaced by a reading that may already be GeekVPN's.
pub fn apply_system_proxy_journaled(spec: &ProxySpec, journal: &ProxyJournal) -> Result<Snapshot, NetError> {
    apply_with(&System, spec, Some(journal))
}

/// Puts back what `apply_system_proxy` replaced.
pub fn restore_system_proxy(snapshot: &Snapshot) -> Result<(), NetError> {
    imp::restore(snapshot)
}

/// One platform's proxy settings: read, change, put back.
trait Backend {
    fn read(&self, spec: &ProxySpec) -> Result<Snapshot, NetError>;
    fn write(&self, spec: &ProxySpec, before: &Snapshot) -> Result<(), NetError>;
    fn restore(&self, snapshot: &Snapshot) -> Result<(), NetError>;
}

struct System;

impl Backend for System {
    fn read(&self, spec: &ProxySpec) -> Result<Snapshot, NetError> {
        imp::read(spec)
    }
    fn write(&self, spec: &ProxySpec, before: &Snapshot) -> Result<(), NetError> {
        imp::write(spec, before)
    }
    fn restore(&self, snapshot: &Snapshot) -> Result<(), NetError> {
        imp::restore(snapshot)
    }
}

fn apply_with(b: &dyn Backend, spec: &ProxySpec, journal: Option<&ProxyJournal>) -> Result<Snapshot, NetError> {
    let read = b.read(spec)?;
    let original = match journal {
        Some(j) => j.keep(&read)?,
        None => read.clone(),
    };
    if let Err(e) = b.write(spec, &read) {
        // Half-applied: put back the user's settings now, not at next start.
        if b.restore(&original).is_ok() {
            if let Some(j) = journal {
                j.clear();
            }
        }
        return Err(e);
    }
    Ok(original)
}

/// The user's proxy settings on disk while GeekVPN has changed them.
pub struct ProxyJournal(std::path::PathBuf);

impl ProxyJournal {
    pub fn new(path: impl Into<std::path::PathBuf>) -> Self {
        Self(path.into())
    }

    /// The saved settings, if a run left some (an unreadable file reads as
    /// none, since nothing can be restored from it).
    pub fn load(&self) -> Option<Snapshot> {
        std::fs::read(&self.0).ok().and_then(|b| serde_json::from_slice(&b).ok())
    }

    /// Saves `snapshot` unless settings are already saved; what is saved
    /// either way comes back.
    fn keep(&self, snapshot: &Snapshot) -> Result<Snapshot, NetError> {
        if let Some(old) = self.load() {
            return Ok(old);
        }
        self.write(snapshot)?;
        Ok(snapshot.clone())
    }

    /// Atomic: a temporary file, flushed to disk, then renamed over the
    /// journal, readable by the user only. A power cut leaves the old file
    /// or the new one, never half of one.
    fn write(&self, snapshot: &Snapshot) -> Result<(), NetError> {
        use std::io::Write;
        let fail = |e: std::io::Error| NetError::Failed(format!("proxy journal: {e}"));
        if let Some(dir) = self.0.parent() {
            std::fs::create_dir_all(dir).map_err(fail)?;
        }
        let tmp = self.0.with_extension("tmp");
        let bytes = serde_json::to_vec(snapshot).map_err(|e| NetError::Failed(e.to_string()))?;
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp).map_err(fail)?;
        f.write_all(&bytes).map_err(fail)?;
        f.sync_all().map_err(fail)?;
        drop(f);
        std::fs::rename(&tmp, &self.0).map_err(fail)
    }

    /// The settings were put back: nothing left to undo.
    pub fn clear(&self) {
        let _ = std::fs::remove_file(&self.0);
    }

    /// Puts back saved settings, if any. The journal goes only once that
    /// worked, so a failure is tried again at the next start. Ok(false):
    /// there was nothing to do.
    pub fn restore(&self) -> Result<bool, NetError> {
        let Some(s) = self.load() else {
            self.clear();
            return Ok(false);
        };
        restore_system_proxy(&s)?;
        self.clear();
        Ok(true)
    }
}

#[cfg(any(target_os = "linux", test))]
pub(crate) mod linux_values {
    use crate::{ProxySpec, BYPASS};

    /// The GNOME keys GeekVPN sets: schema, key, GVariant text.
    pub fn gnome(spec: &ProxySpec) -> Vec<(String, String, String)> {
        let h = format!("'{}'", ProxySpec::HOST);
        let ignore = format!("[{}]", BYPASS.iter().map(|b| format!("'{b}'")).collect::<Vec<_>>().join(", "));
        [
            ("org.gnome.system.proxy", "mode", "'manual'".to_string()),
            ("org.gnome.system.proxy", "ignore-hosts", ignore),
            ("org.gnome.system.proxy.http", "host", h.clone()),
            ("org.gnome.system.proxy.http", "port", spec.http_port.to_string()),
            ("org.gnome.system.proxy.https", "host", h.clone()),
            ("org.gnome.system.proxy.https", "port", spec.http_port.to_string()),
            ("org.gnome.system.proxy.socks", "host", h),
            ("org.gnome.system.proxy.socks", "port", spec.socks_port.to_string()),
        ]
        .into_iter()
        .map(|(s, k, v)| (s.to_string(), k.to_string(), v))
        .collect()
    }

    /// kioslaverc `[Proxy Settings]`: ProxyType 1 is "manual".
    pub fn kde(spec: &ProxySpec) -> Vec<(String, String)> {
        let http = format!("http://{} {}", ProxySpec::HOST, spec.http_port);
        vec![
            ("ProxyType".into(), "1".into()),
            ("httpProxy".into(), http.clone()),
            ("httpsProxy".into(), http),
            ("socksProxy".into(), format!("socks://{} {}", ProxySpec::HOST, spec.socks_port)),
            ("NoProxyFor".into(), BYPASS.join(",")),
        ]
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use std::process::Command;

    use super::{linux_values, Snapshot};
    use crate::{NetError, ProxySpec};

    fn run(cmd: &str, args: &[&str]) -> Result<String, NetError> {
        let out = Command::new(cmd).args(args).output().map_err(|e| NetError::Failed(format!("{cmd}: {e}")))?;
        if !out.status.success() {
            return Err(NetError::Failed(format!("{cmd}: {}", String::from_utf8_lossy(&out.stderr).trim())));
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    fn desktop() -> String {
        std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default().to_ascii_uppercase()
    }

    fn kde_tool() -> Option<&'static str> {
        ["kwriteconfig6", "kwriteconfig5"].into_iter().find(|t| Command::new(t).arg("--help").output().is_ok())
    }

    fn has_gnome_schema() -> bool {
        run("gsettings", &["list-keys", "org.gnome.system.proxy"]).is_ok()
    }

    pub fn read(spec: &ProxySpec) -> Result<Snapshot, NetError> {
        if desktop().contains("KDE") {
            if let Some(tool) = kde_tool() {
                let read = tool.replace("write", "read");
                let before = linux_values::kde(spec)
                    .iter()
                    .map(|(k, _)| {
                        let v = run(&read, &["--file", "kioslaverc", "--group", "Proxy Settings", "--key", k]).ok();
                        (k.clone(), v.filter(|s| !s.is_empty()))
                    })
                    .collect();
                return Ok(Snapshot::Kde { tool: tool.into(), values: before });
            }
        }
        if has_gnome_schema() {
            let before = linux_values::gnome(spec)
                .iter()
                .map(|(s, k, _)| Ok((s.clone(), k.clone(), run("gsettings", &["get", s, k])?)))
                .collect::<Result<Vec<_>, NetError>>()?;
            return Ok(Snapshot::Gnome { values: before });
        }
        Err(NetError::Unsupported)
    }

    /// Changes the backend `before` was read from.
    pub fn write(spec: &ProxySpec, before: &Snapshot) -> Result<(), NetError> {
        match before {
            Snapshot::Kde { tool, .. } => {
                for (k, v) in &linux_values::kde(spec) {
                    run(tool, &["--file", "kioslaverc", "--group", "Proxy Settings", "--key", k, v])?;
                }
                kde_notify();
                Ok(())
            }
            Snapshot::Gnome { .. } => {
                // Mode last: the ports must be right before anything uses them.
                for (s, k, v) in linux_values::gnome(spec).iter().rev() {
                    run("gsettings", &["set", s, k, v])?;
                }
                Ok(())
            }
            _ => Err(NetError::Unsupported),
        }
    }

    pub fn restore(snapshot: &Snapshot) -> Result<(), NetError> {
        match snapshot {
            Snapshot::Gnome { values } => {
                for (s, k, v) in values {
                    run("gsettings", &["set", s, k, v])?;
                }
                Ok(())
            }
            Snapshot::Kde { tool, values } => {
                for (k, v) in values {
                    match v {
                        Some(v) => run(tool, &["--file", "kioslaverc", "--group", "Proxy Settings", "--key", k, v])?,
                        None => run(tool, &["--file", "kioslaverc", "--group", "Proxy Settings", "--key", k, "--delete"])?,
                    };
                }
                kde_notify();
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// KIO re-reads kioslaverc only when told to.
    fn kde_notify() {
        let _ = Command::new("dbus-send")
            .args(["--type=signal", "/KIO/Scheduler", "org.kde.KIO.Scheduler.reparseSlaveConfiguration", "string:"])
            .status();
    }
}

#[cfg(target_os = "windows")]
mod imp {
    use winreg::enums::{HKEY_CURRENT_USER, KEY_READ, KEY_WRITE};
    use winreg::RegKey;
    use windows_sys::Win32::Networking::WinInet::{
        InternetSetOptionW, INTERNET_OPTION_REFRESH, INTERNET_OPTION_SETTINGS_CHANGED,
    };

    use super::{RegValue, Snapshot};
    use crate::{NetError, ProxySpec, BYPASS};

    const PATH: &str = r"Software\Microsoft\Windows\CurrentVersion\Internet Settings";
    const DWORDS: &[&str] = &["ProxyEnable"];
    const STRINGS: &[&str] = &["ProxyServer", "ProxyOverride", "AutoConfigURL"];

    fn key(write: bool) -> Result<RegKey, NetError> {
        let flags = if write { KEY_READ | KEY_WRITE } else { KEY_READ };
        RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(PATH, flags).map_err(|e| NetError::Failed(e.to_string()))
    }

    /// WinINet caches the settings; without this, browsers keep the old ones.
    fn notify() {
        unsafe {
            InternetSetOptionW(std::ptr::null(), INTERNET_OPTION_SETTINGS_CHANGED, std::ptr::null(), 0);
            InternetSetOptionW(std::ptr::null(), INTERNET_OPTION_REFRESH, std::ptr::null(), 0);
        }
    }

    pub fn read(_: &ProxySpec) -> Result<Snapshot, NetError> {
        let k = key(false)?;
        let mut before = Vec::new();
        for name in DWORDS {
            before.push((name.to_string(), k.get_value::<u32, _>(name).ok().map(RegValue::Dword)));
        }
        for name in STRINGS {
            before.push((name.to_string(), k.get_value::<String, _>(name).ok().map(RegValue::Str)));
        }
        Ok(Snapshot::Windows { values: before })
    }

    pub fn write(spec: &ProxySpec, _: &Snapshot) -> Result<(), NetError> {
        let k = key(true)?;
        let server = format!(
            "http={h}:{p};https={h}:{p};socks={h}:{s}",
            h = ProxySpec::HOST,
            p = spec.http_port,
            s = spec.socks_port
        );
        let bypass = format!("{};<local>", BYPASS.join(";"));
        let err = |e: std::io::Error| NetError::Failed(e.to_string());
        k.set_value("ProxyServer", &server).map_err(err)?;
        k.set_value("ProxyOverride", &bypass).map_err(err)?;
        // A PAC script would win over the manual proxy.
        let _ = k.delete_value("AutoConfigURL");
        k.set_value("ProxyEnable", &1u32).map_err(err)?;
        notify();
        Ok(())
    }

    pub fn restore(snapshot: &Snapshot) -> Result<(), NetError> {
        let Snapshot::Windows { values } = snapshot else { return Ok(()) };
        let k = key(true)?;
        let err = |e: std::io::Error| NetError::Failed(e.to_string());
        for (name, v) in values {
            match v {
                Some(RegValue::Dword(d)) => k.set_value(name, d).map_err(err)?,
                Some(RegValue::Str(s)) => k.set_value(name, s).map_err(err)?,
                None => {
                    let _ = k.delete_value(name);
                }
            }
        }
        notify();
        Ok(())
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use std::process::Command;

    use super::{MacService, Snapshot};
    use crate::{NetError, ProxySpec, BYPASS};

    const KINDS: &[&str] = &["webproxy", "securewebproxy", "socksfirewallproxy"];

    fn ns(args: &[&str]) -> Result<String, NetError> {
        let out = Command::new("/usr/sbin/networksetup").args(args).output().map_err(|e| NetError::Failed(e.to_string()))?;
        if !out.status.success() {
            return Err(NetError::Failed(String::from_utf8_lossy(&out.stderr).trim().to_string()));
        }
        Ok(String::from_utf8_lossy(&out.stdout).to_string())
    }

    /// Enabled services only; a leading `*` marks a disabled one.
    fn services() -> Result<Vec<String>, NetError> {
        Ok(ns(&["-listallnetworkservices"])?
            .lines()
            .skip(1)
            .filter(|l| !l.starts_with('*') && !l.trim().is_empty())
            .map(|l| l.trim().to_string())
            .collect())
    }

    fn read_one(service: &str, kind: &str) -> (bool, String, String) {
        let text = ns(&[&format!("-get{kind}"), service]).unwrap_or_default();
        let field = |k: &str| {
            text.lines()
                .find_map(|l| l.strip_prefix(k).map(|v| v.trim().to_string()))
                .unwrap_or_default()
        };
        (field("Enabled:") == "Yes", field("Server:"), field("Port:"))
    }

    pub fn read(_: &ProxySpec) -> Result<Snapshot, NetError> {
        let mut saved = Vec::new();
        for s in services()? {
            let proxies = KINDS
                .iter()
                .map(|k| {
                    let (on, host, port) = read_one(&s, k);
                    (k.to_string(), on, host, port)
                })
                .collect();
            let bypass = ns(&["-getproxybypassdomains", &s])
                .unwrap_or_default()
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with("There aren't"))
                .map(String::from)
                .collect();
            saved.push(MacService { name: s, proxies, bypass });
        }
        Ok(Snapshot::Macos { services: saved })
    }

    /// Every service `before` saved, so a restore puts back all it changed.
    pub fn write(spec: &ProxySpec, before: &Snapshot) -> Result<(), NetError> {
        let Snapshot::Macos { services } = before else { return Err(NetError::Unsupported) };
        for svc in services {
            let s = &svc.name;
            let http = spec.http_port.to_string();
            let socks = spec.socks_port.to_string();
            ns(&["-setwebproxy", &s, ProxySpec::HOST, &http])?;
            ns(&["-setsecurewebproxy", &s, ProxySpec::HOST, &http])?;
            ns(&["-setsocksfirewallproxy", &s, ProxySpec::HOST, &socks])?;
            let mut args = vec!["-setproxybypassdomains", s.as_str()];
            args.extend(BYPASS.iter().copied());
            ns(&args)?;
        }
        Ok(())
    }

    pub fn restore(snapshot: &Snapshot) -> Result<(), NetError> {
        let Snapshot::Macos { services } = snapshot else { return Ok(()) };
        for svc in services {
            for (kind, on, host, port) in &svc.proxies {
                if *on && !host.is_empty() {
                    ns(&[&format!("-set{kind}"), &svc.name, host, port])?;
                } else {
                    ns(&[&format!("-set{kind}state"), &svc.name, "off"])?;
                }
            }
            let mut args = vec!["-setproxybypassdomains".to_string(), svc.name.clone()];
            if svc.bypass.is_empty() {
                args.push("Empty".into());
            } else {
                args.extend(svc.bypass.iter().cloned());
            }
            ns(&args.iter().map(String::as_str).collect::<Vec<_>>())?;
        }
        Ok(())
    }
}

#[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
mod imp {
    use super::Snapshot;
    use crate::{NetError, ProxySpec};
    pub fn read(_: &ProxySpec) -> Result<Snapshot, NetError> {
        Err(NetError::Unsupported)
    }
    pub fn write(_: &ProxySpec, _: &Snapshot) -> Result<(), NetError> {
        Err(NetError::Unsupported)
    }
    pub fn restore(_: &Snapshot) -> Result<(), NetError> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gnome_sets_every_scheme_to_the_local_ports() {
        let v = linux_values::gnome(&ProxySpec { http_port: 10809, socks_port: 10808 });
        let get = |s: &str, k: &str| v.iter().find(|(a, b, _)| a == s && b == k).map(|x| x.2.clone()).unwrap();
        assert_eq!(get("org.gnome.system.proxy", "mode"), "'manual'");
        assert_eq!(get("org.gnome.system.proxy.https", "port"), "10809");
        assert_eq!(get("org.gnome.system.proxy.socks", "port"), "10808");
        assert!(get("org.gnome.system.proxy", "ignore-hosts").contains("'192.168.*'"));
    }

    #[test]
    fn kde_switches_to_manual_with_the_local_ports() {
        let v = linux_values::kde(&ProxySpec { http_port: 10809, socks_port: 10808 });
        let get = |k: &str| v.iter().find(|(a, _)| a == k).map(|x| x.1.clone()).unwrap();
        assert_eq!(get("ProxyType"), "1");
        assert_eq!(get("httpProxy"), "http://127.0.0.1 10809");
        assert_eq!(get("socksProxy"), "socks://127.0.0.1 10808");
    }

    use std::cell::RefCell;

    /// A proxy setting in memory: "user" until written, then "geek".
    struct Fake {
        now: RefCell<String>,
        fail_write: bool,
        fail_restore: bool,
        /// What `now` looked like when the journal was read during write.
        journal_at_write: RefCell<Option<Option<Snapshot>>>,
        journal: Option<std::path::PathBuf>,
    }

    fn snap(v: &str) -> Snapshot {
        Snapshot::Windows { values: vec![("ProxyServer".into(), Some(RegValue::Str(v.into())))] }
    }

    impl Fake {
        fn new(now: &str) -> Self {
            Fake { now: RefCell::new(now.into()), fail_write: false, fail_restore: false, journal_at_write: RefCell::new(None), journal: None }
        }
    }

    impl Backend for Fake {
        fn read(&self, _: &ProxySpec) -> Result<Snapshot, NetError> {
            Ok(snap(&self.now.borrow()))
        }
        fn write(&self, _: &ProxySpec, _: &Snapshot) -> Result<(), NetError> {
            *self.journal_at_write.borrow_mut() = Some(self.journal.as_ref().map(|p| ProxyJournal::new(p).load()).unwrap_or(None));
            // Half of the change lands, then it fails.
            *self.now.borrow_mut() = "geek".into();
            if self.fail_write {
                return Err(NetError::Failed("half-way".into()));
            }
            Ok(())
        }
        fn restore(&self, s: &Snapshot) -> Result<(), NetError> {
            if self.fail_restore {
                return Err(NetError::Failed("restore".into()));
            }
            let Snapshot::Windows { values } = s else { unreachable!() };
            let Some(RegValue::Str(v)) = &values[0].1 else { unreachable!() };
            *self.now.borrow_mut() = v.clone();
            Ok(())
        }
    }

    fn temp_journal(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("geek-netplat-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("proxy-snapshot.json")
    }

    const SPEC: ProxySpec = ProxySpec { http_port: 10809, socks_port: 10808 };

    #[test]
    fn the_journal_is_on_disk_before_anything_changes() {
        let path = temp_journal("before");
        let mut b = Fake::new("user");
        b.journal = Some(path.clone());
        let j = ProxyJournal::new(&path);
        assert_eq!(apply_with(&b, &SPEC, Some(&j)).unwrap(), snap("user"));
        assert_eq!(*b.journal_at_write.borrow(), Some(Some(snap("user"))));
        assert_eq!(j.load(), Some(snap("user")));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        assert!(!path.with_extension("tmp").exists());
    }

    #[test]
    fn a_change_that_fails_half_way_is_undone_and_forgotten() {
        let path = temp_journal("halfway");
        let mut b = Fake::new("user");
        b.fail_write = true;
        let j = ProxyJournal::new(&path);
        assert!(apply_with(&b, &SPEC, Some(&j)).is_err());
        assert_eq!(*b.now.borrow(), "user");
        assert_eq!(j.load(), None);
        // Without a journal too.
        let mut b = Fake::new("user");
        b.fail_write = true;
        assert!(apply_with(&b, &SPEC, None).is_err());
        assert_eq!(*b.now.borrow(), "user");
    }

    #[test]
    fn an_undo_that_fails_keeps_the_journal_for_the_next_start() {
        let path = temp_journal("undo");
        let mut b = Fake::new("user");
        b.fail_write = true;
        b.fail_restore = true;
        let j = ProxyJournal::new(&path);
        assert!(apply_with(&b, &SPEC, Some(&j)).is_err());
        assert_eq!(j.load(), Some(snap("user")));
    }

    #[test]
    fn the_first_snapshot_wins_over_geekvpns_own_settings() {
        // A crashed run left the user's settings saved and GeekVPN's live.
        let path = temp_journal("first");
        let j = ProxyJournal::new(&path);
        j.write(&snap("user")).unwrap();
        let b = Fake::new("geek");
        assert_eq!(apply_with(&b, &SPEC, Some(&j)).unwrap(), snap("user"));
        assert_eq!(j.load(), Some(snap("user")));
    }

    #[test]
    fn a_broken_journal_is_not_restored_and_is_replaced() {
        let path = temp_journal("broken");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"{half").unwrap();
        let j = ProxyJournal::new(&path);
        assert_eq!(j.load(), None);
        assert_eq!(j.restore().unwrap(), false);
        assert!(!path.exists());
    }

    #[test]
    fn snapshots_survive_the_disk() {
        let s = Snapshot::Windows { values: vec![("ProxyEnable".into(), Some(RegValue::Dword(0))), ("AutoConfigURL".into(), None)] };
        let back: Snapshot = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(s, back);
    }
}
