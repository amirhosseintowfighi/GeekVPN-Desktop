//! The connection: geekcore running a server's config, and either the
//! system proxy pointing at it or, in TUN mode, geekvpn-helper's sing-box
//! feeding it every program's traffic.
//!
//! State changes are emitted as `tunnel://state`; the UI never polls. The
//! system proxy's previous settings are written to disk before they are
//! changed, and put back at the next start if the app died connected. In
//! TUN mode the helper owns the device and the kill switch; if the app dies,
//! the helper sees the connection close and cleans up itself.

use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use geek_config::{client_config, LanShare, iran_rules, tun_upstream_config, AppRouting, CustomRule, LocalPorts, Route, RuleLists, Server, TunSpec, Tuning, Upstream};
use geek_core::{CoreError, CoreProcess};
use geek_ipc::{ErrorCode, Event, Hello, HelperClient, IpcError, KillSwitch, Request, TunInfo, PROTOCOL};
use geek_netplat::{apply_system_proxy_journaled, restore_system_proxy, ProxyJournal, ProxySpec, Snapshot};
use serde::Serialize;
use serde_json::json;
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::{Mutex, OnceCell};

use crate::history::End;
use crate::store::Mode;

pub const STATE_EVENT: &str = "tunnel://state";
pub const STATS_EVENT: &str = "tunnel://stats";

/// Probe for «متصل شد»: a connection only counts once traffic got through.
const PROBE_URL: &str = "https://www.gstatic.com/generate_204";

/// The probe, overridable in debug builds only (`GEEK_PROBE_URL`) so the
/// end-to-end run can use a local origin where the internet is walled off.
pub fn probe_url() -> String {
    #[cfg(debug_assertions)]
    if let Ok(u) = std::env::var("GEEK_PROBE_URL") {
        return u;
    }
    PROBE_URL.to_string()
}

/// How many servers a connect probes at once.
const RACE_MAX: usize = 8;
/// Slow but working servers on filtered networks answer well inside this;
/// a dead one never does.
const RACE_TIMEOUT_MS: i64 = 7000;
/// Live checks while connected, and how often the network is looked at.
const HEALTH_EVERY: Duration = Duration::from_secs(30);
const NET_EVERY: Duration = Duration::from_secs(3);
/// One live check through the running connection.
const VERIFY_TIMEOUT_MS: i64 = 7000;

/// A server a connect may use, with the clean address it uses on this
/// network and, when it passed a real test a few minutes ago, that delay.
#[derive(Debug, Clone)]
pub struct Candidate {
    pub server: Server,
    pub over: Option<String>,
    pub fresh_ms: Option<i64>,
}

/// Holds list tests back for as long as it lives.
struct TestHold(Arc<CoreProcess>);

impl TestHold {
    async fn on(core: Arc<CoreProcess>) -> Self {
        let _ = core.call("test.hold", json!({ "on": true }), Duration::from_secs(2)).await;
        Self(core)
    }
}

impl Drop for TestHold {
    fn drop(&mut self) {
        let core = self.0.clone();
        tauri::async_runtime::spawn(async move {
            let _ = core.call("test.hold", json!({ "on": false }), Duration::from_secs(2)).await;
        });
    }
}

/// A live check through the running core. A fresh core's first TLS or
/// REALITY handshake sometimes fails while it warms up, so a quick miss is
/// tried again (three times at most); a timeout is not, since waiting again
/// rarely helps.
pub async fn verify_retry(core: &CoreProcess) -> Result<i64, String> {
    let mut last = String::new();
    for attempt in 0..3u64 {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_millis(300 * attempt)).await;
        }
        let started = Instant::now();
        match core.call("core.delay", json!({ "url": probe_url(), "timeoutMs": VERIFY_TIMEOUT_MS }), Duration::from_millis(VERIFY_TIMEOUT_MS as u64 + 3000)).await {
            Ok(v) => return Ok(v["ms"].as_i64().unwrap_or(0)),
            Err(e) => {
                last = match e {
                    CoreError::Refused(r) => {
                        eprintln!("geekvpn: live check failed: {r}");
                        "سرور جواب نداد.".into()
                    }
                    other => core_message(&other),
                };
                if started.elapsed().as_millis() as i64 >= VERIFY_TIMEOUT_MS * 9 / 10 {
                    break;
                }
            }
        }
    }
    Err(last)
}

/// The config a delay test or a race probes: the server's outbound alone,
/// with the customer's fragment and mux, and when our own Windows TUN is up
/// tied to the real network card so the test does not run through itself.
pub fn probe_config(server: &Server, over: Option<&str>, tuning: &Tuning, bind: Option<&str>) -> serde_json::Value {
    let mut c = geek_config::delay_config(server, over);
    tuning.apply(&mut c);
    if let Some(iface) = bind.filter(|i| !i.trim().is_empty()) {
        for o in c["outbounds"].as_array_mut().into_iter().flatten() {
            if !o["streamSettings"].is_object() {
                o["streamSettings"] = json!({});
            }
            if !o["streamSettings"]["sockopt"].is_object() {
                o["streamSettings"]["sockopt"] = json!({});
            }
            o["streamSettings"]["sockopt"]["interface"] = json!(iface);
        }
    }
    c
}

/// Everything a connect needs besides the servers.
#[derive(Debug, Clone)]
pub struct ConnectOptions {
    pub route: Route,
    pub mode: Mode,
    /// TUN mode only.
    pub kill_switch: Option<KillSwitch>,
    pub apps: AppRouting,
    pub rules: Vec<CustomRule>,
    /// «تنظیمات پیشرفته»: fragment, mux, DNS, IPv6.
    pub tuning: Tuning,
    /// «اشتراک در شبکه‌ی محلی».
    pub lan: LanShare,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase", tag = "status")]
pub enum TunnelState {
    Off,
    Connecting { server_id: String, attempt: u32, of: u32, stage: Stage },
    On {
        server_id: String,
        server_name: String,
        since_ms: u64,
        mode: Mode,
        /// The route the connection runs with (the tray and the panel change
        /// it in place).
        route: Route,
        /// The local proxy ports (system-proxy mode; 0 in TUN mode).
        http_port: u16,
        socks_port: u16,
        delay_ms: i64,
        kill_switch: bool,
        /// Set when the system proxy could not be changed on this desktop.
        note: Option<String>,
    },
    Failed {
        message: String,
        /// The kill switch still blocks the internet: the UI says so, and
        /// «قطع» is what opens it.
        blocking: bool,
    },
}

/// What a connect is doing, for Home's progress (smart connect's stages).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Stage {
    /// A short clean-IP scan: this network has no fresh results.
    FindingIp,
    /// The real-delay test over the servers (and clean addresses).
    Testing,
    Connecting,
}

