//! The socket loop and the rules of ownership:
//!
//! - The connection that started the tunnel owns it. When that connection
//!   closes (the app quit or crashed), the tunnel stops, since the core it
//!   feeds lived in the app and is gone too.
//! - The kill switch then stays only if it is strict; otherwise it is
//!   released, so a crashed app never leaves the user offline.
//! - If sing-box dies on its own, the owner hears `TunExited` and the kill
//!   switch stays: stopping traffic is the point of it.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use geek_ipc::{Envelope, ErrorCode, Event, Hello, HelperError, Incoming, KillSwitch, Outcome, Request, Status, PROTOCOL};
use serde_json::{json, Value};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, Mutex};

use crate::engine::{self, Running};
use crate::firewall::Firewall;
use crate::paths::{self, TUN_NAME};
use crate::state::{State, StateFile};

/// The longest request line taken from a client. A real `tunStart`, with
/// Smart's Iran lists, is about 50 KB; anything past this is not the app,
/// and reading it whole would let any local user grow the SYSTEM / root
/// service's memory without bound.
const MAX_LINE: usize = 8 * 1024 * 1024;

struct Shared {
    tun: Option<(u64, Running)>,
    /// The connection that last started a tunnel, even if sing-box has since
    /// died: its going away is what releases a non-strict kill switch.
    owner: Option<u64>,
    kill_switch: Option<KillSwitch>,
    firewall: Firewall,
    state: StateFile,
    dir: PathBuf,
    generation: u64,
    /// Each connection's outbox, for events.
    clients: HashMap<u64, mpsc::UnboundedSender<String>>,
}

impl Shared {
    fn persist(&self) {
        self.state.save(&State {
            kill_switch: self.kill_switch,
            engine_pid: self.tun.as_ref().and_then(|(_, r)| r.pid),
        });
    }

    async fn stop_tun(&mut self) {
        if let Some((_, running)) = self.tun.take() {
            running.stop().await;
        }
    }

    fn release_kill_switch(&mut self) -> Result<(), HelperError> {
        self.kill_switch = None;
        self.firewall.release().map_err(|e| HelperError::new(ErrorCode::Firewall, e))
    }

    async fn handle(&mut self, conn: u64, req: Request, exits: &mpsc::UnboundedSender<(u64, String)>) -> Result<Value, HelperError> {
        let out = match req {
            Request::Hello => json!(Hello { protocol: PROTOCOL, version: env!("CARGO_PKG_VERSION").into(), sing_box: engine::version() }),
            Request::Status => json!(Status { tun: self.tun.as_ref().map(|(_, r)| r.info.clone()), kill_switch: self.kill_switch }),
            Request::TunStart { spec, kill_switch } => {
                if !engine::safe_credential(&spec.upstream.username) || !engine::safe_credential(&spec.upstream.password) {
                    return Err(HelperError::new(ErrorCode::BadRequest, "upstream credentials must be plain tokens"));
                }
                let engine_bin = paths::engine_binary();
                // Any client of the pipe may send this, so only GeekVPN's own
                // core gets past the kill switch: not whatever path it names.
                let extra_apps: Vec<String> = spec.core_paths.iter().filter(|p| is_core_binary(p)).cloned().collect();
                // Firewall first: from here on nothing leaks, including while
                // the old tunnel goes down and the new one comes up.
                match kill_switch {
                    Some(ks) => {
                        let known = (!cfg!(target_os = "macos")).then_some(TUN_NAME);
                        self.firewall
                            .engage_with_apps(&ks, known, &engine_bin, &extra_apps)
                            .map_err(|e| HelperError::new(ErrorCode::Firewall, e))?;
                        self.kill_switch = Some(ks);
                    }
                    None if self.kill_switch.is_some() => self.release_kill_switch()?,
                    None => {}
                }
                self.persist();
                self.stop_tun().await;
                self.generation += 1;
                let running = engine::start(&spec, &self.dir, self.generation, exits.clone()).await?;
                if let Some(ks) = self.kill_switch {
                    // Now that the device exists, let its packets through
                    // where the rules name it (macOS's utunN, Windows' LUID).
                    self.firewall
                        .engage_with_apps(&ks, Some(&running.info.interface), &engine_bin, &extra_apps)
                        .map_err(|e| HelperError::new(ErrorCode::Firewall, e))?;
                }
                let info = running.info.clone();
                self.tun = Some((conn, running));
                self.owner = Some(conn);
                self.persist();
                json!(info)
            }
            Request::TunStop => {
                self.stop_tun().await;
                self.owner = None;
                let r = self.release_kill_switch();
                self.persist();
                r?;
                json!({})
            }
            Request::TunBypass { ips } => {
                let ips: Vec<String> = ips.into_iter().filter(|ip| ip.trim().parse::<std::net::IpAddr>().is_ok()).collect();
                match &self.tun {
                    Some((owner, running)) if *owner == conn => running.add_bypass(&ips),
                    _ => return Err(HelperError::new(ErrorCode::BadRequest, "no tunnel of yours is running")),
                }
                json!({})
            }
            Request::KillSwitchRelease => {
                let r = self.release_kill_switch();
                self.persist();
                r?;
                json!({})
            }
        };
        Ok(out)
    }

