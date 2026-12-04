//! Why a connection failed, in one sentence: the customer's internet, the
//! network's filtering, or the server.
//!
//! Three checks run at once, outside the tunnel and any proxy: the probe
//! address over HTTPS, a TCP connect to a well-known foreign IP, and a TCP
//! connect to a large Iranian site. Iran adds a case most clients miss: the
//! international link cut while the national network still works.

use std::time::Duration;

/// Where the problem most likely is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Diagnosis {
    /// The internet works directly: the server is blocked here or offline.
    Server,
    /// A plain foreign IP answers but the probe site does not: the network
    /// lets only some foreign addresses through (whitelisting).
    Filtered,
    /// Only Iranian sites answer: the international link is cut.
    National,
    /// Nothing answers: no internet at all.
    Offline,
}

/// A foreign anycast address that answers on 443 almost everywhere.
const FOREIGN_IP: &str = "1.1.1.1:443";
/// Large Iranian sites, any one of which answering means the national
/// network works.
const DOMESTIC: [&str; 2] = ["www.aparat.com:443", "www.digikala.com:443"];

pub fn classify(probe_ok: bool, foreign_ip_ok: bool, domestic_ok: bool) -> Diagnosis {
    match (probe_ok, foreign_ip_ok, domestic_ok) {
        (true, _, _) => Diagnosis::Server,
        (false, true, _) => Diagnosis::Filtered,
        (false, false, true) => Diagnosis::National,
        (false, false, false) => Diagnosis::Offline,
    }
}

impl Diagnosis {
    pub fn sentence(self) -> &'static str {
        match self {
            Diagnosis::Server => "اینترنتت وصل است؛ پس همین سرور روی این شبکه مسدود یا خاموش است. سرور دیگری را امتحان کن.",
            Diagnosis::Filtered => "شبکه‌ات فقط به بعضی آدرس‌های خارجی راه می‌دهد (فیلترینگ سفید). سرورهای پشت CDN یا اسکنر IP تمیز را امتحان کن.",
            Diagnosis::National => "اینترنت بین‌الملل قطع است و فقط سایت‌های داخلی باز می‌شوند. تا وصل شدن دوباره، هیچ سروری جواب نمی‌دهد.",
            Diagnosis::Offline => "اینترنتت قطع است. اتصال Wi‑Fi یا کابل شبکه را بررسی کن.",
        }
    }
}

async fn tcp(addr: &str) -> bool {
    matches!(tokio::time::timeout(Duration::from_secs(3), tokio::net::TcpStream::connect(addr)).await, Ok(Ok(_)))
}

async fn any_tcp(addrs: &[&str]) -> bool {
    let checks = addrs.iter().map(|a| Box::pin(async move { if tcp(a).await { Ok(()) } else { Err(()) } }));
    futures_util::future::select_ok(checks).await.is_ok()
}

pub async fn run() -> Diagnosis {
    let probe = async {
        let Ok(client) = reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(4)).build() else { return false };
        client.get(crate::tunnel::probe_url()).send().await.is_ok_and(|r| r.status().is_success() || r.status().is_redirection())
    };
    let (a, b, c) = tokio::join!(probe, tcp(FOREIGN_IP), any_tcp(&DOMESTIC));
    classify(a, b, c)
}

/// `message`, followed by what the checks found.
pub async fn explain(message: String) -> String {
    let d = run().await;
    eprintln!("geekvpn: diagnosis after a failed connect: {d:?}");
    format!("{} {}", message.trim_end(), d.sentence())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_every_case() {
        assert_eq!(classify(true, true, true), Diagnosis::Server);
        assert_eq!(classify(true, false, false), Diagnosis::Server);
        assert_eq!(classify(false, true, true), Diagnosis::Filtered);
        assert_eq!(classify(false, true, false), Diagnosis::Filtered);
        assert_eq!(classify(false, false, true), Diagnosis::National);
        assert_eq!(classify(false, false, false), Diagnosis::Offline);
    }
}