/// The running connection, for failover to swap its server in place: the
/// same local ports (or TUN upstream), so the system proxy and sing-box
/// never notice.
#[derive(Clone)]
struct Live {
    /// The server in use and the clean address it runs over.
    server: Server,
    over: Option<String>,
    mode: Mode,
    route: Route,
    rules: Vec<CustomRule>,
    tuning: Tuning,
    ports: LocalPorts,
    upstream: Upstream,
    config: serde_json::Value,
    /// Windows TUN: the real network card, for the core's direct outbound.
    iface: Option<String>,
    /// The LAN share as it runs (`None`: off, or its port was taken).
    lan: Option<LanShare>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Stats {
    down_bps: f64,
    up_bps: f64,
    down_total: i64,
    up_total: i64,
}

pub struct Tunnel {
    binary: PathBuf,
    geo: PathBuf,
    snapshot_file: PathBuf,
    core: Mutex<Option<Arc<CoreProcess>>>,
    pub state: Mutex<TunnelState>,
    proxy: Mutex<Option<Snapshot>>,
    helper: Mutex<Option<Arc<HelperClient>>>,
    /// The running TUN (for the Connections page), and whether its kill
    /// switch is strict (a clean quit then leaves it to the helper).
    pub tun: Mutex<Option<(TunInfo, bool)>>,
    iran: OnceCell<RuleLists>,
    /// Bytes up and down of the running connection, for the summary after it.
    totals: std::sync::Mutex<(i64, i64)>,
    live: Mutex<Option<Live>>,
    /// «مصرف روزانه» of this computer.
    pub usage: crate::usage::Usage,
    /// The last failure and when (ms), for «گزارش مشکل».
    pub last_failure: std::sync::Mutex<Option<(String, u64)>>,
    /// «تاریخچه‌ی اتصال».
    pub history: crate::history::History,
    /// Why the next `Off` happens; back to «دستی» once booked.
    end: std::sync::Mutex<End>,
    /// Servers' names, looked up past poisoned answers (see endpoint.rs).
    pub endpoints: crate::endpoint::Endpoints,
}

impl Tunnel {
    pub fn new(binary: PathBuf, geo: PathBuf, snapshot_file: PathBuf, usage_file: PathBuf, history_file: PathBuf) -> Self {
        Self {
            binary,
            geo,
            snapshot_file,
            core: Mutex::new(None),
            state: Mutex::new(TunnelState::Off),
            proxy: Mutex::new(None),
            helper: Mutex::new(None),
            tun: Mutex::new(None),
            iran: OnceCell::new(),
            totals: std::sync::Mutex::new((0, 0)),
            live: Mutex::new(None),
            usage: crate::usage::Usage::load(usage_file),
            last_failure: std::sync::Mutex::new(None),
            history: crate::history::History::load(history_file),
            end: std::sync::Mutex::new(End::Manual),
            endpoints: crate::endpoint::Endpoints::default(),
        }
    }

    /// At start-up: if the last run died with the system proxy set, put the
    /// user's own settings back.
    pub fn recover(&self) {
        // The journal stays until the restore works: a failure now is tried
        // again at the next start instead of leaving the proxy pointed at a
        // port nothing listens on.
        match self.journal().restore() {
            Ok(true) => eprintln!("geekvpn: put back the system proxy an earlier run left changed"),
            Ok(false) => {}
            Err(e) => eprintln!("geekvpn: restoring the system proxy an earlier run left failed: {e}"),
        }
    }

    /// The running core, started on first use. A dead one is replaced.
    pub async fn core(&self) -> Result<Arc<CoreProcess>, String> {
        let mut slot = self.core.lock().await;
        if let Some(c) = slot.as_ref().filter(|c| c.is_alive()) {
            return Ok(c.clone());
        }
        let c = Arc::new(CoreProcess::spawn(&self.binary, &self.geo).map_err(|e| core_message(&e))?);
        *slot = Some(c.clone());
        Ok(c)
    }

    /// The helper, connected on first use, with a matching protocol.
    pub async fn helper(&self) -> Result<(Arc<HelperClient>, Hello), IpcError> {
        let mut slot = self.helper.lock().await;
        if let Some(h) = slot.as_ref().filter(|h| h.is_alive()) {
            let hello = h.call(Request::Hello, Duration::from_secs(5)).await?;
            return Ok((h.clone(), hello));
        }
        let h = Arc::new(HelperClient::connect(geek_ipc::ENDPOINT).await?);
        let hello: Hello = h.call(Request::Hello, Duration::from_secs(5)).await?;
        *slot = Some(h.clone());
        Ok((h, hello))
    }

    async fn set(&self, app: &AppHandle, s: TunnelState) {
        let before = std::mem::replace(&mut *self.state.lock().await, s.clone());
        let totals = *self.totals.lock().unwrap();
        if matches!(s, TunnelState::Connecting { .. }) {
            *self.totals.lock().unwrap() = (0, 0);
        }
        crate::desktop::on_state(app, &before, &s, totals);
        self.book(Some(app), &before, &s, totals);
        let _ = app.emit(STATE_EVENT, s);
    }

    /// A connection ended (to Off, a failure, a new connect, or quitting):
    /// booked in «تاریخچه‌ی اتصال».
    fn book(&self, app: Option<&AppHandle>, before: &TunnelState, now: &TunnelState, totals: (i64, i64)) {
        let TunnelState::On { server_name, since_ms, mode, route, .. } = before else { return };
        if matches!(now, TunnelState::On { .. }) {
            return;
        }
        let why = std::mem::take(&mut *self.end.lock().unwrap_or_else(|e| e.into_inner()));
        let (end, message) = match now {
            TunnelState::Failed { message, .. } => (End::Failed, Some(message.clone())),
            _ => (why, None),
        };
        self.history.push(
            app,
            crate::history::Entry { server_name: server_name.clone(), started_ms: *since_ms, ended_ms: now_ms(), up: totals.0, down: totals.1, mode: *mode, route: *route, end, message },
        );
    }

    pub(crate) async fn fail(&self, app: &AppHandle, message: String, blocking: bool) -> String {
        *self.last_failure.lock().unwrap() = Some((message.clone(), now_ms()));
        self.set(app, TunnelState::Failed { message: message.clone(), blocking }).await;
        message
    }

    /// Smart connect's stages before a server is tried.
    pub async fn stage(&self, app: &AppHandle, stage: Stage) {
        self.set(app, TunnelState::Connecting { server_id: String::new(), attempt: 0, of: 0, stage }).await;
    }