    /// A connection closed.
    async fn gone(&mut self, conn: u64) {
        self.clients.remove(&conn);
        if self.owner == Some(conn) {
            self.owner = None;
            self.stop_tun().await;
            if self.kill_switch.is_some_and(|k| !k.strict) {
                let _ = self.release_kill_switch();
            }
            self.persist();
        }
    }
}

/// Runs until `shutdown` resolves, then leaves the machine as the rules say.
pub async fn serve(shutdown: impl std::future::Future<Output = ()>) -> Result<(), String> {
    let dir = paths::state_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let state = StateFile::new(&dir);
    let previous = state.load();
    let mut firewall = Firewall::default();

    // Whatever a previous run left: its sing-box goes; its kill switch stays
    // only if strict (and is then put back, in case the system rebooted).
    if let Some(pid) = previous.engine_pid {
        engine::kill_stale(pid);
    }
    let kill_switch = match previous.kill_switch {
        Some(ks) if ks.strict => {
            firewall.engage(&ks, None, &paths::engine_binary()).map(|()| Some(ks)).unwrap_or_else(|e| {
                eprintln!("geekvpn-helper: re-engaging the strict kill switch failed: {e}");
                None
            })
        }
        _ => {
            let _ = firewall.release();
            None
        }
    };
    state.save(&State { kill_switch, engine_pid: None });

    let (exits_tx, mut exits_rx) = mpsc::unbounded_channel::<(u64, String)>();
    let shared = Arc::new(Mutex::new(Shared {
        tun: None,
        owner: None,
        kill_switch,
        firewall,
        state,
        dir,
        generation: 0,
        clients: HashMap::new(),
    }));

    // sing-box died on its own.
    {
        let shared = shared.clone();
        tokio::spawn(async move {
            while let Some((generation, detail)) = exits_rx.recv().await {
                let mut s = shared.lock().await;
                let Some(owner) = s.tun.as_ref().filter(|(_, r)| r.generation == generation).map(|(o, _)| *o) else { continue };
                s.tun = None;
                s.persist();
                eprintln!("geekvpn-helper: {detail}");
                if let Some(tx) = s.clients.get(&owner) {
                    let _ = tx.send(serde_json::to_string(&Event::TunExited { detail }).unwrap_or_default());
                }
            }
        });
    }

    let mut listener = geek_ipc::bind(geek_ipc::ENDPOINT).map_err(|e| format!("{}: {e}", geek_ipc::ENDPOINT))?;
    let mut next_conn = 0u64;
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            _ = &mut shutdown => break,
            accepted = listener.accept() => {
                let Ok(stream) = accepted else { continue };
                next_conn += 1;
                tokio::spawn(connection(next_conn, stream, shared.clone(), exits_tx.clone()));
            }
        }
    }

    let mut s = shared.lock().await;
    s.stop_tun().await;
    if s.kill_switch.is_some_and(|k| !k.strict) {
        let _ = s.release_kill_switch();
    }
    s.persist();
    #[cfg(unix)]
    let _ = std::fs::remove_file(geek_ipc::ENDPOINT);
    Ok(())
}

async fn connection(id: u64, stream: Box<dyn geek_ipc::Stream>, shared: Arc<Mutex<Shared>>, exits: mpsc::UnboundedSender<(u64, String)>) {
    let (read, mut write) = tokio::io::split(stream);
    let (tx, mut outbox) = mpsc::unbounded_channel::<String>();
    shared.lock().await.clients.insert(id, tx.clone());
    let writer = tokio::spawn(async move {
        while let Some(line) = outbox.recv().await {
            if write.write_all(line.as_bytes()).await.is_err() || write.write_all(b"\n").await.is_err() {
                break;
            }
            let _ = write.flush().await;
        }
    });

    let mut read = BufReader::new(read);
    while let Ok(Some(line)) = read_line_bounded(&mut read, MAX_LINE).await {
        let reply = match serde_json::from_str::<Envelope>(&line) {
            Ok(env) => {
                let outcome = match shared.lock().await.handle(id, env.request, &exits).await {
                    Ok(v) => Outcome::Ok(v),
                    Err(e) => Outcome::Error(e),
                };
                Incoming::Reply { id: env.id, outcome }
            }
            Err(e) => {
                // Id 0: the app's ids start at 1, so this fails no call but
                // is still logged on its side.
                Incoming::Reply { id: 0, outcome: Outcome::Error(HelperError::new(ErrorCode::BadRequest, e.to_string())) }
            }
        };
        let _ = tx.send(serde_json::to_string(&reply).unwrap_or_default());
    }
    shared.lock().await.gone(id).await;
    drop(tx);
    let _ = writer.await;
}

