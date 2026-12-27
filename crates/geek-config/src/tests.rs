use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use serde_json::json;

use crate::*;

const VLESS_WS_TLS: &str = "vless://b831381d-6324-4d53-ad4f-8cda48b30811@cdn.example.com:443?encryption=none&security=tls&sni=cdn.example.com&fp=chrome&type=ws&host=cdn.example.com&path=%2Fws%3Fed%3D2048#%F0%9F%87%A9%F0%9F%87%AA%20Germany";

#[test]
fn vless_ws_tls() {
    let s = Server::parse(VLESS_WS_TLS).unwrap();
    assert_eq!(s.protocol, Protocol::Vless);
    assert_eq!((s.address.as_str(), s.port), ("cdn.example.com", 443));
    assert_eq!((s.network.as_str(), s.security.as_str()), ("ws", "tls"));
    assert_eq!(s.path, "/ws?ed=2048");
    assert_eq!(s.name, "🇩🇪 Germany");
    assert!(s.cdn_fronted());

    let o = s.outbound("proxy", Some("104.16.1.1"));
    assert_eq!(o["settings"]["vnext"][0]["address"], "104.16.1.1");
    assert_eq!(o["settings"]["vnext"][0]["users"][0]["id"], "b831381d-6324-4d53-ad4f-8cda48b30811");
    // The clean IP replaces the address only; SNI and Host keep the domain.
    assert_eq!(o["streamSettings"]["tlsSettings"]["serverName"], "cdn.example.com");
    assert_eq!(o["streamSettings"]["wsSettings"]["host"], "cdn.example.com");
    assert_eq!(o["streamSettings"]["tlsSettings"]["fingerprint"], "chrome");
}

#[test]
fn vless_reality_and_plain_tunnel() {
    let r = Server::parse("vless://u@1.2.3.4:8443?security=reality&sni=www.microsoft.com&pbk=PUBKEY&sid=ab12&flow=xtls-rprx-vision&type=tcp#r").unwrap();
    let o = r.outbound("proxy", None);
    assert_eq!(o["streamSettings"]["realitySettings"]["publicKey"], "PUBKEY");
    assert_eq!(o["streamSettings"]["realitySettings"]["fingerprint"], "chrome");
    assert_eq!(o["settings"]["vnext"][0]["users"][0]["flow"], "xtls-rprx-vision");
    assert!(!r.cdn_fronted());

    // A tunnel service: plain VLESS over ws on a Cloudflare HTTP port.
    let t = Server::parse("vless://u@t.example.com:2086?type=ws&host=t.example.com&path=%2F#tunnel").unwrap();
    assert_eq!(t.security, "none");
    assert!(t.sni.is_empty());
    assert!(!t.cdn_fronted());
}

#[test]
fn vmess_v2_json_with_string_numbers() {
    let body = json!({"v":"2","ps":"vm","add":"v.example.com","port":"443","id":"uuid-1","aid":"0","scy":"auto",
                       "net":"grpc","type":"none","host":"","path":"svc","tls":"tls","sni":"","fp":"firefox"});
    let link = format!("vmess://{}", STANDARD.encode(body.to_string()));
    let s = Server::parse(&link).unwrap();
    assert_eq!((s.port, s.network.as_str(), s.sni.as_str()), (443, "grpc", "v.example.com"));
    let o = s.outbound("proxy", None);
    assert_eq!(o["streamSettings"]["grpcSettings"]["serviceName"], "svc");
    assert_eq!(o["settings"]["vnext"][0]["users"][0]["security"], "auto");
}

#[test]
fn trojan_defaults_to_tls() {
    let s = Server::parse("trojan://secret@t.example.com:443#t").unwrap();
    assert_eq!((s.security.as_str(), s.sni.as_str()), ("tls", "t.example.com"));
    assert_eq!(s.outbound("p", None)["settings"]["servers"][0]["password"], "secret");
}