    /// Connects to the best of `candidates` (in order of preference).
    ///
    /// Fast paths, fastest first:
    /// 1. The first candidate passed a real test a few minutes ago: it goes
    ///    live at once and is checked right after; if the check fails the
    ///    connection moves to another candidate (`verify_fresh`).
    /// 2. Otherwise the leading candidates are raced: each is probed in its
    ///    own in-process instance at the same time, the first to answer
    ///    wins, and a dead server costs nothing but its slot.
    ///
    /// List tests are held back while this runs, so they never compete
    /// with the connect for the network.
    pub async fn connect(self: &Arc<Self>, app: &AppHandle, mut candidates: Vec<Candidate>, opts: ConnectOptions) -> Result<(), String> {
        if candidates.is_empty() {
            return Err(self.fail(app, "سروری برای اتصال نیست. اول یک سرویس یا لینک اضافه کن.".into(), false).await);
        }
        let pool = candidates.len().min(RACE_MAX);
        self.pin(&mut candidates[..pool]).await;
        // Switching modes: the other mode's pieces go first.
        match opts.mode {
            Mode::Proxy => self.stop_tun(false).await,
            Mode::Tun => self.release_system_proxy().await,
        }
        let core = match self.core().await {
            Ok(c) => c,
            Err(e) => return Err(self.fail(app, e, false).await),
        };
        let _hold = TestHold::on(core.clone()).await;
        // TUN mode needs the helper; better to say so before trying servers.
        let helper = match opts.mode {
            Mode::Proxy => None,
            Mode::Tun => match self.helper().await {
                Ok((h, hello)) if hello.protocol == PROTOCOL => Some(h),
                Ok(_) => return Err(self.fail(app, HELPER_OUTDATED.into(), false).await),
                Err(e) => return Err(self.fail(app, helper_message(&e), false).await),
            },
        };
        // Windows TUN: found before the TUN takes the default route.
        let iface = if opts.mode == Mode::Tun { physical_interface().await } else { None };
        // The LAN share is a side door: a taken port leaves it off, not the VPN.
        let lan = {
            let ours = self.live.lock().await.as_ref().and_then(|l| l.lan.as_ref().map(|x| x.port));
            (opts.lan.on && opts.lan.valid() && (ours == Some(opts.lan.port) || port_free(opts.lan.port))).then(|| opts.lan.clone())
        };
        let first = &candidates[0];
        self.set(app, TunnelState::Connecting { server_id: first.server.id.clone(), attempt: 1, of: 1, stage: Stage::Connecting }).await;

        let (chosen, delay, unverified) = match first.fresh_ms {
            Some(ms) => (0, ms, true),
            None => {
                let pool = &candidates[..candidates.len().min(RACE_MAX)];
                match self.race(&core, pool, &opts.tuning, None).await {
                    Ok((i, ms)) => (i, ms, false),
                    Err(e) => {
                        let msg = if pool.len() > 1 {
                            format!("با {} سرور هم‌زمان امتحان شد و هیچ‌کدام جواب نداد. {e}", pool.len())
                        } else {
                            format!("اتصال برقرار نشد. {e}")
                        };
                        let msg = crate::diagnose::explain(msg).await;
                        return Err(self.fail(app, msg, false).await);
                    }
                }
            }
        };
        let pick = &candidates[chosen];
        if chosen != 0 {
            self.set(app, TunnelState::Connecting { server_id: pick.server.id.clone(), attempt: 1, of: 1, stage: Stage::Connecting }).await;
        }
        let since = self.bring_up(app, &core, helper, iface, lan, &opts, pick, delay).await?;
        if unverified {
            let me = self.clone();
            let app = app.clone();
            tauri::async_runtime::spawn(async move { me.verify_fresh(app, candidates, opts.tuning, since).await });
        }
        Ok(())
    }

    /// Probes `pool` at once in separate instances (the running connection,
    /// if any, is untouched); the index and delay of the first to answer.
    async fn race(&self, core: &CoreProcess, pool: &[Candidate], tuning: &Tuning, bind: Option<&str>) -> Result<(usize, i64), String> {
        let items: Vec<_> = pool
            .iter()
            .enumerate()
            .map(|(i, c)| json!({ "id": i.to_string(), "config": probe_config(&c.server, c.over.as_deref(), tuning, bind) }))
            .collect();
        let r = core
            .call("test.race", json!({ "items": items, "url": probe_url(), "timeoutMs": RACE_TIMEOUT_MS }), Duration::from_millis(RACE_TIMEOUT_MS as u64 + 8000))
            .await
            .map_err(|e| core_message(&e))?;
        let ms = r["ms"].as_i64().unwrap_or(-1);
        match r["id"].as_str().and_then(|i| i.parse::<usize>().ok()) {
            Some(i) if ms >= 0 && i < pool.len() => Ok((i, ms)),
            _ => {
                let why = r["error"].as_str().unwrap_or("");
                eprintln!("geekvpn: no server answered the race: {why}");
                Err(if why.contains("timeout") { "سرور در زمان مناسب جواب نداد؛ احتمالاً روی این شبکه مسدود است.".into() } else { "سرور جواب نداد.".into() })
            }
        }
    }

    /// Starts `pick`'s full config and points the system (proxy or TUN) at
    /// it. The connection's start time, for the checks that follow it.
    #[allow(clippy::too_many_arguments)]
    async fn bring_up(
        self: &Arc<Self>,
        app: &AppHandle,
        core: &Arc<CoreProcess>,
        helper: Option<Arc<HelperClient>>,
        iface: Option<String>,
        lan: Option<LanShare>,
        opts: &ConnectOptions,
        pick: &Candidate,
        delay: i64,
    ) -> Result<u64, String> {
        let (server, over) = (&pick.server, pick.over.as_deref());
        let upstream = Upstream { port: free_port(), username: token(), password: token() };
        let ports = local_ports();
        let mut config = match opts.mode {
            Mode::Proxy => proxy_config(server, over, opts.route, &opts.rules, ports, &opts.tuning),
            Mode::Tun => tun_core_config(server, over, &upstream, opts.route, &opts.rules, &opts.tuning, iface.as_deref()),
        };
        if let Some(l) = &lan {
            l.apply(&mut config);
        }
        if let Err(e) = core.call("core.start", json!({ "config": config }), Duration::from_secs(15)).await {
            return Err(self.fail(app, core_message(&e), false).await);
        }
        let brought_up = match &helper {
            // An unsupported desktop says so; otherwise, ports other than the
            // usual ones are worth a line (other apps may be set to 10808).
            None => self.point_system_proxy(&config).await.map(|note| (note.or_else(|| ports_note(ports)), false)),
            Some(h) => self.tun_up(h, &upstream, opts, server, over).await.map(|()| (None, opts.kill_switch.is_some())),
        };
        let (note, kill_switch) = match brought_up {
            Ok(x) => x,
            Err(e) => {
                let _ = core.call("core.stop", json!({}), Duration::from_secs(5)).await;
                // A tunnel that never came up protects nothing: the kill
                // switch goes too, so retrying (or fetching a subscription)
                // works.
                if let Some(h) = &helper {
                    let _ = h.call::<serde_json::Value>(Request::TunStop, Duration::from_secs(10)).await;
                }
                return Err(self.fail(app, e, false).await);
            }
        };
        let since_ms = now_ms();
        *self.live.lock().await = Some(Live { server: server.clone(), over: over.map(str::to_string), mode: opts.mode, route: opts.route, rules: opts.rules.clone(), tuning: opts.tuning.clone(), ports, upstream, config: config.clone(), iface, lan });
        let port = |name: &str| config["inbounds"].as_array().into_iter().flatten().find(|i| i["tag"] == name).and_then(|i| i["port"].as_u64());
        self.set(
            app,
            TunnelState::On {
                server_id: server.id.clone(),
                server_name: server.name.clone(),
                since_ms,
                mode: opts.mode,
                route: opts.route,
                http_port: if helper.is_none() { port("http").unwrap_or(0) as u16 } else { 0 },
                socks_port: if helper.is_none() { port("socks").unwrap_or(0) as u16 } else { 0 },
                delay_ms: delay,
                kill_switch,
                note,
            },
        )
        .await;
        self.clone().watch(app.clone(), core.clone(), helper, kill_switch);
        self.clone().monitor(app.clone(), core.clone(), since_ms);
        Ok(since_ms)
    }

