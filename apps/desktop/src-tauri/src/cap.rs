//! «سقف مصرف»: a daily or monthly limit on this computer's VPN traffic
//! (the Android app's data cap). It reads the same book as «مصرف روزانه»:
//! at 80% a notification, at the limit another, and, when the customer
//! asked for it, the connection ends and stays off until the period turns
//! over or the limit is raised.

use std::time::Duration;

use chrono::{Datelike, Local, NaiveDate};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, State};

use crate::desktop::notify;
use crate::history::End;
use crate::servers::ServersState;
use crate::store::Persisted;
use crate::tunnel::TunnelState;

const EVERY: Duration = Duration::from_secs(5);
const MIB: u64 = 1024 * 1024;
/// 10 TB: anything above is a typo.
const MAX_MIB: u64 = 10 * 1024 * 1024;
const WARN_AT: f64 = 0.8;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Period {
    #[default]
    Daily,
    /// The calendar month, by this computer's clock.
    Monthly,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DataCap {
    pub on: bool,
    pub period: Period,
    pub limit_mib: u64,
    /// Disconnect at the limit (otherwise only tell).
    pub stop: bool,
}

impl Default for DataCap {
    fn default() -> Self {
        Self { on: false, period: Period::Daily, limit_mib: 1024, stop: true }
    }
}

/// Which notifications this period already had, so each comes once.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CapMarks {
    pub period: String,
    pub warned: bool,
    pub reached: bool,
}

pub fn period_start(p: Period, today: NaiveDate) -> NaiveDate {
    match p {
        Period::Daily => today,
        Period::Monthly => today.with_day(1).unwrap_or(today),
    }
}

fn period_key(p: Period, today: NaiveDate) -> String {
    match p {
        Period::Daily => today.to_string(),
        Period::Monthly => today.format("%Y-%m").to_string(),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Level {
    Fine,
    Warn,
    Reached,
}

pub fn level(used: u64, limit_mib: u64) -> Level {
    let limit = limit_mib.saturating_mul(MIB);
    if limit == 0 {
        return Level::Fine;
    }
    if used >= limit {
        Level::Reached
    } else if used as f64 >= limit as f64 * WARN_AT {
        Level::Warn
    } else {
        Level::Fine
    }
}

fn period_fa(p: Period) -> &'static str {
    match p {
        Period::Daily => "روزانه",
        Period::Monthly => "ماهانه",
    }
}

fn size_fa(mib: u64) -> String {
    let s = if mib >= 1024 && mib.is_multiple_of(1024) {
        format!("{} گیگ", mib / 1024)
    } else if mib >= 1024 {
        format!("{:.1} گیگ", mib as f64 / 1024.0)
    } else {
        format!("{mib} مگ")
    };
    s.chars().map(|c| c.to_digit(10).map(|d| char::from_u32(0x06F0 + d).unwrap_or(c)).unwrap_or(c)).collect()
}

/// Why a connect is refused right now, if it is: the cap is full and set
/// to stop the VPN.
pub fn blocked(data: &Persisted, used: u64) -> Option<String> {
    let c = &data.data_cap;
    (c.on && c.stop && level(used, c.limit_mib) == Level::Reached).then(|| {
        let until = match c.period {
            Period::Daily => "تا فردا",
            Period::Monthly => "تا اول ماه بعد",
        };
        format!(
            "سقف مصرف {} ({}) پر شده و VPN {until} وصل نمی‌شود. برای وصل شدن، سقف را در «مصرف داده» بالا ببر یا خاموش کن.",
            period_fa(c.period),
            size_fa(c.limit_mib)
        )
    })
}

/// Bytes used in the cap's current period.
pub fn used(state: &ServersState, p: Period) -> u64 {
    state.tunnel.usage.bytes_since(period_start(p, Local::now().date_naive()))
}

pub fn watch(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(EVERY).await;
            check(&app).await;
        }
    });
}