#[test]
fn shadowsocks_both_formats() {
    let sip002 = format!("ss://{}@s.example.com:8388#ss", STANDARD.encode("aes-256-gcm:pw"));
    let legacy = format!("ss://{}#ss", STANDARD.encode("chacha20-ietf-poly1305:pw@s.example.com:8388"));
    for l in [sip002, legacy] {
        let s = Server::parse(&l).unwrap();
        assert_eq!((s.address.as_str(), s.port), ("s.example.com", 8388));
        assert_eq!(s.outbound("p", None)["settings"]["servers"][0]["password"], "pw");
    }
}

#[test]
fn rejects_what_it_cannot_run() {
    assert_eq!(Server::parse("tuic://x@h:1"), Err(LinkError::Unsupported));
    assert!(Server::parse("vless://@h:443").is_err());
    assert!(Server::parse("vmess://not-base64!").is_err());
}

#[test]
fn ids_are_stable_and_distinct() {
    let a = Server::parse(VLESS_WS_TLS).unwrap();
    assert_eq!(a.id, Server::parse(&format!("  {VLESS_WS_TLS}\n")).unwrap().id);
    assert_ne!(a.id, Server::parse("trojan://secret@t.example.com:443#t").unwrap().id);
}

#[test]
fn subscription_bodies_plain_or_base64_skip_unknown_lines() {
    let lines = format!("{VLESS_WS_TLS}\ntuic://x@h:1\ntrojan://secret@t.example.com:443#t\n");
    assert_eq!(parse_subscription(&lines).len(), 2);
    let wrapped = STANDARD.encode(&lines);
    // Some panels wrap base64 at 76 columns.
    let folded: String = wrapped.as_bytes().chunks(76).map(|c| format!("{}\n", std::str::from_utf8(c).unwrap())).collect();
    assert_eq!(parse_subscription(&folded).len(), 2);
    assert!(parse_subscription("garbage").is_empty());
}

#[test]
fn smart_route_is_v2rayngs_white_iran() {
    let s = Server::parse(VLESS_WS_TLS).unwrap();
    let c = client_config(&s, None, Route::Smart, &[], LocalPorts { socks: 10808, http: 10809 });
    let rules = c["routing"]["rules"].as_array().unwrap();
    assert!(rules.iter().any(|r| r["domain"] == json!(["domain:ir", "geosite:category-ir"]) && r["outboundTag"] == "direct"));
    assert!(rules.iter().any(|r| r["ip"] == json!(["geoip:ir"])));
    assert!(rules.iter().any(|r| r["network"] == "udp" && r["port"] == "443" && r["outboundTag"] == "block"));
    assert_eq!(c["inbounds"][0]["listen"], "127.0.0.1");
    assert_eq!(c["inbounds"][1]["port"], 10809);
    assert_eq!(c["outbounds"][0]["tag"], "proxy");

    let direct = client_config(&s, None, Route::Direct, &[], LocalPorts { socks: 1, http: 2 });
    assert_eq!(direct["routing"]["rules"][0]["outboundTag"], "direct");

    // The customer's own rules come first: first match wins in Xray.
    let mine = [CustomRule { value: "example.org".into(), action: RuleAction::Proxy }];
    let c = client_config(&s, None, Route::Direct, &mine, LocalPorts { socks: 1, http: 2 });
    assert_eq!(c["routing"]["rules"][0]["domain"], json!(["domain:example.org"]));
    assert_eq!(c["routing"]["rules"][0]["outboundTag"], "proxy");
}

#[test]
fn tun_puts_the_customers_rules_after_the_engine_and_the_apps() {
    let mut spec = tun_spec(Route::Smart, AppRouting::default());
    spec.rules = vec![CustomRule { value: "digikala.com".into(), action: RuleAction::Proxy }];
    let c = tun_config(&spec, &host(true));
    let rules = c["route"]["rules"].as_array().unwrap();
    let mine = rules.iter().position(|r| r["domain_suffix"] == json!(["digikala.com"])).unwrap();
    let engine = rules.iter().position(|r| r.get("process_path").is_some()).unwrap();
    let iran = rules.iter().position(|r| r["rule_set"] == "iran").unwrap();
    assert!(engine < mine && mine < iran, "before Smart's Iran rules, so a customer can send an Iranian site through the VPN");
    assert_eq!(rules[mine]["outbound"], "proxy");
    assert!(c["dns"]["rules"].as_array().unwrap().iter().any(|r| r["domain_suffix"] == json!(["digikala.com"]) && r["server"] == "remote"));
}