    /// After an instant start on a recent test result: the live check that
    /// was skipped. A pass refreshes the delay; a miss moves the connection
    /// to whichever other candidate answers (make-before-break), or ends it.
    async fn verify_fresh(self: Arc<Self>, app: AppHandle, candidates: Vec<Candidate>, tuning: Tuning, since: u64) {
        let Ok(core) = self.core().await else { return };
        let checked = verify_retry(&core).await;
        if self.since().await != Some(since) {
            return;
        }
        match checked {
            Ok(ms) => self.set_delay(&app, ms).await,
            Err(e) => {
                let first = &candidates[0];
                eprintln!("geekvpn: {} passed its last test but not the live check: {e}", first.server.name);
                let rest: Vec<Candidate> = candidates.iter().skip(1).take(RACE_MAX).cloned().collect();
                let bind = self.test_interface().await;
                if let Ok((i, _)) = self.race(&core, &rest, &tuning, bind.as_deref()).await {
                    if self.since().await == Some(since) && self.switch(&app, &rest[i].server, rest[i].over.as_deref()).await.is_ok() {
                        crate::desktop::notify(&app, "سرور عوض شد", &format!("{} جواب نداد؛ به {} وصل شدی.", crate::desktop::plain(&first.server.name), crate::desktop::plain(&rest[i].server.name)));
                        return;
                    }
                }
                if self.since().await != Some(since) {
                    return;
                }
                self.release_system_proxy().await;
                self.stop_tun(false).await;
                self.live.lock().await.take();
                let _ = core.call("core.stop", json!({}), Duration::from_secs(5)).await;
                let msg = crate::diagnose::explain(format!("{} جواب نداد. {e}", first.server.name)).await;
                self.fail(&app, msg, false).await;
            }
        }
    }

    async fn set_delay(&self, app: &AppHandle, ms: i64) {
        let mut state = self.state.lock().await;
        if let TunnelState::On { delay_ms, .. } = &mut *state {
            *delay_ms = ms;
            let s = state.clone();
            drop(state);
            let _ = app.emit(STATE_EVENT, s);
        }
    }

    /// Failover: races `pool` (best first) and moves the running connection
    /// to the first that answers. The current connection carries traffic
    /// until then and stays if none does.
    pub async fn switch_best(&self, app: &AppHandle, pool: &[Candidate]) -> Result<Server, String> {
        if pool.is_empty() {
            return Err("no other server".into());
        }
        let core = self.core().await?;
        let tuning = self.live.lock().await.as_ref().map(|l| l.tuning.clone()).ok_or("not connected")?;
        let bind = self.test_interface().await;
        let mut pool = pool[..pool.len().min(RACE_MAX)].to_vec();
        self.pin(&mut pool).await;
        let pool = &pool[..];
        let (i, _) = self.race(&core, pool, &tuning, bind.as_deref()).await?;
        self.switch(app, &pool[i].server, pool[i].over.as_deref()).await?;
        Ok(pool[i].server.clone())
    }

    /// Candidates without a clean IP of their own dial their name's public
    /// address (looked up past poisoned answers); SNI and Host keep the
    /// name. A name with no usable answer is left to the core.
    pub async fn pin(&self, candidates: &mut [Candidate]) {
        let pinned = self.endpoints.pin(candidates.iter().filter(|c| c.over.is_none()).map(|c| c.server.address.as_str())).await;
        for c in candidates.iter_mut().filter(|c| c.over.is_none()) {
            c.over = pinned.get(&c.server.address).cloned();
        }
    }

    /// The running connection's local HTTP proxy, for downloads that should
    /// also try the tunnel (system-proxy mode; in TUN mode everything goes
    /// through it anyway).
    pub async fn local_proxies(&self) -> Vec<String> {
        match &*self.state.lock().await {
            TunnelState::On { http_port, .. } if *http_port > 0 => vec![format!("http://127.0.0.1:{http_port}")],
            _ => Vec::new(),
        }
    }

    /// The real network card tests must leave through while our own Windows
    /// TUN holds the default route; elsewhere sing-box already lets the
    /// core's own traffic around the TUN.
    pub async fn test_interface(&self) -> Option<String> {
        self.live.lock().await.as_ref().filter(|l| l.mode == Mode::Tun).and_then(|l| l.iface.clone())
    }

    /// Hands the helper the TUN spec for this connection.
    /// `server` + `over` give the actual IP the engine will dial, so the
    /// helper can add a bypass route for it (Windows hev has no per-process
    /// routing: without this its own TCP loops through the TUN and the link
    /// goes dead — the "internet cuts on TUN" bug).
    async fn tun_up(
        &self,
        helper: &HelperClient,
        upstream: &Upstream,
        opts: &ConnectOptions,
        server: &Server,
        over: Option<&str>,
    ) -> Result<(), String> {
        let direct = if opts.route == Route::Smart { self.iran().await? } else { RuleLists::default() };
        let core_path = self.binary.canonicalize().unwrap_or_else(|_| self.binary.clone());
        let bypass = Self::tun_bypass(server, over).await;
        let spec = TunSpec {
            upstream: upstream.clone(),
            route: opts.route,
            direct,
            apps: opts.apps.clone(),
            core_paths: vec![core_path.to_string_lossy().into_owned()],
            rules: opts.rules.clone(),
            bypass,
            dns: opts.tuning.dns.clone(),
            block_ipv6: opts.tuning.block_ipv6,
            sites: self.sites(&opts.rules).await,
        };
        let info: TunInfo = helper
            .call(Request::TunStart { spec: Box::new(spec), kill_switch: opts.kill_switch }, Duration::from_secs(30))
            .await
            .map_err(|e| helper_message(&e))?;
        *self.tun.lock().await = Some((info, opts.kill_switch.is_some_and(|k| k.strict)));
        Ok(())
    }

    async fn tun_bypass(server: &Server, over: Option<&str>) -> Vec<String> {
        // `over` is the clean-IP chosen by the scanner (numeric). Prefer it.
        if let Some(ip) = over {
            let s = ip.trim();
            if s.parse::<std::net::IpAddr>().is_ok() {
                return vec![s.to_string()];
            }
        }
        let addr = server.address.trim();
        if addr.is_empty() { return vec![]; }
        if addr.parse::<std::net::IpAddr>().is_ok() {
            return vec![addr.to_string()];
        }
        // Domain (CDN-fronted WS/XHTTP etc.): hev's default routes (0.0.0.0/1)
        // would otherwise send geekcore's own TCP to this domain back through
        // the TUN, looping forever and cutting the internet. WFP App bypass
        // does NOT change routing, so we must add a concrete /32 via the real
        // gateway. Resolve the domain now (before TUN is up) and return those IPs.
        let host = addr.trim_matches(|c| c == '[' || c == ']');
        let port = server.port;
        // tokio DNS; 3s cap so a bad DNS doesn't stall connect.
        let addrs = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            tokio::net::lookup_host((host, port)),
        )
        .await;
        if let Ok(Ok(iter)) = addrs {
            let mut out: Vec<String> = iter.map(|sa| sa.ip().to_string()).collect();
            out.sort_unstable();
            out.dedup();
            if !out.is_empty() {
                // Prefer IPv4 first (most servers are v4); keep both.
                return out;
            }
        }
        // Fallback: could not resolve — let WFP App filter carry it, but log
        // so the helper's `add_bypass` warning is visible.
        eprintln!("geekvpn: tun_bypass could not resolve {host}, no bypass route");
        vec![]
    }

