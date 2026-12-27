//! The server's own name, looked up before connecting, so a poisoned answer
//! never becomes the address the core dials.
//!
//! Iran's filtering answers a blocked name with a private address
//! (10.10.34.34-36), and so do some hijacked resolvers. The core, left to
//! itself, takes the system resolver's word and dials it. Here the name is
//! asked of foreign resolvers first, then domestic ones, each group at once,
//! and only a public address counts; with none, the core resolves the name
//! as before.
//!
//! The idea (and the tiers) come from NexusTun's `EndpointDns` (GPL-3.0);
//! this is a separate implementation.

use std::net::{IpAddr, Ipv4Addr};

/// Asked first: their answers are not the local network's.
pub const FOREIGN_RESOLVERS: [&str; 3] = ["8.8.8.8", "1.1.1.1", "9.9.9.9"];
/// Asked when no foreign one gives a usable answer (an international link
/// that drops UDP 53, or answers rewritten on the way): Shecan, Electro and
/// TIC's public resolvers.
pub const DOMESTIC_RESOLVERS: [&str; 6] = [
    "178.22.122.100",
    "185.51.200.2",
    "78.157.42.100",
    "78.157.42.101",
    "217.218.127.127",
    "217.218.155.155",
];

/// The name to look up for a server address, in ASCII (IDN names
/// converted), or `None` when there is nothing to look up: an IP literal, a
/// single label, a `.local` name, or not a host name at all.
pub fn lookup_name(address: &str) -> Option<String> {
    let a = address.trim().trim_end_matches('.');
    if a.is_empty() || a.trim_matches(['[', ']']).parse::<IpAddr>().is_ok() {
        return None;
    }
    let ascii = match url::Host::parse(a).ok()? {
        url::Host::Domain(d) => d,
        _ => return None,
    };
    if !ascii.contains('.') || ascii.ends_with(".local") || ascii.len() > 253 {
        return None;
    }
    ascii
        .split('.')
        .all(|l| !l.is_empty() && l.len() <= 63)
        .then_some(ascii)
}

/// Whether an answer can be a server on the internet: not private, shared
/// (CGNAT), loopback, link-local, multicast, reserved or unspecified.
pub fn usable(ip: Ipv4Addr) -> bool {
    !(crate::cdn::is_private(ip) || ip.is_multicast() || ip.is_broadcast() || ip.octets()[0] >= 224)
}

/// A recursive query for `name`'s A records.
pub fn query(id: u16, name: &str) -> Option<Vec<u8>> {
    let mut q = Vec::with_capacity(name.len() + 18);
    q.extend_from_slice(&id.to_be_bytes());
    // Recursion desired; one question.
    q.extend_from_slice(&[0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0]);
    for label in name.split('.') {
        let len = u8::try_from(label.len())
            .ok()
            .filter(|l| (1..=63).contains(l))?;
        q.push(len);
        q.extend_from_slice(label.as_bytes());
    }
    q.push(0);
    // QTYPE A, QCLASS IN.
    q.extend_from_slice(&[0, 1, 0, 1]);
    Some(q)
}

/// Skips a (possibly compressed) name; the offset after it.
fn skip_name(p: &[u8], mut i: usize) -> Option<usize> {
    for _ in 0..128 {
        let len = *p.get(i)?;
        match len {
            0 => return Some(i + 1),
            l if l & 0xC0 == 0xC0 => return Some(i + 2).filter(|e| *e <= p.len()),
            l if l & 0xC0 == 0 => i += 1 + usize::from(l),
            _ => return None,
        }
    }
    None
}

/// The A records in a reply to `query(id, …)`, or none if it is not one
/// (another id, an error code, truncated, malformed).
pub fn answers(id: u16, p: &[u8]) -> Vec<Ipv4Addr> {
    let parse = || -> Option<Vec<Ipv4Addr>> {
        if p.len() < 12
            || u16::from_be_bytes([p[0], p[1]]) != id
            || p[2] & 0x80 == 0
            || p[3] & 0x0F != 0
        {
            return None;
        }
        let qd = u16::from_be_bytes([p[4], p[5]]);
        let an = u16::from_be_bytes([p[6], p[7]]);
        let mut i = 12;
        for _ in 0..qd {
            i = skip_name(p, i)? + 4;
        }
        let mut out = Vec::new();
        for _ in 0..an {
            i = skip_name(p, i)?;
            let h = p.get(i..i + 10)?;
            let (kind, class) = (
                u16::from_be_bytes([h[0], h[1]]),
                u16::from_be_bytes([h[2], h[3]]),
            );
            let len = usize::from(u16::from_be_bytes([h[8], h[9]]));
            let data = p.get(i + 10..i + 10 + len)?;
            if kind == 1 && class == 1 && len == 4 {
                out.push(Ipv4Addr::new(data[0], data[1], data[2], data[3]));
            }
            i += 10 + len;
        }
        Some(out)
    };
    parse().unwrap_or_default()
}