fn tun_spec(route: Route, apps: AppRouting) -> TunSpec {
    TunSpec {
        upstream: Upstream { port: 20808, username: "u".into(), password: "p".into() },
        route,
        direct: RuleLists { domain_suffix: vec!["ir".into()], ip_cidr: vec!["2.144.0.0/14".into()], ..Default::default() },
        apps,
        core_paths: vec!["/opt/GeekVPN/geekcore".into()],
        rules: vec![],
        bypass: vec![],
        dns: String::new(),
        block_ipv6: false,
        sites: Default::default(),
    }
}

fn host(ipv6: bool) -> TunHost {
    TunHost { interface: Some("geekvpn0".into()), ipv6, clash_port: 29090, clash_secret: "s".into(), mark: Some(LINUX_MARK) }
}

/// Where a rule sends matching traffic, found by what it matches on.
fn outbound_for<'a>(c: &'a serde_json::Value, key: &str) -> Vec<&'a serde_json::Value> {
    c["route"]["rules"].as_array().unwrap().iter().filter(|r| r.get(key).is_some()).collect()
}

#[test]
fn tun_sends_the_engine_itself_direct_before_anything_else() {
    let c = tun_config(&tun_spec(Route::Global, AppRouting::default()), &host(true));
    let rules = c["route"]["rules"].as_array().unwrap();
    // sniff, DNS hijack, then the engine: its connections to the server
    // must never re-enter the tunnel.
    assert_eq!(rules[1]["action"], "hijack-dns");
    assert_eq!(rules[2]["process_path"], json!(["/opt/GeekVPN/geekcore"]));
    assert_eq!(rules[2]["outbound"], "direct");
    assert_eq!(c["dns"]["rules"][0]["server"], "local");
    assert_eq!(c["route"]["final"], "proxy");
    assert_eq!(c["route"]["default_mark"], LINUX_MARK);
    assert_eq!(c["outbounds"][0]["username"], "u");
    assert_eq!(c["experimental"]["clash_api"]["external_controller"], "127.0.0.1:29090");
    // Global has no Iran list.
    assert!(outbound_for(&c, "rule_set").is_empty());
}

#[test]
fn tun_smart_routes_iran_direct_like_xray() {
    let c = tun_config(&tun_spec(Route::Smart, AppRouting::default()), &host(true));
    assert_eq!(outbound_for(&c, "rule_set")[0]["outbound"], "direct");
    let set = &c["route"]["rule_set"][0];
    assert_eq!(set["type"], "inline");
    assert_eq!(set["rules"][0]["domain_suffix"], json!(["ir"]));
    assert_eq!(set["rules"][1]["ip_cidr"], json!(["2.144.0.0/14"]));
    assert!(c["route"]["rules"].as_array().unwrap().iter().any(|r| r["network"] == "udp" && r["port"] == 443 && r["action"] == "reject"));
    assert!(c["dns"]["rules"].as_array().unwrap().iter().any(|r| r["rule_set"] == "iran" && r["server"] == "local"));
    assert_eq!(c["dns"]["final"], "remote");

    let direct = tun_config(&tun_spec(Route::Direct, AppRouting::default()), &host(true));
    assert_eq!(direct["route"]["final"], "direct");
    assert_eq!(direct["dns"]["final"], "local");
}

#[test]
fn tun_app_modes() {
    let apps = |mode| AppRouting { mode, paths: vec!["/usr/bin/telegram-desktop".into()] };
    let bypass = tun_config(&tun_spec(Route::Global, apps(AppMode::Bypass)), &host(true));
    let r = outbound_for(&bypass, "process_path");
    assert_eq!((r[1]["process_path"][0].as_str(), r[1]["outbound"].as_str(), r[1].get("invert")), (Some("/usr/bin/telegram-desktop"), Some("direct"), None));

    let only = tun_config(&tun_spec(Route::Global, apps(AppMode::Only)), &host(true));
    let r = outbound_for(&only, "process_path");
    assert_eq!((r[1]["invert"].as_bool(), r[1]["outbound"].as_str()), (Some(true), Some("direct")));

    // "Only these apps" with no apps would send everything direct.
    let empty = tun_config(&tun_spec(Route::Global, AppRouting { mode: AppMode::Only, paths: vec![] }), &host(true));
    assert_eq!(outbound_for(&empty, "process_path").len(), 1);
}

