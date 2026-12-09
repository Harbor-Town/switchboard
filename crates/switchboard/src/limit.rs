//! Rate limits. Each caller has a bucket that fills at a steady rate up to a burst, and each request takes one from it.
//! A request that finds it empty is answered 429 with `Retry-After`.
//!
//! The buckets are kept in each instance's memory, so with several instances behind a balancer a caller can get up to
//! that many times the rate. That is enough to stop a runaway client, which is what these are for.

use std::collections::HashMap;
use std::hash::Hash;
use std::net::IpAddr;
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
    /// Wrong admin tokens from one address, and, counted apart, codes for adding a machine that add none. A wrong
    /// person's or runner's token is refused and not counted.
    pub wrong_admin: Option<Rate>,
    /// Streams one caller can hold open at once.
    pub streams: usize,
    /// How often a stream is pinged. One that answers nothing for `silent()` is closed.
    pub ping: Duration,
    /// The proxies in front of this server whose `X-Forwarded-For` is believed, so that wrong admin tokens are
    /// counted against whoever sent them and not against the proxy. None by default: from anyone else the header
    /// is whatever the caller wants it to be.
    pub proxies: Vec<Net>,
}

/// A block of addresses, such as `172.16.0.0/12`, or one address.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Net {
    addr: IpAddr,
    bits: u8,
}

impl Net {
    /// `10.0.0.0/8`, `fd00::/8`, or an address alone.
    pub fn parse(s: &str) -> Result<Net, String> {
        let bad = || format!("`{s}` is not an address or a block of them, such as 172.16.0.0/12");
        let (addr, bits) = s.trim().split_once('/').map_or((s.trim(), None), |(a, b)| (a, Some(b)));
        let addr: IpAddr = addr.parse().map_err(|_| bad())?;
        let most = if addr.is_ipv4() { 32 } else { 128 };
        let bits = bits.map_or(Ok(most), |b| b.parse::<u8>().map_err(|_| bad()))?;
        if bits > most {
            return Err(bad());
        }
        Ok(Net { addr, bits })
    }

    /// A list of them, separated by commas. Empty is none.
    pub fn parse_list(s: &str) -> Result<Vec<Net>, String> {
        s.split(',').filter(|n| !n.trim().is_empty()).map(Net::parse).collect()
    }

    pub fn contains(&self, ip: IpAddr) -> bool {
        // An IPv4 address that came in over IPv6 is the IPv4 address.
        let ip = match ip {
            IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
            v4 => v4,
        };
        let (a, b, len) = match (self.addr, ip) {
            (IpAddr::V4(a), IpAddr::V4(b)) => (u128::from(a.to_bits()), u128::from(b.to_bits()), 32),
            (IpAddr::V6(a), IpAddr::V6(b)) => (a.to_bits(), b.to_bits(), 128),
            _ => return false,
        };
        let shift = len - u32::from(self.bits);
        shift >= len || a >> shift == b >> shift
    }
}

/// Who sent a request that reached this server from `peer`: the peer itself, unless it is one of `proxies`. Then it
/// is the last address in `X-Forwarded-For` that is not a proxy, as each proxy adds the one it heard from to the
/// end, and only what the proxies added can be believed. Anything before is the caller's to write.
pub fn caller<'a>(peer: IpAddr, proxies: &[Net], forwarded: impl Iterator<Item = &'a str>) -> IpAddr {
    let trusted = |ip: IpAddr| proxies.iter().any(|n| n.contains(ip));
    if !trusted(peer) {
        return peer;
    }
    let mut chain: Vec<&str> = forwarded.flat_map(|h| h.split(',')).map(str::trim).collect();
    let mut last = peer;
    while let Some(hop) = chain.pop() {
        match hop.parse::<IpAddr>() {
            Ok(ip) if trusted(ip) => last = ip,
            Ok(ip) => return ip,
            // What cannot be read was not written by a proxy that can be believed.
            Err(_) => return last,
        }
    }
    last
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            person: Some(Rate { per_sec: 10.0, burst: 50.0 }),
            runner: Some(Rate { per_sec: 200.0, burst: 1000.0 }),
            wrong_admin: Some(Rate { per_sec: 1.0, burst: 20.0 }),
            streams: 20,
            ping: Duration::from_secs(10),
            proxies: Vec::new(),
        }
    }
}

