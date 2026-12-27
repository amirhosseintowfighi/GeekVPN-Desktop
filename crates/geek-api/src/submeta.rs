//! What a subscription says about itself in its response headers, as
//! 3x-ui, Marzban, Remnawave and most panels send them.

use base64::Engine;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SubMeta {
    /// Bytes.
    pub upload: Option<u64>,
    pub download: Option<u64>,
    /// Bytes; `None` or 0 means unlimited.
    pub total: Option<u64>,
    /// Unix seconds; `None` or 0 means it never expires.
    pub expire: Option<u64>,
    /// `profile-title`, plain or `base64:`.
    pub title: Option<String>,
    /// `profile-update-interval`, in hours.
    pub update_hours: Option<u32>,
    /// Only web and Telegram links are kept.
    pub support_url: Option<String>,
    pub web_page_url: Option<String>,
}

impl SubMeta {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    pub fn used(&self) -> Option<u64> {
        match (self.upload, self.download) {
            (None, None) => None,
            (u, d) => Some(u.unwrap_or(0).saturating_add(d.unwrap_or(0))),
        }
    }

    /// From the response's headers (name, value), names in any case.
    pub fn from_headers<'a>(headers: impl IntoIterator<Item = (&'a str, &'a str)>) -> Self {
        let mut m = SubMeta::default();
        for (name, value) in headers {
            let value = value.trim();
            match name.to_ascii_lowercase().as_str() {
                "subscription-userinfo" => {
                    for part in value.split(';') {
                        let Some((k, v)) = part.split_once('=') else { continue };
                        // Some panels send floats ("total=1.073741824E10").
                        let n = v.trim().parse::<u64>().ok().or_else(|| v.trim().parse::<f64>().ok().filter(|f| f.is_finite() && *f >= 0.0).map(|f| f as u64));
                        match k.trim().to_ascii_lowercase().as_str() {
                            "upload" => m.upload = n,
                            "download" => m.download = n,
                            "total" => m.total = n.filter(|t| *t > 0),
                            "expire" => m.expire = n.filter(|t| *t > 0),
                            _ => {}
                        }
                    }
                }
                "profile-title" => m.title = title(value),
                "profile-update-interval" => m.update_hours = value.parse::<u32>().ok().filter(|h| (1..=24 * 30).contains(h)),
                "support-url" => m.support_url = safe_link(value),
                "profile-web-page-url" => m.web_page_url = safe_link(value),
                _ => {}
            }
        }
        m
    }
}

fn title(v: &str) -> Option<String> {
    let text = match v.strip_prefix("base64:") {
        Some(b) => {
            let b = b.trim();
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(b)
                .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(b.trim_end_matches('=')))
                .or_else(|_| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(b.trim_end_matches('=')))
                .ok()?;
            String::from_utf8(bytes).ok()?
        }
        None => v.to_string(),
    };
    let t: String = text.chars().filter(|c| !c.is_control()).collect::<String>().trim().chars().take(64).collect();
    (!t.is_empty()).then_some(t)
}

fn safe_link(v: &str) -> Option<String> {
    let u = url::Url::parse(v).ok()?;
    matches!(u.scheme(), "https" | "http" | "tg").then(|| u.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_panel_headers() {
        let m = SubMeta::from_headers([
            ("Subscription-Userinfo", "upload=100; download=900; total=10000; expire=1900000000"),
            ("profile-title", "base64:R2Vla1ZQTiDwn5qA"),
            ("profile-update-interval", "12"),
            ("support-url", "https://t.me/geek"),
            ("profile-web-page-url", "javascript:alert(1)"),
            ("content-type", "text/plain"),
        ]);
        assert_eq!(m.used(), Some(1000));
        assert_eq!(m.total, Some(10000));
        assert_eq!(m.expire, Some(1_900_000_000));
        assert_eq!(m.title.as_deref(), Some("GeekVPN 🚀"));
        assert_eq!(m.update_hours, Some(12));
        assert_eq!(m.support_url.as_deref(), Some("https://t.me/geek"));
        assert_eq!(m.web_page_url, None, "only web and Telegram links");
    }

    #[test]
    fn unlimited_and_odd_values() {
        let m = SubMeta::from_headers([("subscription-userinfo", "upload=0;download=5;total=0;expire=0"), ("profile-title", "  My Sub  ")]);
        assert_eq!((m.total, m.expire, m.used()), (None, None, Some(5)));
        assert_eq!(m.title.as_deref(), Some("My Sub"));
        let f = SubMeta::from_headers([("subscription-userinfo", "total=1.5E3")]);
        assert_eq!(f.total, Some(1500));
        assert!(SubMeta::from_headers([("x", "y")]).is_empty());
    }
}
