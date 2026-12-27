//! Servers from share links and subscriptions, the Xray configs the desktop
//! core runs, and the sing-box config of TUN mode. Pure: no I/O, so every
//! rule here is unit-tested.

mod cdn;
pub mod endpoint;
mod geo;
mod import;
mod link;
mod rules;
mod share;
mod tuning;
mod singbox;
mod xray;

pub use cdn::{
    is_domain, profile_key, rank, scan_config, verdict, CdnTarget, CfRanges, CleanIp, FailoverPolicy, FailoverThreshold, KEEP, STALE_AFTER_MS,
};
pub use geo::{iran_rules, site_rules, GeoError, RuleLists};
pub use link::{is_info_entry, parse_subscription, wgdashboard_conf, wgdashboard_share_api, wireguard_conf_to_link, LinkError, Protocol, Server};
pub use share::{LanShare, DEFAULT_LAN_PORT};
pub use tuning::{range_ok, Tuning, DEFAULT_DNS};
pub use rules::{display as rule_display, parse_rule, CustomRule, RuleAction, Target as RuleTarget, MAX_RULES};
pub use singbox::{tun_config, AppMode, AppRouting, TunHost, TunSpec, Upstream, LINUX_MARK};
pub use xray::{client_config, delay_config, tun_upstream_config, windows_tun_config, with_block_rules, LocalPorts, Route};

#[cfg(test)]
mod tests;