/// One `\n`-terminated line, without its ending, refusing (with an error,
/// which closes the connection) a line longer than `max` bytes before it is
/// held in memory. `Ok(None)` at the end of the stream; a last line without
/// `\n` is still returned, as `lines()` does.
async fn read_line_bounded<R: AsyncBufRead + Unpin>(r: &mut R, max: usize) -> std::io::Result<Option<String>> {
    let mut buf = Vec::new();
    loop {
        let available = r.fill_buf().await?;
        if available.is_empty() {
            if buf.is_empty() {
                return Ok(None);
            }
            break;
        }
        let (take, done) = match available.iter().position(|&b| b == b'\n') {
            Some(i) => (i + 1, true),
            None => (available.len(), false),
        };
        if buf.len() + take > max + 1 {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "request line too long"));
        }
        buf.extend_from_slice(&available[..take]);
        r.consume(take);
        if done {
            break;
        }
    }
    if buf.last() == Some(&b'\n') {
        buf.pop();
    }
    if buf.last() == Some(&b'\r') {
        buf.pop();
    }
    if buf.len() > max {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "request line too long"));
    }
    String::from_utf8(buf).map(Some).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

/// A path that names GeekVPN's bundled core (`geekcore`, `geekcore.exe`, or
/// the sidecar's `geekcore-<target>` name) and exists as a file.
fn is_core_binary(path: &str) -> bool {
    let p = std::path::Path::new(path);
    let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let stem = name.strip_suffix(".exe").unwrap_or(name);
    let named = stem == "geekcore" || stem.strip_prefix("geekcore-").is_some_and(|t| !t.is_empty() && t.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'));
    named && p.is_absolute() && p.is_file()
}

#[cfg(test)]
mod line_tests {
    use super::read_line_bounded;
    use tokio::io::{AsyncWriteExt, BufReader};

    #[tokio::test]
    async fn lines_are_read_one_by_one() {
        let mut r = BufReader::with_capacity(4, &b"{\"id\":1}\r\nsecond\nlast"[..]);
        assert_eq!(read_line_bounded(&mut r, 64).await.unwrap().as_deref(), Some("{\"id\":1}"));
        assert_eq!(read_line_bounded(&mut r, 64).await.unwrap().as_deref(), Some("second"));
        assert_eq!(read_line_bounded(&mut r, 64).await.unwrap().as_deref(), Some("last"));
        assert_eq!(read_line_bounded(&mut r, 64).await.unwrap(), None);
    }

    #[tokio::test]
    async fn a_line_of_exactly_the_limit_passes() {
        let data = format!("{}\n", "a".repeat(16));
        let mut r = BufReader::with_capacity(3, data.as_bytes());
        assert_eq!(read_line_bounded(&mut r, 16).await.unwrap().map(|l| l.len()), Some(16));
    }

    /// A client that never sends a newline is cut off after `max` bytes,
    /// not buffered until the service runs out of memory.
    #[tokio::test]
    async fn an_endless_line_is_refused_without_reading_it_all() {
        let (mut client, server) = tokio::io::duplex(1024);
        let writer = tokio::spawn(async move {
            let chunk = [b'x'; 1024];
            let mut sent = 0usize;
            // Far more than the limit; stops when the reader hangs up.
            while sent < 64 * 1024 * 1024 && client.write_all(&chunk).await.is_ok() {
                sent += chunk.len();
            }
            sent
        });
        let mut r = BufReader::new(server);
        let err = read_line_bounded(&mut r, 64 * 1024).await.unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
        drop(r);
        let sent = writer.await.unwrap();
        assert!(sent < 1024 * 1024, "the reader kept consuming: {sent} bytes");
    }
}

#[cfg(test)]
mod core_path_tests {
    #[test]
    fn only_the_core_is_exempt() {
        let dir = std::env::temp_dir().join(format!("gv-core-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let core = dir.join("geekcore");
        std::fs::write(&core, b"").unwrap();
        let other = dir.join("firefox");
        std::fs::write(&other, b"").unwrap();
        assert!(super::is_core_binary(core.to_str().unwrap()));
        assert!(!super::is_core_binary(other.to_str().unwrap()));
        assert!(!super::is_core_binary(dir.join("geekcore-missing").to_str().unwrap()));
        assert!(!super::is_core_binary("geekcore"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