    /// Iran's lists from the shipped geo files, read once.
    async fn iran(&self) -> Result<RuleLists, String> {
        let geo = self.geo.clone();
        self.iran
            .get_or_try_init(|| async move {
                tokio::task::spawn_blocking(move || {
                    let ip = std::fs::read(geo.join("geoip.dat")).map_err(|e| e.to_string())?;
                    let site = std::fs::read(geo.join("geosite.dat")).map_err(|e| e.to_string())?;
                    iran_rules(&ip, &site).map_err(|e| e.to_string())
                })
                .await
                .map_err(|e| e.to_string())?
            })
            .await
            .cloned()
            .map_err(|e: String| format!("فهرست سایت‌های ایران خوانده نشد؛ برنامه را دوباره نصب کن. ({e})"))
    }

    /// The `geosite:` lists the customer's rules name, read from the
    /// shipped file for sing-box. A name the file lacks is left out (and
    /// its rule with it).
    async fn sites(&self, rules: &[geek_config::CustomRule]) -> std::collections::BTreeMap<String, RuleLists> {
        let names: Vec<String> = rules.iter().filter_map(|r| r.value.strip_prefix("geosite:").map(str::to_string)).collect();
        if names.is_empty() {
            return Default::default();
        }
        let geo = self.geo.clone();
        tokio::task::spawn_blocking(move || {
            let Ok(file) = std::fs::read(geo.join("geosite.dat")) else { return Default::default() };
            names
                .into_iter()
                .filter_map(|n| match geek_config::site_rules(&file, &n) {
                    Ok(l) => Some((n, l)),
                    Err(e) => {
                        eprintln!("geekvpn: geosite rule skipped: {e}");
                        None
                    }
                })
                .collect()
        })
        .await
        .unwrap_or_default()
    }

    /// Ok(Some(note)) when this desktop has no proxy setting to change: the
    /// tunnel still runs, and the note says which port to use by hand.
    async fn point_system_proxy(&self, config: &serde_json::Value) -> Result<Option<String>, String> {
        let port = |name: &str| {
            config["inbounds"].as_array().into_iter().flatten().find(|i| i["tag"] == name).and_then(|i| i["port"].as_u64()).unwrap_or(0) as u16
        };
        let spec = ProxySpec { http_port: port("http"), socks_port: port("socks") };
        let mut slot = self.proxy.lock().await;
        let journal = self.journal();
        // Reconnecting: put the user's settings back first. If that fails the
        // journal keeps them, and the apply below keeps the journal.
        if let Some(prev) = slot.as_ref() {
            match restore_system_proxy(prev) {
                Ok(()) => journal.clear(),
                Err(e) => eprintln!("geekvpn: restore_system_proxy (reconnect) failed: {e}"),
            }
        }
        // The user's settings are on disk before anything changes.
        let snap = match apply_system_proxy_journaled(&spec, &journal) {
            Ok(s) => s,
            Err(geek_netplat::NetError::Unsupported) => {
                return Ok(Some(format!(
                    "این محیط دسکتاپ پروکسی سیستمی ندارد؛ برنامه‌ها را روی 127.0.0.1:{} (HTTP) یا {} (SOCKS) تنظیم کن، یا به حالت TUN برو.",
                    spec.http_port, spec.socks_port
                )))
            }
            Err(e) => return Err(e.user_message()),
        };
        *slot = Some(snap);
        Ok(None)
    }

    async fn release_system_proxy(&self) {
        let Some(snap) = self.proxy.lock().await.take() else { return };
        match restore_system_proxy(&snap) {
            Ok(()) => self.journal().clear(),
            // Kept on disk: the next start tries again.
            Err(e) => eprintln!("geekvpn: restore_system_proxy failed: {e}"),
        }
    }

    fn journal(&self) -> ProxyJournal {
        ProxyJournal::new(&self.snapshot_file)
    }

    /// Stops the TUN and releases the kill switch. With `leave_strict`, a
    /// strict kill switch is left to the helper instead (quitting the app).
    async fn stop_tun(&self, leave_strict: bool) {
        let strict = self.tun.lock().await.take().is_some_and(|(_, strict)| strict);
        let helper = self.helper.lock().await.clone();
        let Some(h) = helper.filter(|h| h.is_alive()) else { return };
        if leave_strict && strict {
            // Closing our connection stops the tunnel; the helper keeps a
            // strict kill switch engaged.
            self.helper.lock().await.take();
            return;
        }
        if let Err(e) = h.call::<serde_json::Value>(Request::TunStop, Duration::from_secs(10)).await {
            eprintln!("geekvpn: TunStop failed: {e}");
        }
    }

    /// The LAN share as the running connection has it.
    pub async fn lan_running(&self) -> Option<LanShare> {
        self.live.lock().await.as_ref().and_then(|l| l.lan.clone())
    }

    pub async fn disconnect(&self, app: &AppHandle) {
        self.disconnect_for(app, End::Manual).await;
    }

    /// The same, booked in «تاریخچه‌ی اتصال» with `why`.
    pub async fn disconnect_for(&self, app: &AppHandle, why: End) {
        // Only a running connection has an end to book.
        if matches!(*self.state.lock().await, TunnelState::On { .. }) {
            *self.end.lock().unwrap_or_else(|e| e.into_inner()) = why;
        }
        let was_live = self.live.lock().await.take().is_some();
        self.release_system_proxy().await;
        self.stop_tun(false).await;
        if let Some(core) = self.core.lock().await.as_ref() {
            // The last second's bytes, before the counters go with the engine.
            if was_live {
                if let Ok(t) = core.call("core.traffic", json!({}), Duration::from_secs(2)).await {
                    self.usage.sample(t["up"].as_i64().unwrap_or(0) + t["down"].as_i64().unwrap_or(0));
                }
            }
            let _ = core.call("core.stop", json!({}), Duration::from_secs(5)).await;
        }
        self.usage.flush();
        self.set(app, TunnelState::Off).await;
    }

