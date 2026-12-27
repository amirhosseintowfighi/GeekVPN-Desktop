//! Keeping a connection alive without the customer: when to look again,
//! and when a run of misses means it is time to recover.

use std::time::Duration;

/// Something that makes a stale connection likely.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    Woke,
    NetworkChanged,
}

/// Why a recovery started, for the log and the notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    Woke,
    NetworkChanged,
    Misses,
}

impl Why {
    pub fn when(self) -> &'static str {
        match self {
            Why::Woke => "بعد از بیدار شدن کامپیوتر،",
            Why::NetworkChanged => "بعد از عوض شدن شبکه،",
            Why::Misses => "در بررسی دوره‌ای،",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Fine,
    /// One miss can be a blip: look again soon before acting.
    LookAgain,
    Recover(Why),
}

#[derive(Debug, Default)]
pub struct Health {
    misses: u32,
    pending: Option<Event>,
}

impl Health {
    pub fn event(&mut self, e: Event) {
        self.pending = Some(e);
    }

    pub fn on_check(&mut self, answered: bool) -> Verdict {
        if answered {
            *self = Self::default();
            return Verdict::Fine;
        }
        self.misses += 1;
        let why = match self.pending.take() {
            Some(Event::Woke) => Some(Why::Woke),
            Some(Event::NetworkChanged) => Some(Why::NetworkChanged),
            None if self.misses >= 2 => Some(Why::Misses),
            None => None,
        };
        match why {
            Some(w) => {
                self.misses = 0;
                Verdict::Recover(w)
            }
            None => Verdict::LookAgain,
        }
    }
}

/// A one-second tick that arrives much later than that: the machine slept.
pub fn slept(gap: Duration) -> bool {
    gap > Duration::from_secs(10)
}

/// A real move to another network. Losing the network altogether is not a
/// change (the checks see it), nor is the first look.
pub fn network_changed(before: Option<&str>, now: &str) -> bool {
    matches!(before, Some(b) if b != now && now != "other" && b != "other")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_misses_or_a_miss_after_an_event_recover() {
        let mut h = Health::default();
        assert_eq!(h.on_check(false), Verdict::LookAgain);
        assert_eq!(h.on_check(false), Verdict::Recover(Why::Misses));
        assert_eq!(h.on_check(false), Verdict::LookAgain, "the count starts over after a recovery");
        assert_eq!(h.on_check(true), Verdict::Fine);
        h.event(Event::Woke);
        assert_eq!(h.on_check(false), Verdict::Recover(Why::Woke));
        h.event(Event::NetworkChanged);
        assert_eq!(h.on_check(true), Verdict::Fine, "an answer after the event clears it");
        assert_eq!(h.on_check(false), Verdict::LookAgain);
    }

    #[test]
    fn sleep_and_network_changes() {
        assert!(!slept(Duration::from_millis(1500)));
        assert!(slept(Duration::from_secs(40)));
        assert!(!network_changed(None, "net:a"));
        assert!(!network_changed(Some("net:a"), "net:a"));
        assert!(network_changed(Some("net:a"), "net:b"));
        assert!(!network_changed(Some("net:a"), "other"));
        assert!(!network_changed(Some("other"), "net:a"));
    }
}
