//! Rate limits. Each caller has a bucket that fills at a steady rate up to a burst, and each request takes one from it.
//! A request that finds it empty is answered 429 with `Retry-After`.
//!
//! The buckets are kept in each instance's memory, so with several instances behind a balancer a caller can get up to
//! that many times the rate. That is enough to stop a runaway client, which is what these are for.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// A steady rate per second, and the most that can be used at once after a quiet spell.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rate {
    pub per_sec: f64,
    pub burst: f64,
}

impl Rate {
    /// `10/50` is 10 a second with bursts of up to 50. `off` is no limit, given as None.
    pub fn parse(s: &str) -> Result<Option<Rate>, String> {
        if s == "off" {
            return Ok(None);
        }
        let bad = || format!("`{s}` is not a rate: write it as <per second>/<burst>, such as 10/50, or off");
        let (per_sec, burst) = s.split_once('/').ok_or_else(bad)?;
        let (per_sec, burst): (f64, f64) = (per_sec.parse().map_err(|_| bad())?, burst.parse().map_err(|_| bad())?);
        if per_sec > 0.0 && burst >= 1.0 { Ok(Some(Rate { per_sec, burst })) } else { Err(bad()) }
    }
}

/// The limits a server applies. None is no limit.
#[derive(Clone, Debug)]
pub struct Limits {
    /// Requests by one person, over all their tokens.
    pub person: Option<Rate>,
    /// Requests by one runner, for all the agents it hosts. A typing agent posts a delta about 12 times a second.
    pub runner: Option<Rate>,
    /// Wrong admin tokens from one address. A wrong person's or runner's token is refused and not counted.
    pub wrong_admin: Option<Rate>,
    /// Streams one caller can hold open at once.
    pub streams: usize,
    /// How often a stream is pinged. One that answers nothing for `silent()` is closed.
    pub ping: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            person: Some(Rate { per_sec: 10.0, burst: 50.0 }),
            runner: Some(Rate { per_sec: 200.0, burst: 1000.0 }),
            wrong_admin: Some(Rate { per_sec: 1.0, burst: 20.0 }),
            streams: 20,
            ping: Duration::from_secs(10),
        }
    }
}

impl Limits {
    /// No limits at all, for measuring the server.
    pub fn off() -> Self {
        Self { person: None, runner: None, wrong_admin: None, streams: usize::MAX, ping: Duration::from_secs(10) }
    }

    /// A stream that has answered nothing for this long, not even a ping, is closed: its other end is gone without
    /// saying so, such as a machine that lost power. A runner not seen for this long is taken as gone too, for the
    /// instance holding its stream may have died.
    pub fn silent(&self) -> Duration {
        self.ping * 5 / 2
    }
}

/// One bucket per key.
pub struct Buckets<K> {
    rate: Option<Rate>,
    held: Mutex<HashMap<K, (f64, Instant)>>,
}

/// Past this many buckets, the full ones are dropped: a full bucket is the same as none.
const KEEP_BUCKETS: usize = 10_000;

impl<K: Hash + Eq> Buckets<K> {
    pub fn new(rate: Option<Rate>) -> Self {
        Self { rate, held: Mutex::default() }
    }

    fn level(rate: Rate, (left, at): (f64, Instant), now: Instant) -> f64 {
        (left + now.saturating_duration_since(at).as_secs_f64() * rate.per_sec).min(rate.burst)
    }

    /// Take one from the key's bucket. False if it is empty, and then nothing is taken.
    pub fn take(&self, key: K, now: Instant) -> bool {
        let Some(rate) = self.rate else { return true };
        let mut held = self.held.lock().unwrap();
        if held.len() > KEEP_BUCKETS {
            held.retain(|_, b| Self::level(rate, *b, now) < rate.burst);
        }
        let b = held.entry(key).or_insert((rate.burst, now));
        let left = Self::level(rate, *b, now);
        if left < 1.0 {
            return false;
        }
        *b = (left - 1.0, now);
        true
    }

    /// Whether the key's bucket has one to take, without taking it.
    pub fn has(&self, key: &K, now: Instant) -> bool {
        let Some(rate) = self.rate else { return true };
        self.held.lock().unwrap().get(key).is_none_or(|b| Self::level(rate, *b, now) >= 1.0)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use pretty_assertions::assert_eq;
    use rstest::rstest;

    use super::*;

    const TWO_A_SECOND: Rate = Rate { per_sec: 2.0, burst: 3.0 };

    fn taken(b: &Buckets<&str>, key: &'static str, tries: usize, now: Instant) -> usize {
        (0..tries).filter(|_| b.take(key, now)).count()
    }

    #[test]
    fn a_burst_is_allowed_then_refused() {
        let (b, t0) = (Buckets::new(Some(TWO_A_SECOND)), Instant::now());
        assert_eq!(taken(&b, "me", 10, t0), 3);
        assert!(!b.has(&"me", t0));
    }

    #[test]
    fn the_bucket_refills_at_the_rate_and_no_further_than_the_burst() {
        let (b, t0) = (Buckets::new(Some(TWO_A_SECOND)), Instant::now());
        taken(&b, "me", 3, t0);
        assert_eq!(taken(&b, "me", 10, t0 + Duration::from_millis(500)), 1, "half a second at 2 a second is one");
        assert_eq!(
            taken(&b, "me", 10, t0 + Duration::from_secs(60)),
            3,
            "a long rest fills it to the burst and no more"
        );
    }

    #[test]
    fn a_refused_request_takes_nothing() {
        let (b, t0) = (Buckets::new(Some(TWO_A_SECOND)), Instant::now());
        taken(&b, "me", 3, t0);
        taken(&b, "me", 100, t0 + Duration::from_millis(100));
        assert_eq!(
            taken(&b, "me", 10, t0 + Duration::from_millis(500)),
            1,
            "the refused tries did not push the refill back"
        );
    }

    #[test]
    fn callers_have_buckets_of_their_own() {
        let (b, t0) = (Buckets::new(Some(TWO_A_SECOND)), Instant::now());
        taken(&b, "me", 3, t0);
        assert_eq!(taken(&b, "you", 10, t0), 3);
    }

    #[test]
    fn no_rate_is_no_limit() {
        let (b, t0) = (Buckets::new(None), Instant::now());
        assert_eq!(taken(&b, "me", 10_000, t0), 10_000);
    }

    #[test]
    fn full_buckets_are_dropped_when_there_are_too_many() {
        let (b, t0) = (Buckets::new(Some(TWO_A_SECOND)), Instant::now());
        for k in 0..=KEEP_BUCKETS {
            b.take(k, t0);
        }
        b.take(usize::MAX, t0 + Duration::from_secs(60));
        assert_eq!(b.held.lock().unwrap().len(), 1, "every bucket had refilled, so only the new one is kept");
    }

    #[rstest]
    #[case("10/50", Some(Rate { per_sec: 10.0, burst: 50.0 }))]
    #[case("0.5/1", Some(Rate { per_sec: 0.5, burst: 1.0 }))]
    #[case("off", None)]
    fn rates_parse(#[case] s: &str, #[case] want: Option<Rate>) {
        assert_eq!(Rate::parse(s), Ok(want));
    }

    #[rstest]
    #[case("10")]
    #[case("10/")]
    #[case("0/50")]
    #[case("10/0.5")]
    #[case("-1/5")]
    #[case("ten/50")]
    #[case("")]
    fn bad_rates_are_refused(#[case] s: &str) {
        assert!(Rate::parse(s).unwrap_err().contains("such as 10/50"));
    }
}
