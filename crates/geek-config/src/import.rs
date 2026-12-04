//! Whole client configs, pasted or served by a subscription, as share links:
//! a Clash / Mihomo YAML (`proxies:`) or a sing-box JSON (`outbounds`,
//! `endpoints`). Each entry becomes the share link another client would
//! export for it, so the store keeps links only and every server goes
//! through the same parser. Entries this app cannot run (tuic, hysteria v1,
//! h2 transport…) are left out.

use base64::{engine::general_purpose::STANDARD, Engine};
use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use serde_json::{json, Value};

/// Everything but the characters a URL keeps as they are.
const PART: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'_').remove(b'.').remove(b'~');

/// The share links in `body` when it is a Clash or sing-box config, or
/// `None` when it is neither.
pub fn config_links(body: &str) -> Option<Vec<String>> {
    let t = body.trim_start_matches('\u{feff}').trim();
    if t.starts_with('{') {
        let v: Value = serde_json::from_str(t).ok()?;
        let mut list: Vec<&Value> = Vec::new();
        for key in ["outbounds", "endpoints"] {
            list.extend(v[key].as_array().into_iter().flatten());
        }
        if list.is_empty() {
            return None;
        }
        return Some(list.into_iter().filter_map(singbox).collect());
    }
    if !t.lines().any(|l| l.trim_end() == "proxies:" || l.starts_with("proxies:")) {
        return None;
    }
    let v: Value = serde_yaml::from_str(t).ok()?;
    let list = v["proxies"].as_array()?;
    Some(list.iter().filter_map(clash).collect())
}

fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.trim().to_string(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        _ => String::new(),
    }
}

fn truthy(v: &Value) -> bool {
    matches!(v, Value::Bool(true)) || matches!(text(v).as_str(), "true" | "1")
}

/// A list given as an array or as one comma-separated string.
fn list(v: &Value) -> Vec<String> {
    match v {
        Value::Array(a) => a.iter().map(text).filter(|s| !s.is_empty()).collect(),
        _ => text(v).split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect(),
    }
}

/// The parts of a share link that differ between protocols.
#[derive(Default)]
struct Link {
    scheme: &'static str,
    user: String,
    host: String,
    port: String,
    query: Vec<(&'static str, String)>,
    name: String,
}

impl Link {
    fn set(&mut self, key: &'static str, value: impl Into<String>) {
        let value = value.into();
        if !value.is_empty() {
            self.query.push((key, value));
        }
    }

    fn build(self) -> Option<String> {
        if self.user.is_empty() || self.host.is_empty() || self.port.parse::<u16>().ok().filter(|p| *p > 0).is_none() {
            return None;
        }
        let host = if self.host.contains(':') { format!("[{}]", self.host) } else { self.host };
        let query = self
            .query
            .iter()
            .map(|(k, v)| format!("{k}={}", utf8_percent_encode(v, PART)))
            .collect::<Vec<_>>()
            .join("&");
        let mut out = format!("{}://{}@{host}:{}", self.scheme, self.user, self.port);
        if !query.is_empty() {
            out = format!("{out}?{query}");
        }
        if !self.name.is_empty() {
            out = format!("{out}#{}", utf8_percent_encode(&self.name, PART));
        }
        Some(out)
    }
}

fn enc(s: &str) -> String {
    utf8_percent_encode(s, PART).to_string()
}

/// Shadowsocks in the SIP002 form: base64 of `method:password`.
fn ss(method: &str, password: &str, host: &str, port: &str, name: &str) -> Option<String> {
    if method.is_empty() || password.is_empty() {
        return None;
    }
    Link {
        scheme: "ss",
        user: enc(&STANDARD.encode(format!("{method}:{password}"))),
        host: host.into(),
        port: port.into(),
        name: name.into(),
        ..Link::default()
    }
    .build()
}

/// VMess has no URL form: its link is base64 JSON.
#[allow(clippy::too_many_arguments)]
fn vmess(name: &str, host: &str, port: &str, id: &str, aid: &str, net: &str, tls: bool, sni: &str, fp: &str, alpn: &str, h: &str, path: &str) -> Option<String> {
    if id.is_empty() || host.is_empty() || port.is_empty() {
        return None;
    }
    let v = json!({
        "v": "2", "ps": name, "add": host, "port": port, "id": id, "aid": if aid.is_empty() { "0" } else { aid },
        "scy": "auto", "net": net, "type": "none", "host": h, "path": path,
        "tls": if tls { "tls" } else { "" }, "sni": sni, "fp": fp, "alpn": alpn,
    });
    Some(format!("vmess://{}", STANDARD.encode(v.to_string())))
}

/// Transports Xray runs, by the names Clash and sing-box use.
fn transport(kind: &str) -> Option<&'static str> {
    match kind {
        "" | "tcp" => Some("tcp"),
        "ws" => Some("ws"),
        "grpc" => Some("grpc"),
        "httpupgrade" => Some("httpupgrade"),
        "xhttp" => Some("xhttp"),
        _ => None,
    }
}