impl Limits {
    /// No limits at all, for measuring the server.
    pub fn off() -> Self {
        Self {
            person: None,
            runner: None,
            wrong_admin: None,
            streams: usize::MAX,
            ping: Duration::from_secs(10),
            proxies: Vec::new(),
        }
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

    fn ip(s: &str) -> std::net::IpAddr {
        s.parse().unwrap()
    }

    #[rstest]
    #[case("10.0.0.0/8", "10.200.3.4", true)]
    #[case("10.0.0.0/8", "11.0.0.1", false)]
    #[case("172.16.0.0/12", "172.31.255.255", true)]
    #[case("172.16.0.0/12", "172.32.0.0", false)]
    #[case("127.0.0.1", "127.0.0.1", true)]
    #[case("127.0.0.1", "127.0.0.2", false)]
    #[case("0.0.0.0/0", "8.8.8.8", true)]
    #[case("fd00::/8", "fd12::1", true)]
    #[case("fd00::/8", "fe80::1", false)]
    #[case("::/0", "2001:db8::1", true)]
    #[case("10.0.0.0/8", "::ffff:10.1.2.3", true)]
    #[case("10.0.0.0/8", "fd00::1", false)]
    fn a_block_holds_the_addresses_it_should(#[case] net: &str, #[case] addr: &str, #[case] holds: bool) {
        assert_eq!(Net::parse(net).unwrap().contains(ip(addr)), holds);
    }

    #[rstest]
    #[case("10.0.0.0/33")]
    #[case("fd00::/129")]
    #[case("10.0.0")]
    #[case("proxy")]
    #[case("10.0.0.0/x")]
    fn what_is_not_a_block_is_refused(#[case] net: &str) {
        assert!(Net::parse(net).is_err());
    }

    #[test]
    fn a_list_of_blocks_may_be_empty() {
        assert_eq!(Net::parse_list(" ").unwrap(), vec![]);
        assert_eq!(Net::parse_list("10.0.0.0/8, 127.0.0.1").unwrap().len(), 2);
    }

    #[rstest]
    // Not from a proxy: the header is the caller's to write, and is not read.
    #[case("203.0.113.9", &["198.51.100.1"], "203.0.113.9")]
    #[case("10.0.0.2", &[], "10.0.0.2")]
    // From a proxy: the last address it added that is not a proxy itself.
    #[case("10.0.0.2", &["198.51.100.1"], "198.51.100.1")]
    #[case("10.0.0.2", &["1.1.1.1, 198.51.100.1"], "198.51.100.1")]
    #[case("10.0.0.2", &["1.1.1.1", "198.51.100.1"], "198.51.100.1")]
    #[case("10.0.0.2", &["198.51.100.1, 10.0.0.7"], "198.51.100.1")]
    #[case("10.0.0.2", &["garbage, 198.51.100.1"], "198.51.100.1")]
    // Nothing to read, or only what cannot be: the nearest that is known.
    #[case("10.0.0.2", &[], "10.0.0.2")]
    #[case("10.0.0.2", &["10.0.0.7"], "10.0.0.7")]
    #[case("10.0.0.2", &["198.51.100.1, garbage"], "10.0.0.2")]
    fn the_caller_is_the_last_address_no_trusted_proxy_could_have_written(
        #[case] peer: &str,
        #[case] headers: &[&str],
        #[case] want: &str,
    ) {
        let proxies = Net::parse_list("10.0.0.0/8").unwrap();
        assert_eq!(caller(ip(peer), &proxies, headers.iter().copied()), ip(want));
    }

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