async fn check(app: &AppHandle) {
    let state = app.state::<ServersState>();
    if !matches!(*state.tunnel.state.lock().await, TunnelState::On { .. }) {
        return;
    }
    let today = Local::now().date_naive();
    let (cap, level, first) = {
        let mut store = state.store.lock().await;
        let cap = store.data.data_cap.clone();
        if !cap.on {
            return;
        }
        let used = state.tunnel.usage.bytes_since(period_start(cap.period, today));
        let lv = level(used, cap.limit_mib);
        let key = period_key(cap.period, today);
        let marks = &mut store.data.cap_marks;
        if marks.period != key {
            *marks = CapMarks { period: key, ..Default::default() };
        }
        let first = match lv {
            Level::Fine => false,
            Level::Warn => !std::mem::replace(&mut marks.warned, true),
            Level::Reached => {
                marks.warned = true;
                !std::mem::replace(&mut marks.reached, true)
            }
        };
        if first {
            let _ = store.save();
        }
        (cap, lv, first)
    };
    match level {
        Level::Fine => {}
        Level::Warn if first => notify(app, "سقف مصرف نزدیک است", &format!("۸۰٪ سقف مصرف {} ({}) پر شده است.", period_fa(cap.period), size_fa(cap.limit_mib))),
        Level::Warn => {}
        Level::Reached => {
            if first {
                let tail = if cap.stop { " و VPN قطع شد." } else { "." };
                notify(app, "سقف مصرف پر شد", &format!("سقف مصرف {} ({}) پر شد{tail}", period_fa(cap.period), size_fa(cap.limit_mib)));
            }
            if cap.stop {
                state.tunnel.disconnect_for(app, End::Cap).await;
            }
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CapView {
    cap: DataCap,
    used_bytes: u64,
    limit_bytes: u64,
    /// `YYYY-MM-DD`, the period's first day.
    period_start: String,
}

fn view(state: &ServersState, cap: DataCap) -> CapView {
    let start = period_start(cap.period, Local::now().date_naive());
    CapView {
        used_bytes: state.tunnel.usage.bytes_since(start),
        limit_bytes: cap.limit_mib.saturating_mul(MIB),
        period_start: start.to_string(),
        cap,
    }
}

#[tauri::command]
pub async fn cap_view(state: State<'_, ServersState>) -> Result<CapView, String> {
    let cap = state.store.lock().await.data.data_cap.clone();
    Ok(view(&state, cap))
}

#[tauri::command]
pub async fn cap_set(state: State<'_, ServersState>, cap: DataCap) -> Result<CapView, String> {
    if cap.limit_mib == 0 || cap.limit_mib > MAX_MIB {
        return Err("سقف باید بیشتر از صفر و کمتر از ۱۰ ترابایت باشد.".into());
    }
    {
        let mut store = state.store.lock().await;
        store.data.data_cap = cap.clone();
        // A new limit is a new start: its notifications come again.
        store.data.cap_marks = CapMarks::default();
        store.save()?;
    }
    Ok(view(&state, cap))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(s: &str) -> NaiveDate {
        s.parse().unwrap()
    }

    #[test]
    fn levels() {
        assert_eq!(level(0, 1024), Level::Fine);
        assert_eq!(level(800 * MIB, 1000), Level::Warn);
        assert_eq!(level(1000 * MIB, 1000), Level::Reached);
        assert_eq!(level(5, 0), Level::Fine);
    }

    #[test]
    fn periods() {
        assert_eq!(period_start(Period::Monthly, day("2026-11-29")), day("2026-11-01"));
        assert_eq!(period_start(Period::Daily, day("2026-11-29")), day("2026-11-29"));
        assert_eq!(period_key(Period::Monthly, day("2026-11-29")), "2026-11");
    }

    #[test]
    fn refuses_only_a_full_cap_that_stops() {
        let mut d = Persisted { data_cap: DataCap { on: true, period: Period::Daily, limit_mib: 1024, stop: true }, ..Default::default() };
        assert!(blocked(&d, 1024 * MIB).is_some_and(|m| m.contains("۱ گیگ")));
        assert!(blocked(&d, 10).is_none());
        d.data_cap.stop = false;
        assert!(blocked(&d, 1024 * MIB).is_none());
        d.data_cap = DataCap { on: false, ..DataCap::default() };
        assert!(blocked(&d, u64::MAX).is_none());
        assert_eq!(size_fa(1536), "۱.۵ گیگ");
        assert_eq!(size_fa(500), "۵۰۰ مگ");
    }
}
