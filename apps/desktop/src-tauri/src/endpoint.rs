//! Servers' own names, looked up before the core dials them, so that a
//! filtered or hijacked resolver's private answer (10.10.34.x and the like)
//! never becomes the address. See `geek_config::endpoint` for the rules.
//!
//! Foreign resolvers first, then domestic ones, each group asked at once;
//! the first public answer wins. A name nobody answers usably is left to
//! the core, as before. Answers are kept for half an hour (misses for two),
//! so a test followed by a connect asks once.

use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use futures_util::stream::{self, StreamExt};
use geek_config::endpoint::{
    answers, first_usable, lookup_name, query, DOMESTIC_RESOLVERS, FOREIGN_RESOLVERS,
};

/// How long one group of resolvers gets.
const TIER_TIMEOUT: Duration = Duration::from_millis(1500);
/// Longer than a test result stays «fresh» (15 min), so an instant start
/// after a test never waits on a lookup.
const HIT_TTL: Duration = Duration::from_secs(1800);
const MISS_TTL: Duration = Duration::from_secs(120);
/// Names looked up at once.
const PARALLEL: usize = 32;

#[derive(Default)]
pub struct Endpoints {
    cache: Mutex<HashMap<String, (Option<Ipv4Addr>, Instant)>>,
}

impl Endpoints {
    /// For each server address that is a name: the public IP to dial
    /// instead. Addresses that are IPs, or got no usable answer, are absent.
    pub async fn pin<'a>(
        &self,
        addresses: impl IntoIterator<Item = &'a str>,
    ) -> HashMap<String, String> {
        let mut want: Vec<(String, String)> = Vec::new();
        let mut out = HashMap::new();
        for a in addresses {
            let Some(name) = lookup_name(a) else { continue };
            if out.contains_key(a) || want.iter().any(|(w, _)| w == a) {
                continue;
            }
            match self.cached(&name) {
                Some(Some(ip)) => {
                    out.insert(a.to_string(), ip.to_string());
                }
                Some(None) => {}
                None => want.push((a.to_string(), name)),
            }
        }
        let found: Vec<(String, String, Option<Ipv4Addr>)> = stream::iter(want)
            .map(|(a, name)| async move {
                let ip = resolve(&name).await;
                (a, name, ip)
            })
            .buffer_unordered(PARALLEL)
            .collect()
            .await;
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        for (a, name, ip) in found {
            cache.insert(name, (ip, Instant::now()));
            if let Some(ip) = ip {
                out.insert(a, ip.to_string());
            }
        }
        out
    }

    fn cached(&self, name: &str) -> Option<Option<Ipv4Addr>> {
        let cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        let (ip, at) = cache.get(name)?;
        let ttl = if ip.is_some() { HIT_TTL } else { MISS_TTL };
        (at.elapsed() < ttl).then_some(*ip)
    }
}