#[test]
fn tun_without_ipv6_skips_what_sing_box_would_refuse() {
    let c = tun_config(&tun_spec(Route::Global, AppRouting::default()), &host(false));
    assert_eq!(c["inbounds"][0]["address"], json!(["172.19.0.1/30"]));
    assert_eq!(c["inbounds"][0]["strict_route"], false);
    let with = tun_config(&tun_spec(Route::Global, AppRouting::default()), &host(true));
    assert_eq!(with["inbounds"][0]["strict_route"], true);
}

#[test]
fn tun_upstream_is_locked_and_sends_everything_to_the_server() {
    let s = Server::parse(VLESS_WS_TLS).unwrap();
    let up = Upstream { port: 20808, username: "u".into(), password: "p".into() };
    let c = tun_upstream_config(&s, None, &up);
    assert_eq!(c["inbounds"].as_array().unwrap().len(), 1);
    assert_eq!(c["inbounds"][0]["settings"]["auth"], "password");
    assert_eq!(c["inbounds"][0]["settings"]["accounts"][0]["pass"], "p");
    assert_eq!(c["routing"]["rules"][0]["outboundTag"], "proxy");
}

#[test]
fn windows_tun_keeps_block_rules() {
    use crate::{CustomRule, RuleAction};
    let s = Server::parse(VLESS_WS_TLS).unwrap();
    let up = Upstream { port: 1, username: "u".into(), password: "p".into() };
    let rules = vec![
        CustomRule { value: "ads.example".into(), action: RuleAction::Block },
        CustomRule { value: "bank.ir".into(), action: RuleAction::Direct },
    ];
    let c = with_block_rules(tun_upstream_config(&s, None, &up), &rules);
    let r = c["routing"]["rules"].as_array().unwrap();
    assert_eq!(r.len(), 2, "the block rule and the catch-all; direct can't apply");
    assert_eq!(r[0]["outboundTag"], "block");
    assert_eq!(r[1]["outboundTag"], "proxy");
    assert!(c["outbounds"].as_array().unwrap().iter().any(|o| o["tag"] == "block"));
    let plain = with_block_rules(tun_upstream_config(&s, None, &up), &rules[1..]);
    assert_eq!(plain, tun_upstream_config(&s, None, &up));
}

#[test]
fn tun_takes_the_chosen_resolver_and_can_refuse_ipv6() {
    let mut spec = tun_spec(Route::Global, AppRouting::default());
    spec.dns = "9.9.9.9".into();
    spec.block_ipv6 = true;
    let c = tun_config(&spec, &host(true));
    assert_eq!(c["dns"]["servers"][0]["server"], "9.9.9.9");
    assert_eq!(c["dns"]["strategy"], "ipv4_only");
    let rules = c["route"]["rules"].as_array().unwrap();
    assert_eq!(rules[1]["action"], "hijack-dns");
    assert_eq!(rules[2], json!({ "ip_version": 6, "action": "reject" }));
    // Not an address: Cloudflare, as before.
    spec.dns = "x; rm".into();
    assert_eq!(tun_config(&spec, &host(true))["dns"]["servers"][0]["server"], "1.1.1.1");
}

