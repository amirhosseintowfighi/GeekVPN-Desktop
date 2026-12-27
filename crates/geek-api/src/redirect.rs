//! Where a subscription link may redirect to.
//!
//! The link itself is the secret (its token is in the URL), and whoever
//! answers it can point the app anywhere. So a redirect may not drop https
//! for http, may not lead from the internet into this machine or its local
//! network, and there are at most five of them. A panel the customer runs on
//! their own network may still redirect within it.
//!
//! Only addresses written in the URL are judged: a name that resolves to a
//! private address is not caught here.
//!
//! The rules follow NexusTun's subscription service (GPL-3.0); this is a
//! separate implementation.

use std::net::{IpAddr, Ipv4Addr};

use reqwest::redirect::Policy;
use url::{Host, Url};

const MAX_REDIRECTS: usize = 5;

pub(crate) fn policy() -> Policy {
    Policy::custom(|attempt| match check(attempt.previous(), attempt.url()) {
        Ok(()) => attempt.follow(),
        Err(why) => attempt.error(why),
    })
}

/// `previous`: every URL asked so far, the customer's own link first.
fn check(previous: &[Url], next: &Url) -> Result<(), &'static str> {
    if previous.len() > MAX_REDIRECTS {
        return Err("too many redirects");
    }
    match next.scheme() {
        "https" => {}
        "http" if previous.last().is_none_or(|p| p.scheme() == "http") => {}
        "http" => return Err("redirect from https to http"),
        _ => return Err("redirect to another scheme"),
    }
    if is_local(next) && !previous.first().is_some_and(is_local) {
        return Err("redirect into the local network");
    }
    Ok(())
}

fn is_local(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(d)) => {
            let d = d.trim_end_matches('.');
            d == "localhost" || d.ends_with(".localhost") || d.ends_with(".local")
        }
        Some(Host::Ipv4(ip)) => is_local_ip(ip.into()),
        Some(Host::Ipv6(ip)) => is_local_ip(ip.into()),
        None => true,
    }
}

fn is_local_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let shared = ip.octets()[0] == 100 && (64..128).contains(&ip.octets()[1]);
            shared
                || ip.octets()[0] == 0
                || ip.is_private()
                || ip.is_loopback()
                || ip.is_link_local()
                || ip.is_multicast()
                || ip == Ipv4Addr::BROADCAST
        }
        IpAddr::V6(ip) => match ip.to_ipv4_mapped() {
            Some(v4) => is_local_ip(v4.into()),
            None => {
                let head = ip.segments()[0];
                // fc00::/7 (unique local) and fe80::/10 (link-local).
                ip.is_loopback()
                    || ip.is_unspecified()
                    || ip.is_multicast()
                    || head & 0xfe00 == 0xfc00
                    || head & 0xffc0 == 0xfe80
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn go(from: &[&str], to: &str) -> Result<(), &'static str> {
        let from: Vec<Url> = from.iter().map(|u| Url::parse(u).unwrap()).collect();
        check(&from, &Url::parse(to).unwrap())
    }

    #[test]
    fn ordinary_redirects_are_followed() {
        assert_eq!(go(&["https://a.example/s"], "https://b.example/s"), Ok(()));
        assert_eq!(go(&["http://a.example/s"], "https://a.example/s"), Ok(()));
        assert_eq!(go(&["http://a.example/s"], "http://b.example/s"), Ok(()));
        assert_eq!(go(&["https://a.example/s"], "https://104.16.1.1/s"), Ok(()));
    }

    #[test]
    fn https_is_never_dropped() {
        assert!(go(&["https://a.example/s"], "http://a.example/s").is_err());
        assert!(go(
            &["http://a.example/", "https://a.example/"],
            "http://a.example/"
        )
        .is_err());
        assert!(go(&["https://a.example/s"], "ftp://a.example/s").is_err());
    }

    #[test]
    fn the_local_network_is_out_of_reach_from_outside() {
        for to in [
            "https://127.0.0.1/",
            "https://10.10.34.35/",
            "https://192.168.1.1/",
            "https://172.16.0.1/",
            "https://169.254.169.254/",
            "https://100.64.0.1/",
            "https://0.0.0.0/",
            "https://localhost/",
            "https://printer.local/",
            "https://[::1]/",
            "https://[fd00::1]/",
            "https://[fe80::1]/",
            "https://[::ffff:192.168.1.1]/",
            "https://2130706433/",
            "https://0x7f.1/",
        ] {
            assert!(go(&["https://a.example/s"], to).is_err(), "{to}");
        }
        // The first link decides, not a hop in between.
        assert!(go(
            &["https://a.example/", "https://b.example/"],
            "https://10.0.0.1/"
        )
        .is_err());
        // The customer's own panel at home.
        assert_eq!(
            go(&["http://192.168.1.10/s"], "http://192.168.1.10:8080/s"),
            Ok(())
        );
    }

    #[test]
    fn five_redirects_and_no_more() {
        assert_eq!(go(&["https://a.example/"; 5], "https://a.example/"), Ok(()));
        assert!(go(&["https://a.example/"; 6], "https://a.example/").is_err());
    }
}
