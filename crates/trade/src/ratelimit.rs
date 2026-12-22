//! Client-side rate limiter driven by GGG's `X-Rate-Limit-*` response headers.
//!
//! Every response carries the rules it is subject to, e.g.
//!
//! ```text
//! X-Rate-Limit-Policy:   trade-search-request-limit
//! X-Rate-Limit-Rules:    Ip
//! X-Rate-Limit-Ip:       5:10:60,15:60:300,30:300:1800
//! X-Rate-Limit-Ip-State: 1:10:0,1:60:0,1:300:0
//! ```
//!
//! `max:period:penalty` means "at most `max` requests per `period` seconds, or you are locked
//! out for `penalty` seconds". We record our own request times and wait *before* a request
//! would exceed any rule, so a well-behaved overlay never gets locked out.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rule {
    pub max: u32,
    pub period: Duration,
    pub penalty: Duration,
}

/// Remaining budget under the tightest rule, for display ("Searches: 27/30 · 5 min").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    pub remaining: u32,
    pub max: u32,
    pub period: Duration,
}

#[derive(Debug, Default)]
pub struct Limiter {
    rules: Vec<Rule>,
    sent: VecDeque<Instant>,
    blocked_until: Option<Instant>,
    /// When the server last counted requests that were not ours: another tool or a browser
    /// tab is searching from this IP, unseen until our next response.
    foreign: Option<Instant>,
}

/// Safety margin: treat each rule as one request smaller than the server says.
const MARGIN: u32 = 1;

/// The requests of a window never sent: one, or a quarter of them while someone else searches
/// from this IP, whose requests between ours are invisible.
fn margin(rule: &Rule, shared: bool) -> u32 {
    if shared { MARGIN.max(rule.max / 4) } else { MARGIN }
}

impl Limiter {
    /// Until the first response arrives we assume conservative limits.
    pub fn new() -> Self {
        Self {
            rules: vec![Rule { max: 5, period: Duration::from_secs(10), penalty: Duration::from_secs(60) }],
            ..Self::default()
        }
    }

    /// How long to wait before the next request is allowed (zero = go now).
    pub fn delay(&mut self, now: Instant) -> Duration {
        if let Some(until) = self.blocked_until {
            if until > now {
                return until - now;
            }
            self.blocked_until = None;
        }
        self.prune(now);
        let mut wait = Duration::ZERO;
        let shared = self.shared(now);
        for rule in &self.rules {
            let allowed = rule.max.saturating_sub(margin(rule, shared)).max(1) as usize;
            let in_window: Vec<_> = self.sent.iter().filter(|t| now - **t < rule.period).collect();
            if in_window.len() >= allowed {
                // Wait until enough old requests leave the window.
                let oldest_needed = in_window[in_window.len() - allowed];
                wait = wait.max(rule.period - (now - *oldest_needed));
            }
        }
        wait
    }

    /// Record that a request is being sent now.
    pub fn record(&mut self, now: Instant) {
        self.sent.push_back(now);
    }