    /// While connected: live speed once a second, and a crash of the core,
    /// of sing-box or of the helper turned into a plain message instead of
    /// a silent dead tunnel.
    fn watch(self: Arc<Self>, app: AppHandle, core: Arc<CoreProcess>, helper: Option<Arc<HelperClient>>, kill_switch: bool) {
        let mut events = core.events();
        let mut helper_events = helper.as_ref().map(|h| h.events());
        self.usage.begin();
        tauri::async_runtime::spawn(async move {
            let mut last: Option<(Instant, i64, i64)> = None;
            // The engine restarts for a failover or a route change and its
            // counters start over: what they had counted is carried here,
            // so the connection's totals keep growing.
            let (mut carried, mut raw) = ((0i64, 0i64), (0i64, 0i64));
            let mut tick = tokio::time::interval(Duration::from_secs(1));
            loop {
                let helper_event = async {
                    match helper_events.as_mut() {
                        // A lagged receiver missed events, it was not left:
                        // only a closed channel means the helper is gone.
                        Some(rx) => loop {
                            match rx.recv().await {
                                Ok(e) => break Some(e),
                                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                                Err(tokio::sync::broadcast::error::RecvError::Closed) => break None,
                            }
                        },
                        None => std::future::pending().await,
                    }
                };
                tokio::select! {
                    ev = events.recv() => {
                        if matches!(ev, Ok(ref e) if e.event == "core.exited") {
                            let tail = core.log_tail();
                            let reason = tail.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").to_string();
                            self.release_system_proxy().await;
                            let message = if kill_switch {
                                // sing-box now feeds a dead core: nothing
                                // leaves, which is what the kill switch is for.
                                format!("هسته‌ی اتصال بسته شد. Kill Switch اینترنت را بسته نگه داشته تا دوباره وصل شوی یا «قطع» را بزنی. {reason}")
                            } else {
                                self.stop_tun(false).await;
                                format!("هسته‌ی اتصال بسته شد و اتصال قطع شد. تنظیمات شبکه به حالت قبل برگشت. {reason}")
                            };
                            self.usage.flush();
                            self.live.lock().await.take();
                            self.fail(&app, message, kill_switch).await;
                            return;
                        }
                    }
                    ev = helper_event => {
                        // sing-box died: the helper keeps the kill switch.
                        // The helper itself went away: with it, its firewall
                        // (Linux's nftables table is re-checked at its restart).
                        let tun_died = match ev {
                            Some(Event::TunExited { detail }) => {
                                eprintln!("geekvpn: {detail}");
                                true
                            }
                            None => false,
                        };
                        self.helper_gone(&app, &core, kill_switch, tun_died).await;
                        return;
                    }
                    _ = tick.tick() => {
                        if !matches!(*self.state.lock().await, TunnelState::On { .. }) {
                            self.usage.flush();
                            return;
                        }
                        // The client keeps its own copy of the event sender,
                        // so the helper going away never closes the channel:
                        // its connection is what tells.
                        if helper.as_ref().is_some_and(|h| !h.is_alive()) {
                            self.helper_gone(&app, &core, kill_switch, false).await;
                            return;
                        }
                        let Ok(t) = core.call("core.traffic", json!({}), Duration::from_secs(3)).await else { continue };
                        let (up_raw, down_raw) = (t["up"].as_i64().unwrap_or(0), t["down"].as_i64().unwrap_or(0));
                        self.usage.sample(up_raw + down_raw);
                        if up_raw < raw.0 || down_raw < raw.1 {
                            carried = (carried.0 + raw.0, carried.1 + raw.1);
                        }
                        raw = (up_raw, down_raw);
                        let (up, down) = (carried.0 + up_raw, carried.1 + down_raw);
                        *self.totals.lock().unwrap() = (up, down);
                        let now = Instant::now();
                        if let Some((at, up0, down0)) = last {
                            let secs = now.duration_since(at).as_secs_f64().max(0.001);
                            let _ = app.emit(STATS_EVENT, Stats {
                                down_bps: (down - down0).max(0) as f64 / secs,
                                up_bps: (up - up0).max(0) as f64 / secs,
                                down_total: down,
                                up_total: up,
                            });
                        }
                        last = Some((now, up, down));
                    }
                }
            }
        });
    }

    /// sing-box or the helper went away while connected: the core stops and
    /// the customer is told. The kill switch holds only when sing-box died
    /// (the helper, alive, keeps its firewall).
    async fn helper_gone(&self, app: &AppHandle, core: &CoreProcess, kill_switch: bool, tun_died: bool) {
        self.tun.lock().await.take();
        self.live.lock().await.take();
        let _ = core.call("core.stop", json!({}), Duration::from_secs(5)).await;
        let blocking = kill_switch && tun_died;
        let text = match (tun_died, blocking) {
            (true, true) => "حالت TUN از کار افتاد. Kill Switch اینترنت را بسته نگه داشته تا دوباره وصل شوی یا «قطع» را بزنی.",
            (true, false) => "حالت TUN از کار افتاد و اتصال قطع شد.",
            _ => "سرویس GeekVPN بسته شد و اتصال قطع شد.",
        };
        self.usage.flush();
        self.fail(app, text.into(), blocking).await;
    }

    /// Moves the running connection to `server` in place, on the same local
    /// ports (or TUN upstream), so neither the system proxy nor sing-box sees
    /// a change. Make-before-break: the new server is proven in its own
    /// instance while the current one keeps carrying traffic, and only then
    /// replaces it (a gap of one core start). If it does not answer, the
    /// current connection is never touched.
    pub async fn switch(&self, app: &AppHandle, server: &Server, over: Option<&str>) -> Result<i64, String> {
        let Some(live) = self.live.lock().await.clone() else { return Err("not connected".into()) };
        let core = self.core().await?;
        let config = live.config_for(server, over, live.route);
        if live.mode == Mode::Tun {
            // The TUN's routes catch everything but the first server's
            // addresses: the new one's must go around it too, or the core's
            // own connection loops back into the tunnel (Windows).
            let ips = Self::tun_bypass(server, over).await;
            if !ips.is_empty() {
                if let Ok((h, _)) = self.helper().await {
                    if let Err(e) = h.call::<serde_json::Value>(Request::TunBypass { ips }, Duration::from_secs(10)).await {
                        eprintln!("geekvpn: switch bypass not added: {e}");
                    }
                }
            }
        }
        let bind = if live.mode == Mode::Tun { live.iface.clone() } else { None };
        let candidate = Candidate { server: server.clone(), over: over.map(str::to_string), fresh_ms: None };
        let (_, delay) = self.race(&core, std::slice::from_ref(&candidate), &live.tuning, bind.as_deref()).await?;
        if let Err(e) = core.call("core.start", json!({ "config": config }), Duration::from_secs(15)).await {
            let _ = core.call("core.start", json!({ "config": live.config }), Duration::from_secs(15)).await;
            return Err(core_message(&e));
        }
        *self.live.lock().await = Some(Live { config, server: server.clone(), over: over.map(str::to_string), ..live });
        let mut state = self.state.lock().await;
        // The connection goes on (and its timer with it); only the server
        // changes.
        if let TunnelState::On { server_id, server_name, delay_ms, .. } = &mut *state {
            *server_id = server.id.clone();
            server_name.clone_from(&server.name);
            *delay_ms = delay;
            let s = state.clone();
            drop(state);
            let _ = app.emit(STATE_EVENT, s);
        }
        Ok(delay)
    }