/// The first usable answer, if any.
pub fn first_usable(addrs: &[Ipv4Addr]) -> Option<Ipv4Addr> {
    addrs.iter().copied().find(|a| usable(*a))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_worth_looking_up() {
        assert_eq!(
            lookup_name("Server.Example.com."),
            Some("server.example.com".into())
        );
        assert_eq!(
            lookup_name("bücher.example"),
            Some("xn--bcher-kva.example".into())
        );
        assert_eq!(lookup_name("1.2.3.4"), None);
        assert_eq!(lookup_name("[2001:db8::1]"), None);
        assert_eq!(lookup_name("localhost"), None);
        assert_eq!(lookup_name("printer.local"), None);
        assert_eq!(lookup_name(""), None);
        assert_eq!(lookup_name("a..b"), None);
        assert_eq!(lookup_name("bad name.com"), None);
    }

    #[test]
    fn filtering_answers_are_not_servers() {
        for bad in [
            "10.10.34.35",
            "10.10.34.36",
            "192.168.1.1",
            "172.20.0.1",
            "100.64.1.1",
            "127.0.0.1",
            "169.254.1.1",
            "0.0.0.0",
            "224.0.0.1",
            "255.255.255.255",
            "240.0.0.1",
        ] {
            assert!(!usable(bad.parse().unwrap()), "{bad}");
        }
        for good in [
            "104.16.1.1",
            "8.8.8.8",
            "5.160.0.1",
            "172.32.0.1",
            "100.128.0.1",
        ] {
            assert!(usable(good.parse().unwrap()), "{good}");
        }
        let poisoned: Vec<Ipv4Addr> = vec![
            "10.10.34.35".parse().unwrap(),
            "104.16.1.1".parse().unwrap(),
        ];
        assert_eq!(first_usable(&poisoned), Some("104.16.1.1".parse().unwrap()));
        assert_eq!(first_usable(&poisoned[..1]), None);
    }

    /// A reply as a resolver sends it: the question echoed, then answers
    /// whose names point back at it (compression), a CNAME among them.
    fn reply(id: u16, rcode: u8, answers: &[(u16, &[u8])]) -> Vec<u8> {
        let mut p = query(id, "a.example.com").unwrap();
        p[2] = 0x81;
        p[3] = 0x80 | rcode;
        p[7] = answers.len() as u8;
        for (kind, data) in answers {
            p.extend_from_slice(&[0xC0, 12]);
            p.extend_from_slice(&kind.to_be_bytes());
            p.extend_from_slice(&[0, 1, 0, 0, 0, 60]);
            p.extend_from_slice(&(data.len() as u16).to_be_bytes());
            p.extend_from_slice(data);
        }
        p
    }

    #[test]
    fn reads_a_records_from_a_reply() {
        let cname: &[u8] = &[3, b'c', b'd', b'n', 0xC0, 14];
        let p = reply(
            0x1234,
            0,
            &[(5, cname), (1, &[10, 10, 34, 35]), (1, &[104, 16, 1, 1])],
        );
        assert_eq!(
            answers(0x1234, &p),
            vec![Ipv4Addr::new(10, 10, 34, 35), Ipv4Addr::new(104, 16, 1, 1)]
        );
    }

    #[test]
    fn refuses_what_is_not_our_answer() {
        let p = reply(7, 0, &[(1, &[1, 2, 3, 4])]);
        assert!(answers(8, &p).is_empty(), "another id");
        assert!(
            answers(7, &reply(7, 3, &[(1, &[1, 2, 3, 4])])).is_empty(),
            "NXDOMAIN"
        );
        assert!(answers(7, &p[..p.len() - 2]).is_empty(), "truncated");
        assert!(
            answers(7, &query(7, "a.example.com").unwrap()).is_empty(),
            "a query, not a reply"
        );
        assert!(answers(7, &[0xFF; 40]).is_empty(), "garbage");
        // A pointer loop must not hang.
        let mut l = reply(7, 0, &[]);
        l[7] = 1;
        l.extend_from_slice(&[0xC0, (l.len()) as u8]);
        assert!(answers(7, &l).is_empty());
    }

    #[test]
    fn builds_a_query() {
        let q = query(0xBEEF, "a.bc").unwrap();
        assert_eq!(
            q,
            [0xBE, 0xEF, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0, 1, b'a', 2, b'b', b'c', 0, 0, 1, 0, 1]
        );
        assert!(query(1, &format!("{}.com", "x".repeat(64))).is_none());
    }
}