    /// Update rules and state from a response's headers.
    /// `get` returns the value of a header by (case-insensitive) name.
    pub fn update<'a>(&mut self, now: Instant, get: impl Fn(&str) -> Option<&'a str>) {
        let Some(rule_names) = get("x-rate-limit-rules") else { return };
        let mut rules = Vec::new();
        for name in rule_names.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            let name = name.to_ascii_lowercase();
            let parsed = get(&format!("x-rate-limit-{name}")).map(parse_triples).unwrap_or_default();
            let state = get(&format!("x-rate-limit-{name}-state")).map(parse_triples).unwrap_or_default();
            // Shortest window first: what a longer window counted beyond the shorter ones
            // happened before those began, and must not fill them.
            let mut parsed = parsed;
            parsed.sort_by_key(|(_, period, _)| *period);
            let mut shorter = Duration::ZERO;
            for (max, period, penalty) in &parsed {
                let rule = Rule {
                    max: *max as u32,
                    period: Duration::from_secs(*period),
                    penalty: Duration::from_secs(*penalty),
                };
                // If the server counted more requests than we did (another tool on the same IP,
                // a browser tab on the trade site), add placeholders so we slow down too.
                if let Some((used, _, _)) = state.iter().find(|(_, p, _)| p == period) {
                    let ours = self.sent.iter().filter(|t| now - **t < rule.period).count() as u64;
                    let at = now.checked_sub(shorter).unwrap_or(now);
                    for _ in ours..*used {
                        self.sent.push_back(at);
                        self.foreign = Some(now);
                    }
                }
                shorter = rule.period;
                rules.push(rule);
            }
            for (_, _, restricted) in &state {
                if *restricted > 0 {
                    self.block_for(now, Duration::from_secs(*restricted));
                }
            }
        }
        self.sent.make_contiguous().sort();
        if !rules.is_empty() {
            self.rules = rules;
        }
    }

    /// Respect a `Retry-After` header or an explicit lockout.
    pub fn block_for(&mut self, now: Instant, duration: Duration) {
        let until = now + duration;
        self.blocked_until = Some(self.blocked_until.map_or(until, |u| u.max(until)));
    }

    /// How long a lockout still lasts.
    pub fn blocked_for(&self, now: Instant) -> Option<Duration> {
        self.blocked_until.filter(|until| *until > now).map(|until| until - now)
    }

    pub fn budget(&mut self, now: Instant) -> Option<Budget> {
        self.prune(now);
        self.rules
            .iter()
            .map(|rule| Budget { remaining: self.left(rule, now), max: rule.max, period: rule.period })
            .min_by_key(|b| (b.remaining, std::cmp::Reverse(b.period)))
    }

    /// Whether a request the player did not ask for may go out. It leaves them `reserve`
    /// requests of every window of a minute or more, and half of a shorter one, which is full
    /// again in moments.
    pub fn spares(&mut self, now: Instant, reserve: u32) -> bool {
        self.prune(now);
        let shared = self.shared(now);
        self.rules.iter().all(|rule| {
            // What the margin takes is not the player's to use either.
            let left = self.left(rule, now).checked_sub(margin(rule, shared));
            left.is_some_and(|left| if rule.period >= Duration::from_secs(60) { left >= reserve } else { left * 2 >= rule.max })
        })
    }

    /// Whether someone else has been searching from this IP lately.
    fn shared(&self, now: Instant) -> bool {
        let longest = self.rules.iter().map(|r| r.period).max().unwrap_or_default();
        self.foreign.is_some_and(|at| now - at < longest)
    }

    fn left(&self, rule: &Rule, now: Instant) -> u32 {
        let used = self.sent.iter().filter(|t| now - **t < rule.period).count() as u32;
        rule.max.saturating_sub(used)
    }

    fn prune(&mut self, now: Instant) {
        let longest = self.rules.iter().map(|r| r.period).max().unwrap_or_default();
        while self.sent.front().is_some_and(|t| now - *t >= longest) {
            self.sent.pop_front();
        }
    }
}