    /// «مسیر ترافیک» changed while connected: the running connection takes
    /// the new route in place, on the same server and local ports. Nothing
    /// to do when disconnected (the next connect reads the store).
    pub async fn reroute(&self, app: &AppHandle, route: Route) -> Result<(), String> {
        let Some(live) = self.live.lock().await.clone() else { return Ok(()) };
        if live.route == route {
            return Ok(());
        }
        let core = self.core().await?;
        let config = live.config_for(&live.server, live.over.as_deref(), route);
        if let Err(e) = core.call("core.start", json!({ "config": config }), Duration::from_secs(15)).await {
            let _ = core.call("core.start", json!({ "config": live.config }), Duration::from_secs(15)).await;
            return Err(core_message(&e));
        }
        match verify_retry(&core).await {
            Ok(delay) => {
                *self.live.lock().await = Some(Live { config, route, ..live });
                let mut state = self.state.lock().await;
                if let TunnelState::On { route: r, delay_ms, .. } = &mut *state {
                    *r = route;
                    *delay_ms = delay;
                    let s = state.clone();
                    drop(state);
                    let _ = app.emit(STATE_EVENT, s);
                }
                Ok(())
            }
            Err(e) => {
                let _ = core.call("core.start", json!({ "config": live.config }), Duration::from_secs(15)).await;
                Err(e)
            }
        }
    }

    /// While connected, once a second: a live check every 30 seconds (and 5
    /// seconds after a miss), and a check within seconds after the computer
    /// wakes from sleep or the network changes. Two misses in a row, or a
    /// miss after such an event, start a recovery: the same server again
    /// first (a fresh connection usually fixes a stale one), then, with
    /// «خودکار», the fastest servers that answer, without dropping the
    /// current connection until one does. «Failover» (slow, not only dead)
    /// still applies on top, as before.
    fn monitor(self: Arc<Self>, app: AppHandle, core: Arc<CoreProcess>, since: u64) {
        tauri::async_runtime::spawn(async move {
            let mut threshold = geek_config::FailoverThreshold::Off;
            let mut policy = geek_config::FailoverPolicy::new(threshold);
            let mut tick = tokio::time::interval(Duration::from_secs(1));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let mut last_tick = Instant::now();
            // Twenty seconds to settle after connecting.
            let mut next_health = Instant::now() + Duration::from_secs(20);
            let mut next_net = Instant::now() + NET_EVERY;
            let mut net: Option<String> = None;
            let mut health = crate::resilience::Health::default();
            loop {
                tick.tick().await;
                let still = matches!(&*self.state.lock().await, TunnelState::On { .. }) && self.since().await == Some(since);
                if !still || !core.is_alive() {
                    return;
                }
                let now = Instant::now();
                if crate::resilience::slept(now.duration_since(last_tick)) {
                    health.event(crate::resilience::Event::Woke);
                    next_health = now + Duration::from_secs(3);
                    next_net = now + Duration::from_secs(5);
                    net = None;
                }
                last_tick = now;
                if now >= next_net {
                    next_net = now + NET_EVERY;
                    if let Ok(n) = tauri::async_runtime::spawn_blocking(crate::scan::current_network).await {
                        if crate::resilience::network_changed(net.as_deref(), &n.key) {
                            health.event(crate::resilience::Event::NetworkChanged);
                            next_health = now + Duration::from_secs(3);
                        }
                        net = Some(n.key);
                    }
                }
                if now < next_health {
                    continue;
                }
                let ms = core
                    .call("core.delay", json!({ "url": probe_url(), "timeoutMs": VERIFY_TIMEOUT_MS }), Duration::from_millis(VERIFY_TIMEOUT_MS as u64 + 3000))
                    .await
                    .ok()
                    .and_then(|v| v["ms"].as_i64())
                    .unwrap_or(-1);
                if self.since().await != Some(since) {
                    return;
                }
                let (wanted, auto) = {
                    let s = app.state::<crate::servers::ServersState>();
                    let store = s.store.lock().await;
                    (if store.data.auto_select { store.data.failover } else { geek_config::FailoverThreshold::Off }, store.data.auto_select)
                };
                if wanted != threshold {
                    threshold = wanted;
                    policy = geek_config::FailoverPolicy::new(threshold);
                }
                if ms > 0 {
                    self.set_delay(&app, ms).await;
                }
                if policy.on_check(ms, now_ms() as i64) {
                    crate::servers::failover(&app).await;
                    policy.on_failover(now_ms() as i64);
                    health = crate::resilience::Health::default();
                    next_health = Instant::now() + HEALTH_EVERY;
                    continue;
                }
                next_health = Instant::now()
                    + match health.on_check(ms > 0) {
                        crate::resilience::Verdict::Fine => HEALTH_EVERY,
                        crate::resilience::Verdict::LookAgain => Duration::from_secs(5),
                        crate::resilience::Verdict::Recover(why) => {
                            self.recover_connection(&app, &core, since, auto, why).await;
                            HEALTH_EVERY
                        }
                    };
            }
        });
    }

    /// The connection stopped answering: the same server on a fresh start
    /// first, then (with «خودکار») the fastest others. Told once per outage.
    async fn recover_connection(self: &Arc<Self>, app: &AppHandle, core: &CoreProcess, since: u64, auto: bool, why: crate::resilience::Why) {
        let Some(live) = self.live.lock().await.clone() else { return };
        let name = match &*self.state.lock().await {
            TunnelState::On { server_name, .. } => server_name.clone(),
            _ => return,
        };
        eprintln!("geekvpn: {name} stopped answering ({why:?}); recovering");
        if core.call("core.start", json!({ "config": live.config }), Duration::from_secs(15)).await.is_ok() {
            if let Ok(ms) = verify_retry(core).await {
                if self.since().await == Some(since) {
                    self.set_delay(app, ms).await;
                    crate::desktop::notify(app, "اتصال برگشت", &format!("{} {} دوباره جواب می‌دهد.", why.when(), crate::desktop::plain(&name)));
                }
                return;
            }
        }
        if self.since().await != Some(since) {
            return;
        }
        if auto && crate::servers::failover(app).await {
            return;
        }
        crate::desktop::notify(app, "سرور جواب نمی‌دهد", &format!("{} {} جواب نمی‌دهد. هر ۳۰ ثانیه دوباره بررسی می‌شود؛ شبکه را چک کن یا سرور دیگری انتخاب کن.", why.when(), crate::desktop::plain(&name)));
    }

    async fn since(&self) -> Option<u64> {
        match &*self.state.lock().await {
            TunnelState::On { since_ms, .. } => Some(*since_ms),
            _ => None,
        }
    }

    /// Quitting the app: leave the machine as it was (a strict kill switch
    /// excepted: holding is its whole point).
    pub async fn shutdown(&self) {
        let running = self.state.lock().await.clone();
        self.book(None, &running, &TunnelState::Off, *self.totals.lock().unwrap());
        self.usage.flush();
        self.release_system_proxy().await;
        self.stop_tun(true).await;
        if let Some(core) = self.core.lock().await.take() {
            core.kill().await;
        }
    }
}

const HELPER_OUTDATED: &str = "سرویس GeekVPN با این نسخه‌ی برنامه جور نیست. از تنظیمات «نصب سرویس» را دوباره بزن.";