async fn resolve(name: &str) -> Option<Ipv4Addr> {
    let at53 = |list: &[&'static str]| list.iter().map(|r| (*r, 53)).collect::<Vec<_>>();
    if let Some(ip) = tier(&at53(&FOREIGN_RESOLVERS), name).await {
        return Some(ip);
    }
    let ip = tier(&at53(&DOMESTIC_RESOLVERS), name).await;
    if ip.is_none() {
        eprintln!("geekvpn: no usable answer for a server name; the core resolves it");
    }
    ip
}

/// Every resolver of a group at once; the first usable answer.
async fn tier(resolvers: &[(&str, u16)], name: &str) -> Option<Ipv4Addr> {
    let asks = resolvers.iter().map(|r| {
        Box::pin(async move {
            match ask(*r, name).await {
                Some(ip) => Ok(ip),
                None => Err(()),
            }
        })
    });
    tokio::time::timeout(TIER_TIMEOUT, futures_util::future::select_ok(asks))
        .await
        .ok()?
        .ok()
        .map(|(ip, _)| ip)
}

/// One A query over UDP. A reply with only unusable addresses (a block
/// page's) counts as no answer, so the group's other resolvers can still win.
async fn ask(resolver: (&str, u16), name: &str) -> Option<Ipv4Addr> {
    let b = uuid::Uuid::new_v4();
    let id = u16::from_be_bytes([b.as_bytes()[0], b.as_bytes()[1]]);
    let q = query(id, name)?;
    let sock = tokio::net::UdpSocket::bind("0.0.0.0:0").await.ok()?;
    sock.connect(resolver).await.ok()?;
    sock.send(&q).await.ok()?;
    let mut buf = [0u8; 1500];
    // Several replies can arrive (an injected one first): read until one is
    // ours and usable, or the group's time is up.
    loop {
        let n = sock.recv(&mut buf).await.ok()?;
        if let Some(ip) = first_usable(&answers(id, &buf[..n])) {
            return Some(ip);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ips_and_bad_names_are_not_looked_up() {
        let e = Endpoints::default();
        let pinned = tauri::async_runtime::block_on(e.pin([
            "1.2.3.4",
            "[2001:db8::1]",
            "localhost",
            "printer.local",
            "",
        ]));
        assert!(pinned.is_empty());
        assert!(e.cache.lock().unwrap().is_empty());
    }

    #[test]
    fn cached_answers_are_used_and_misses_skipped() {
        let e = Endpoints::default();
        {
            let mut c = e.cache.lock().unwrap();
            c.insert(
                "a.example.com".into(),
                (Some(Ipv4Addr::new(104, 16, 1, 1)), Instant::now()),
            );
            c.insert("b.example.com".into(), (None, Instant::now()));
        }
        let pinned = tauri::async_runtime::block_on(e.pin(["A.Example.com", "b.example.com"]));
        assert_eq!(
            pinned.get("A.Example.com").map(String::as_str),
            Some("104.16.1.1")
        );
        assert!(!pinned.contains_key("b.example.com"));
    }

    #[test]
    fn stale_entries_expire() {
        let e = Endpoints::default();
        let old = Instant::now().checked_sub(HIT_TTL + Duration::from_secs(1));
        if let Some(old) = old {
            e.cache.lock().unwrap().insert(
                "a.example.com".into(),
                (Some(Ipv4Addr::new(1, 1, 1, 1)), old),
            );
            assert_eq!(e.cached("a.example.com"), None);
        }
    }

    /// Real resolvers over the network: `cargo test -p geekvpn-desktop live_lookup -- --ignored`.
    #[test]
    #[ignore = "needs UDP 53 to the internet"]
    fn live_lookup() {
        let e = Endpoints::default();
        let pinned = tauri::async_runtime::block_on(e.pin(["one.one.one.one"]));
        let ip: Ipv4Addr = pinned
            .get("one.one.one.one")
            .expect("an answer")
            .parse()
            .unwrap();
        assert!(geek_config::endpoint::usable(ip));
    }

    /// A resolver on localhost that answers every query with `replies`,
    /// in order (an injected block-page answer can come before the real one).
    fn fake_resolver(replies: Vec<Vec<[u8; 4]>>) -> u16 {
        let sock = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = sock.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let mut buf = [0u8; 512];
            while let Ok((n, from)) = sock.recv_from(&mut buf) {
                for ips in &replies {
                    let mut p = buf[..n].to_vec();
                    p[2] |= 0x80;
                    p[7] = ips.len() as u8;
                    for ip in ips {
                        p.extend_from_slice(&[0xC0, 12, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4]);
                        p.extend_from_slice(ip);
                    }
                    let _ = sock.send_to(&p, from);
                }
            }
        });
        port
    }

    #[test]
    fn a_poisoned_reply_is_skipped_for_the_real_one() {
        let port = fake_resolver(vec![vec![[10, 10, 34, 35]], vec![[104, 16, 1, 1]]]);
        let ip = tauri::async_runtime::block_on(tier(&[("127.0.0.1", port)], "a.example.com"));
        assert_eq!(ip, Some(Ipv4Addr::new(104, 16, 1, 1)));
    }

    #[test]
    fn only_poisoned_answers_mean_no_answer() {
        let bad = fake_resolver(vec![vec![[10, 10, 34, 36], [192, 168, 1, 1]]]);
        let started = Instant::now();
        let ip = tauri::async_runtime::block_on(tier(&[("127.0.0.1", bad)], "a.example.com"));
        assert_eq!(ip, None);
        assert!(started.elapsed() < TIER_TIMEOUT + Duration::from_millis(500));
        // Another resolver of the group still wins.
        let good = fake_resolver(vec![vec![[5, 6, 7, 8]]]);
        let ip = tauri::async_runtime::block_on(tier(
            &[("127.0.0.1", bad), ("127.0.0.1", good)],
            "a.example.com",
        ));
        assert_eq!(ip, Some(Ipv4Addr::new(5, 6, 7, 8)));
    }
}