fn parse_triples(s: &str) -> Vec<(u64, u64, u64)> {
    s.split(',')
        .filter_map(|part| {
            let mut it = part.trim().split(':').map(|n| n.parse::<u64>().ok());
            Some((it.next()??, it.next()??, it.next()??))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_long_windows_count_does_not_fill_the_short_ones() {
        // Six hours in, so the earlier requests have a time to sit at.
        let now = Instant::now() + Duration::from_secs(30_000);
        let mut limiter = Limiter::new();
        limiter.record(now);
        // As the site answered: 134 searches in six hours, 21 of them in the last five minutes.
        let headers = [
            ("x-rate-limit-rules", "Ip"),
            ("x-rate-limit-ip", "5:10:60,15:60:300,30:300:1800,600:21600:3600"),
            ("x-rate-limit-ip-state", "1:10:0,3:60:0,21:300:0,134:21600:0"),
        ];
        limiter.update(now, |name| headers.iter().find(|(k, _)| *k == name).map(|(_, v)| *v));
        assert_eq!(limiter.delay(now), Duration::ZERO, "nine of the thirty are still free");
        assert_eq!(limiter.budget(now).map(|b| (b.remaining, b.max)), Some((4, 5)));
    }

    #[test]
    fn another_tool_on_the_same_ip_gets_room() {
        let now = Instant::now();
        let mut limiter = Limiter::new();
        limiter.record(now);
        // The server has counted 9 of 15 in the minute; we sent one.
        let headers = [("x-rate-limit-rules", "Ip"), ("x-rate-limit-ip", "15:60:300"), ("x-rate-limit-ip-state", "9:60:0")];
        limiter.update(now, |name| headers.iter().find(|(k, _)| *k == name).map(|(_, v)| *v));
        // A quarter of the window (3 of 15) stays free for the other tool: 12 allowed, 9 used.
        for _ in 0..3 {
            assert_eq!(limiter.delay(now), Duration::ZERO);
            limiter.record(now);
        }
        assert!(limiter.delay(now) > Duration::from_secs(50), "the 13th waits for the window");
    }

    use super::*;

    fn headers<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<&'a str> {
        move |name| pairs.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| *v)
    }

    #[test]
    fn parses_ggg_headers() {
        let mut l = Limiter::new();
        let now = Instant::now();
        l.update(now, headers(&[
            ("X-Rate-Limit-Rules", "Ip"),
            ("X-Rate-Limit-Ip", "5:10:60,15:60:300,30:300:1800"),
            ("X-Rate-Limit-Ip-State", "0:10:0,0:60:0,0:300:0"),
        ]));
        assert_eq!(l.rules.len(), 3);
        assert_eq!(l.rules[2], Rule { max: 30, period: Duration::from_secs(300), penalty: Duration::from_secs(1800) });
    }

    #[test]
    fn waits_before_exceeding_a_rule() {
        let mut l = Limiter::new(); // 5 per 10 s, minus margin = 4
        let t0 = Instant::now();
        for i in 0..4 {
            assert_eq!(l.delay(t0 + Duration::from_secs(i)), Duration::ZERO);
            l.record(t0 + Duration::from_secs(i));
        }
        let wait = l.delay(t0 + Duration::from_secs(4));
        assert_eq!(wait, Duration::from_secs(6)); // first request leaves the window at t=10
    }

    #[test]
    fn requests_nobody_asked_for_leave_some_to_the_player() {
        let mut l = Limiter::new();
        let now = Instant::now();
        assert!(l.spares(now, 4), "nothing sent yet");
        l.record(now);
        l.update(now, headers(&[
            ("X-Rate-Limit-Rules", "Ip"),
            ("X-Rate-Limit-Ip", "5:10:60,15:60:300,30:300:1800"),
            ("X-Rate-Limit-Ip-State", "1:10:0,1:60:0,1:300:0"),
        ]));
        assert_eq!(l.budget(now).map(|b| (b.remaining, b.max)), Some((4, 5)));
        assert!(l.spares(now, 4), "four of the short window's five are left");
        l.record(now);
        assert!(!l.spares(now, 4), "another one would leave less than half of the short window");
        // Ten seconds later that one is full again; the longer ones fill up.
        let later = now + Duration::from_secs(11);
        assert!(l.spares(later, 4));
        assert!(l.spares(later, 12), "13 of 15 are left");
        assert!(!l.spares(later, 13));
        // Another program has sent 6 of the minute's 15 as well: a quarter (3) is kept for it,
        // so of the 7 left the player can use 4.
        l.update(later, headers(&[
            ("X-Rate-Limit-Rules", "Ip"),
            ("X-Rate-Limit-Ip", "5:10:60,15:60:300,30:300:1800"),
            ("X-Rate-Limit-Ip-State", "0:10:0,8:60:0,8:300:0"),
        ]));
        assert!(l.spares(later, 4));
        l.record(later);
        assert!(!l.spares(later, 4), "that would leave the player three");
    }

    #[test]
    fn honours_server_lockout() {
        let mut l = Limiter::new();
        let now = Instant::now();
        l.update(now, headers(&[
            ("X-Rate-Limit-Rules", "Ip"),
            ("X-Rate-Limit-Ip", "5:10:60"),
            ("X-Rate-Limit-Ip-State", "6:10:60"),
        ]));
        assert_eq!(l.delay(now), Duration::from_secs(60));
    }

    #[test]
    fn syncs_with_server_count() {
        let mut l = Limiter::new();
        let now = Instant::now();
        l.update(now, headers(&[
            ("X-Rate-Limit-Rules", "Ip"),
            ("X-Rate-Limit-Ip", "30:300:1800"),
            ("X-Rate-Limit-Ip-State", "12:300:0"),
        ]));
        assert_eq!(l.budget(now).unwrap().remaining, 18);
    }
}