#[test]
fn windows_tun_routes_in_the_core_when_the_card_is_known() {
    use crate::{CustomRule, RuleAction};
    let s = Server::parse(VLESS_WS_TLS).unwrap();
    let up = Upstream { port: 1, username: "u".into(), password: "p".into() };
    let rules = vec![CustomRule { value: "bank.ir".into(), action: RuleAction::Direct }];
    let c = windows_tun_config(&s, None, &up, Route::Smart, &rules, Some("Wi-Fi"));
    let r = c["routing"]["rules"].as_array().unwrap();
    assert_eq!(r[0]["domain"][0], "domain:bank.ir");
    assert!(r.iter().any(|x| x["ip"] == json!(["geoip:ir"]) && x["outboundTag"] == "direct"));
    assert_eq!(r.last().unwrap()["outboundTag"], "proxy");
    let direct = c["outbounds"].as_array().unwrap().iter().find(|o| o["tag"] == "direct").unwrap();
    assert_eq!(direct["streamSettings"]["sockopt"]["interface"], "Wi-Fi");
    // No card: nothing may go direct (it would loop into the TUN).
    let plain = windows_tun_config(&s, None, &up, Route::Smart, &rules, None);
    assert!(plain["outbounds"].as_array().unwrap().iter().all(|o| o["tag"] != "direct"));
    assert_eq!(plain["routing"]["rules"].as_array().unwrap().len(), 1);
}

#[test]
fn hysteria2_links() {
    let s = Server::parse("hysteria2://p%40ss@hy.example.com:8443/?sni=cdn.example.com&obfs=salamander&obfs-password=mask&pinSHA256=AB:CD:EF:01:23:45:67:89:AB:CD:EF:01:23:45:67:89:AB:CD:EF:01:23:45:67:89:AB:CD:EF:01:23:45:67:89#HY").unwrap();
    assert_eq!(s.protocol, Protocol::Hysteria2);
    assert_eq!((s.address.as_str(), s.port, s.name.as_str()), ("hy.example.com", 8443, "HY"));
    let o = s.outbound("proxy", None);
    assert_eq!(o["protocol"], "hysteria");
    assert_eq!(o["settings"]["version"], 2);
    assert_eq!(o["streamSettings"]["network"], "hysteria");
    assert_eq!(o["streamSettings"]["hysteriaSettings"]["auth"], "p@ss");
    assert_eq!(o["streamSettings"]["tlsSettings"]["serverName"], "cdn.example.com");
    assert_eq!(o["streamSettings"]["tlsSettings"]["alpn"][0], "h3");
    assert_eq!(o["streamSettings"]["tlsSettings"]["pinnedPeerCertSha256"], "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789");
    assert_eq!(o["streamSettings"]["finalmask"]["udp"][0]["type"], "salamander");
    assert_eq!(o["streamSettings"]["finalmask"]["udp"][0]["settings"]["password"], "mask");

    // hy2://, user:pass auth, port hopping.
    let h = Server::parse("hy2://user:pw@1.2.3.4:443,20000-30000?insecure=1#x").unwrap();
    assert_eq!((h.port, h.sni.as_str()), (443, "1.2.3.4"));
    let o = h.outbound("proxy", None);
    assert_eq!(o["streamSettings"]["hysteriaSettings"]["auth"], "user:pw");
    assert!(o["streamSettings"].get("finalmask").is_none());
    assert!(o["streamSettings"]["tlsSettings"].get("allowInsecure").is_none());
}

#[test]
fn tls_never_writes_allow_insecure_but_passes_pins() {
    let s = Server::parse("vless://id@example.com:443?security=tls&sni=a.com&allowInsecure=1&vcn=b.com&ech=AEX%2B#n").unwrap();
    let t = &s.outbound("proxy", None)["streamSettings"]["tlsSettings"];
    assert!(t.get("allowInsecure").is_none(), "Xray 26 refuses the whole config with it");
    assert_eq!(t["verifyPeerCertByName"], "b.com");
    assert_eq!(t["echConfigList"], "AEX+");
}

#[test]
fn hysteria_gets_no_fragment_or_mux() {
    let s = Server::parse("hysteria2://pw@h.example.com:443#x").unwrap();
    let mut c = crate::delay_config(&s, None);
    crate::Tuning { fragment: true, mux: true, ..crate::Tuning::default() }.apply(&mut c);
    assert!(c["outbounds"][0].get("mux").is_none());
    assert!(c["outbounds"][0]["streamSettings"].get("sockopt").is_none());
}


/// The server's outbound mentions every one of `parts`.
fn has(s: &Server, parts: &[&str]) {
    let o = s.outbound("proxy", None).to_string();
    for p in parts {
        assert!(o.contains(p), "{p} missing from {o}");
    }
}