pub fn helper_message(e: &IpcError) -> String {
    match e {
        IpcError::NotRunning(_) => "برای حالت TUN، سرویس GeekVPN باید نصب و روشن باشد. از تنظیمات «نصب سرویس» را بزن.".into(),
        IpcError::Closed | IpcError::Timeout => "سرویس GeekVPN جواب نداد. اگر تکرار شد، از تنظیمات دوباره نصبش کن.".into(),
        IpcError::Protocol(_) => HELPER_OUTDATED.into(),
        IpcError::Helper(h) => match h.code {
            ErrorCode::BadRequest => HELPER_OUTDATED.into(),
            ErrorCode::NoEngine => "موتور TUN کنار سرویس GeekVPN پیدا نشد. سرویس را دوباره نصب کن.".into(),
            ErrorCode::EngineFailed => format!("حالت TUN راه نیفتاد. {}", h.detail.lines().last().unwrap_or("")),
            ErrorCode::Firewall => format!("Kill Switch فعال نشد، پس اتصال برقرار نشد. {}", h.detail),
            ErrorCode::Internal => format!("سرویس GeekVPN خطا داد: {}", h.detail),
        },
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or_default()
}

/// Whether the LAN share's port can be taken on every address.
fn port_free(port: u16) -> bool {
    TcpListener::bind(("0.0.0.0", port)).is_ok()
}

fn free_port() -> u16 {
    TcpListener::bind(("127.0.0.1", 0)).and_then(|l| l.local_addr()).map(|a| a.port()).unwrap_or(10810)
}

/// A random credential for the core's locked SOCKS inbound.
/// The core behind the TUN. Where sing-box owns the TUN it does the routing.
/// On Windows (hev) only the core can: with the real network card known,
/// Iran-direct and the customer's direct rules leave through it; without,
/// only block rules apply.
fn tun_core_config(server: &Server, over: Option<&str>, upstream: &Upstream, route: Route, rules: &[CustomRule], tuning: &Tuning, iface: Option<&str>) -> serde_json::Value {
    if cfg!(windows) {
        let mut config = geek_config::windows_tun_config(server, over, upstream, route, rules, iface);
        tuning.apply(&mut config);
        tuning.with_dns_out(&mut config);
        config
    } else {
        let _ = (route, rules, iface);
        let mut config = tun_upstream_config(server, over, upstream);
        tuning.apply(&mut config);
        config
    }
}

/// The interface alias of the lowest-metric IPv4 default route that is not
/// our own TUN (Windows); `None` elsewhere or when it cannot be read.
async fn physical_interface() -> Option<String> {
    #[cfg(windows)]
    {
        tauri::async_runtime::spawn_blocking(|| {
            use std::os::windows::process::CommandExt;
            let script = "Get-NetRoute -DestinationPrefix 0.0.0.0/0 -ErrorAction SilentlyContinue | Where-Object { $_.InterfaceAlias -notlike 'GeekVPN*' -and $_.InterfaceAlias -notlike 'wintun*' } | Sort-Object { $_.RouteMetric + $_.InterfaceMetric } | Select-Object -First 1 -ExpandProperty InterfaceAlias";
            let out = std::process::Command::new("powershell")
                .args(["-NoProfile", "-NonInteractive", "-Command", script])
                .creation_flags(0x0800_0000)
                .output()
                .ok()?;
            let alias = String::from_utf8_lossy(&out.stdout).trim().to_string();
            (!alias.is_empty()).then_some(alias)
        })
        .await
        .ok()
        .flatten()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// System-proxy mode: Xray routes itself; fragment and mux on its outbound.
impl Live {
    /// The core's config for `server` on this connection's ports, with `route`.
    fn config_for(&self, server: &Server, over: Option<&str>, route: Route) -> serde_json::Value {
        let mut config = match self.mode {
            Mode::Proxy => proxy_config(server, over, route, &self.rules, self.ports, &self.tuning),
            Mode::Tun => tun_core_config(server, over, &self.upstream, route, &self.rules, &self.tuning, self.iface.as_deref()),
        };
        if let Some(l) = &self.lan {
            l.apply(&mut config);
        }
        config
    }
}

fn proxy_config(server: &Server, over: Option<&str>, route: Route, rules: &[CustomRule], ports: LocalPorts, tuning: &Tuning) -> serde_json::Value {
    let mut config = client_config(server, over, route, rules, ports);
    tuning.apply(&mut config);
    config
}

fn token() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// 10808/10809 when free (people point other apps at them by hand, as with
/// v2rayN), otherwise whatever the OS gives.
const DEFAULT_SOCKS: u16 = 10808;
const DEFAULT_HTTP: u16 = 10809;

/// When another program holds the usual ports, this connection runs on
/// others for now; the setting is unchanged and the next connect tries the
/// usual ones again.
fn ports_note(ports: LocalPorts) -> Option<String> {
    (ports.socks != DEFAULT_SOCKS || ports.http != DEFAULT_HTTP).then(|| {
        format!(
            "برنامه‌ی دیگری پورت {DEFAULT_SOCKS} یا {DEFAULT_HTTP} را گرفته بود؛ این اتصال روی {} (SOCKS) و {} (HTTP) است. اتصال بعدی دوباره پورت‌های همیشگی را امتحان می‌کند.",
            ports.socks, ports.http
        )
    })
}

fn local_ports() -> LocalPorts {
    let pick = |want: u16| {
        TcpListener::bind(("127.0.0.1", want))
            .or_else(|_| TcpListener::bind(("127.0.0.1", 0)))
            .and_then(|l| l.local_addr())
            .map(|a| a.port())
            .unwrap_or(want)
    };
    let socks = pick(DEFAULT_SOCKS);
    let mut http = pick(DEFAULT_HTTP);
    if http == socks {
        http = pick(0);
    }
    LocalPorts { socks, http }
}

pub fn core_message(e: &CoreError) -> String {
    match e {
        CoreError::Spawn(_) => "هسته‌ی اتصال (geekcore) اجرا نشد. برنامه را دوباره نصب کن.".into(),
        CoreError::Exited { tail } => {
            let last = tail.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("");
            format!("هسته‌ی اتصال بسته شد. {last}")
        }
        CoreError::Timeout(_) => "هسته‌ی اتصال جواب نداد.".into(),
        CoreError::Refused(r) => format!("کانفیگ این سرور اجرا نشد: {r}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_unusual_ports_get_a_note() {
        assert_eq!(ports_note(LocalPorts { socks: DEFAULT_SOCKS, http: DEFAULT_HTTP }), None);
        let note = ports_note(LocalPorts { socks: 40001, http: DEFAULT_HTTP }).unwrap();
        assert!(note.contains("40001") && note.contains("10809"), "{note}");
    }

    #[test]
    fn a_held_port_is_not_used_and_the_default_stays() {
        // Another program on 10808 (if this machine had it free).
        let Ok(held) = TcpListener::bind(("127.0.0.1", DEFAULT_SOCKS)) else { return };
        let ports = local_ports();
        assert_ne!(ports.socks, DEFAULT_SOCKS);
        assert_ne!(ports.socks, ports.http);
        assert!(ports_note(ports).is_some());
        drop(held);
    }
}