fn clash(p: &Value) -> Option<String> {
    let kind = text(&p["type"]).to_lowercase();
    let name = text(&p["name"]);
    let host = text(&p["server"]);
    let port = text(&p["port"]);
    let sni = [&p["servername"], &p["sni"]].into_iter().map(text).find(|s| !s.is_empty()).unwrap_or_default();
    let fp = text(&p["client-fingerprint"]);
    let alpn = list(&p["alpn"]).join(",");
    let net = transport(&text(&p["network"]).to_lowercase())?;
    let (h, path, service) = match net {
        "ws" | "httpupgrade" => {
            let o = if net == "ws" { &p["ws-opts"] } else { &p["http-upgrade-opts"] };
            let h = [&o["headers"]["Host"], &o["headers"]["host"], &o["host"]].into_iter().map(text).find(|s| !s.is_empty()).unwrap_or_default();
            (h, text(&o["path"]), String::new())
        }
        "grpc" => (String::new(), String::new(), text(&p["grpc-opts"]["grpc-service-name"])),
        "xhttp" => (text(&p["xhttp-opts"]["host"]), text(&p["xhttp-opts"]["path"]), String::new()),
        _ => Default::default(),
    };
    let reality = &p["reality-opts"];
    let tls = truthy(&p["tls"]) || reality.is_object();
    match kind.as_str() {
        "ss" | "shadowsocks" => ss(&text(&p["cipher"]), &text(&p["password"]), &host, &port, &name),
        "vmess" => vmess(&name, &host, &port, &text(&p["uuid"]), &text(&p["alterId"]), net, tls, &sni, &fp, &alpn, &h, if net == "grpc" { &service } else { &path }),
        "vless" | "trojan" => {
            let user = if kind == "vless" { text(&p["uuid"]) } else { text(&p["password"]) };
            let mut l = Link { scheme: if kind == "vless" { "vless" } else { "trojan" }, user: enc(&user), host, port, name, ..Link::default() };
            l.set("type", net);
            l.set("security", if reality.is_object() { "reality" } else if tls || kind == "trojan" { "tls" } else { "none" });
            l.set("encryption", if kind == "vless" { "none" } else { "" });
            l.set("flow", text(&p["flow"]));
            l.set("sni", sni);
            l.set("fp", fp);
            l.set("alpn", alpn);
            l.set("pbk", text(&reality["public-key"]));
            l.set("sid", text(&reality["short-id"]));
            l.set("host", h);
            l.set("path", path);
            l.set("serviceName", service);
            l.build()
        }
        "hysteria2" | "hy2" => {
            let mut l = Link { scheme: "hysteria2", user: enc(&text(&p["password"])), host, port, name, ..Link::default() };
            l.set("sni", sni);
            l.set("alpn", alpn);
            l.set("obfs", text(&p["obfs"]));
            l.set("obfs-password", text(&p["obfs-password"]));
            l.set("pinSHA256", text(&p["fingerprint"]));
            l.build()
        }
        "wireguard" => {
            let address: Vec<String> = [&p["ip"], &p["ipv6"]].into_iter().map(text).filter(|s| !s.is_empty()).collect();
            wireguard(
                &text(&p["private-key"]),
                &host,
                &port,
                &text(&p["public-key"]),
                &text(&p["pre-shared-key"]),
                &address,
                &list(&p["reserved"]),
                &text(&p["mtu"]),
                &name,
            )
        }
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
fn wireguard(private: &str, host: &str, port: &str, public: &str, psk: &str, address: &[String], reserved: &[String], mtu: &str, name: &str) -> Option<String> {
    if public.is_empty() || address.is_empty() {
        return None;
    }
    let mut l = Link { scheme: "wireguard", user: enc(private), host: host.into(), port: port.into(), name: name.into(), ..Link::default() };
    l.set("publickey", public);
    l.set("presharedkey", psk);
    l.set("address", address.join(","));
    l.set("reserved", reserved.join(","));
    l.set("mtu", mtu);
    l.build()
}

fn singbox(o: &Value) -> Option<String> {
    let kind = text(&o["type"]);
    let name = text(&o["tag"]);
    let host = text(&o["server"]);
    let port = text(&o["server_port"]);
    let t = &o["tls"];
    let tls = truthy(&t["enabled"]);
    let sni = text(&t["server_name"]);
    let fp = text(&t["utls"]["fingerprint"]);
    let alpn = list(&t["alpn"]).join(",");
    let reality = &t["reality"];
    let is_reality = truthy(&reality["enabled"]);
    let tr = &o["transport"];
    let net = transport(&text(&tr["type"]))?;
    let h = match &tr["headers"]["Host"] {
        Value::Null => text(&tr["host"]),
        v => list(v).first().cloned().unwrap_or_default(),
    };
    let path = text(&tr["path"]);
    let service = text(&tr["service_name"]);
    match kind.as_str() {
        "shadowsocks" => ss(&text(&o["method"]), &text(&o["password"]), &host, &port, &name),
        "vmess" => vmess(&name, &host, &port, &text(&o["uuid"]), &text(&o["alter_id"]), net, tls, &sni, &fp, &alpn, &h, if net == "grpc" { &service } else { &path }),
        "vless" | "trojan" => {
            let user = if kind == "vless" { text(&o["uuid"]) } else { text(&o["password"]) };
            let mut l = Link { scheme: if kind == "vless" { "vless" } else { "trojan" }, user: enc(&user), host, port, name, ..Link::default() };
            l.set("type", net);
            l.set("security", if is_reality { "reality" } else if tls { "tls" } else { "none" });
            l.set("encryption", if kind == "vless" { "none" } else { "" });
            l.set("flow", text(&o["flow"]));
            l.set("sni", sni);
            l.set("fp", fp);
            l.set("alpn", alpn);
            l.set("pbk", text(&reality["public_key"]));
            l.set("sid", text(&reality["short_id"]));
            l.set("host", h);
            l.set("path", path);
            l.set("serviceName", service);
            l.build()
        }
        "hysteria2" => {
            let mut l = Link { scheme: "hysteria2", user: enc(&text(&o["password"])), host, port, name, ..Link::default() };
            l.set("sni", sni);
            l.set("alpn", alpn);
            if text(&o["obfs"]["type"]) == "salamander" {
                l.set("obfs", "salamander");
                l.set("obfs-password", text(&o["obfs"]["password"]));
            }
            l.build()
        }
        "wireguard" => {
            // Old outbound form, or the 1.11+ endpoint with a peers list.
            let peer = o["peers"].as_array().and_then(|p| p.first()).unwrap_or(o);
            let (host, port) = match peer["address"].as_str() {
                Some(a) if !std::ptr::eq(peer, o) => (a.to_string(), text(&peer["port"])),
                _ => (host, port),
            };
            let public = [&peer["public_key"], &peer["peer_public_key"]].into_iter().map(text).find(|s| !s.is_empty()).unwrap_or_default();
            let address = [list(&o["address"]), list(&o["local_address"])].concat();
            wireguard(
                &text(&o["private_key"]),
                &host,
                &port,
                &public,
                &text(&peer["pre_shared_key"]),
                &address,
                &list(&peer["reserved"]),
                &text(&o["mtu"]),
                &name,
            )
        }
        _ => None,
    }
}