#[test]
fn clash_yaml_config_imports_as_links() {
    let yaml = r#"
port: 7890
mode: rule
proxies:
  - name: "DE reality"
    type: vless
    server: de.example.com
    port: 443
    uuid: 11111111-2222-3333-4444-555555555555
    network: tcp
    tls: true
    flow: xtls-rprx-vision
    servername: www.microsoft.com
    client-fingerprint: chrome
    reality-opts:
      public-key: PBKEY
      short-id: ab12
  - name: ws vmess
    type: vmess
    server: 1.2.3.4
    port: 8080
    uuid: 11111111-2222-3333-4444-555555555555
    alterId: 0
    cipher: auto
    network: ws
    ws-opts:
      path: /ray
      headers:
        Host: cdn.example.com
  - {name: tro, type: trojan, server: t.example.com, port: 443, password: "p@ss", sni: t.example.com, network: grpc, grpc-opts: {grpc-service-name: gun}}
  - {name: shadow, type: ss, server: s.example.com, port: 8388, cipher: chacha20-ietf-poly1305, password: secret}
  - {name: hy, type: hysteria2, server: h.example.com, port: 8443, password: pw, obfs: salamander, obfs-password: ob}
  - {name: wg, type: wireguard, server: w.example.com, port: 51820, private-key: PRIV, public-key: PUB, ip: 10.0.0.2/32, mtu: 1280}
  - {name: unsupported, type: tuic, server: x.example.com, port: 1, uuid: u}
  - {name: h2, type: vless, server: x.example.com, port: 443, uuid: u, network: h2}
proxy-groups: []
"#;
    let servers = parse_subscription(yaml);
    let names: Vec<_> = servers.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["DE reality", "ws vmess", "tro", "shadow", "hy", "wg"]);
    let r = &servers[0];
    assert_eq!((r.security.as_str(), r.sni.as_str()), ("reality", "www.microsoft.com"));
    has(r, &["PBKEY", "ab12", "xtls-rprx-vision", "chrome"]);
    let v = &servers[1];
    assert_eq!((v.protocol, v.network.as_str(), v.path.as_str(), v.host.as_str()), (Protocol::Vmess, "ws", "/ray", "cdn.example.com"));
    has(&servers[2], &["p@ss", "gun"]);
    assert_eq!(servers[3].protocol, Protocol::Shadowsocks);
    has(&servers[4], &["salamander", "\"ob\""]);
    assert_eq!(servers[5].protocol, Protocol::WireGuard);
    has(&servers[5], &["1280", "PUB"]);
    // Every link reads back to the same server, and builds a config.
    for s in &servers {
        assert_eq!(Server::parse(&s.link).unwrap().address, s.address);
        s.outbound("proxy", None);
    }
}

#[test]
fn singbox_json_config_imports_as_links() {
    let json = r#"{
      "log": {"level": "warn"},
      "outbounds": [
        {"type": "vless", "tag": "sb-vless", "server": "v.example.com", "server_port": 443,
         "uuid": "11111111-2222-3333-4444-555555555555",
         "tls": {"enabled": true, "server_name": "v.example.com", "utls": {"enabled": true, "fingerprint": "firefox"}},
         "transport": {"type": "ws", "path": "/w", "headers": {"Host": "v.example.com"}}},
        {"type": "shadowsocks", "tag": "sb-ss", "server": "2001:db8::1", "server_port": 8388, "method": "aes-128-gcm", "password": "x"},
        {"type": "hysteria2", "tag": "sb-hy", "server": "h.example.com", "server_port": 443, "password": "pw",
         "obfs": {"type": "salamander", "password": "o"}, "tls": {"enabled": true, "server_name": "h.example.com"}},
        {"type": "direct", "tag": "direct"},
        {"type": "selector", "tag": "select", "outbounds": ["sb-vless"]}
      ],
      "endpoints": [
        {"type": "wireguard", "tag": "sb-wg", "address": ["10.0.0.2/32"], "private_key": "PRIV",
         "peers": [{"address": "w.example.com", "port": 51820, "public_key": "PUB", "reserved": [1, 2, 3]}]}
      ]
    }"#;
    let servers = parse_subscription(json);
    let names: Vec<_> = servers.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["sb-vless", "sb-ss", "sb-hy", "sb-wg"]);
    assert_eq!(servers[0].path, "/w");
    has(&servers[0], &["firefox"]);
    assert_eq!(servers[1].address, "2001:db8::1");
    has(&servers[2], &["salamander", "\"o\""]);
    assert_eq!(servers[3].address, "w.example.com");
    has(&servers[3], &["[1,2,3]", "PRIV"]);
}

#[test]
fn plain_text_is_not_taken_for_a_config() {
    assert!(parse_subscription("hello world").is_empty());
    assert!(parse_subscription("{\"not\": \"a config\"}").is_empty());
}

#[test]
fn geosite_rules_reach_both_engines() {
    use std::collections::BTreeMap;
    let rule = CustomRule { value: "geosite:category-ads-all".into(), action: RuleAction::Block };
    assert_eq!(parse_rule(" GeoSite:Category-Ads-All "), Ok(RuleTarget::Geosite("category-ads-all".into())));
    assert!(parse_rule("geosite:bad name").is_err());
    let x = crate::rules::xray_rules(std::slice::from_ref(&rule));
    assert_eq!(x[0]["domain"][0], "geosite:category-ads-all");
    assert_eq!(x[0]["outboundTag"], "block");
    // sing-box: the list's own entries; a list the file lacks is skipped.
    let mut sites = BTreeMap::new();
    sites.insert("category-ads-all".to_string(), RuleLists { domain_suffix: vec!["doubleclick.net".into()], ..Default::default() });
    let (route, dns) = crate::rules::singbox_rules(std::slice::from_ref(&rule), &sites);
    assert_eq!(route[0]["domain_suffix"][0], "doubleclick.net");
    assert_eq!(route[0]["action"], "reject");
    assert_eq!(dns[0]["rcode"], "NXDOMAIN");
    assert!(crate::rules::singbox_rules(&[rule], &BTreeMap::new()).0.is_empty());
}

#[test]
fn ads_list_is_in_the_shipped_geo_file() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../apps/desktop/src-tauri/resources/geo/geosite.dat");
    let Ok(file) = std::fs::read(path) else { return };
    let ads = crate::site_rules(&file, "category-ads-all").unwrap();
    assert!(ads.domain_suffix.len() + ads.domain.len() > 100);
}

#[test]
fn an_ip_override_keeps_the_name_in_host_and_authority() {
    // No host, no sni, no TLS: only the address names the server.
    let ws = Server::parse("vless://11111111-2222-3333-4444-555555555555@cdn.example.com:80?type=ws&path=%2Fw#ws").unwrap();
    let o = ws.outbound("proxy", Some("104.16.1.1"));
    assert_eq!(o["settings"]["vnext"][0]["address"], "104.16.1.1");
    assert_eq!(o["streamSettings"]["wsSettings"]["host"], "cdn.example.com");
    // gRPC: authority only when the address was swapped.
    let g = Server::parse("vless://11111111-2222-3333-4444-555555555555@g.example.com:443?type=grpc&security=tls&serviceName=svc&sni=front.example.com#g").unwrap();
    assert_eq!(g.outbound("proxy", Some("104.16.1.1"))["streamSettings"]["grpcSettings"]["authority"], "front.example.com");
    assert!(g.outbound("proxy", None)["streamSettings"]["grpcSettings"].get("authority").is_none());
    // A link that is already an IP has no name to keep.
    let ip = Server::parse("vless://11111111-2222-3333-4444-555555555555@5.6.7.8:80?type=ws#ip").unwrap();
    assert_eq!(ip.outbound("proxy", Some("5.6.7.8"))["streamSettings"]["wsSettings"]["host"], "");
    // An explicit host still wins.
    let h = Server::parse("vless://11111111-2222-3333-4444-555555555555@a.example.com:80?type=ws&host=b.example.com#h").unwrap();
    assert_eq!(h.outbound("proxy", Some("1.2.3.4"))["streamSettings"]["wsSettings"]["host"], "b.example.com");
}
