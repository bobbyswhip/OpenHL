//! Rate limiting for the auth endpoints: a per-IP token bucket on every request, and
//! exponential backoff after repeated failed logins (per username and per IP, so neither one
//! account nor one address can be ground through). In-memory (per process): a restart resets
//! it, which only ever loosens it for a moment.

use std::{
    collections::HashMap,
    net::IpAddr,
    sync::Mutex,
    time::{Duration, Instant},
};

/// Burst / refill of the per-IP request bucket.
const BUCKET: f32 = 20.0;
const REFILL_PER_S: f32 = 1.0;
/// Free failed logins before backoff kicks in, the first backoff, and its cap.
const FREE_FAILURES: u32 = 5;
const BASE_LOCK: Duration = Duration::from_secs(30);
const MAX_LOCK: Duration = Duration::from_secs(15 * 60);
/// Failure records older than this are forgotten.
const FORGET: Duration = Duration::from_secs(3600);
/// Map size that triggers pruning.
const PRUNE_AT: usize = 10_000;

pub struct Limits {
    bucket: f32,
    refill_per_s: f32,
    buckets: Mutex<HashMap<IpAddr, (f32, Instant)>>,
    fails: Mutex<HashMap<String, (u32, Instant)>>,
}

impl Default for Limits {
    fn default() -> Self {
        Limits::new(BUCKET, REFILL_PER_S)
    }
}

impl Limits {
    /// A per-IP bucket of `bucket` requests refilled at `refill_per_s`.
    pub fn new(bucket: f32, refill_per_s: f32) -> Self {
        Limits { bucket, refill_per_s, buckets: Mutex::default(), fails: Mutex::default() }
    }

    /// Spends one request token of `ip`; `false` = too many requests.
    pub fn allow_request(&self, ip: IpAddr) -> bool {
        self.allow_request_at(ip, Instant::now())
    }

    pub fn allow_request_at(&self, ip: IpAddr, now: Instant) -> bool {
        let mut m = self.buckets.lock().unwrap_or_else(|e| e.into_inner());
        let (cap, refill) = (self.bucket, self.refill_per_s);
        if m.len() > PRUNE_AT {
            m.retain(|_, (tokens, at)| now.saturating_duration_since(*at).as_secs_f32() * refill + *tokens < cap);
        }
        let (tokens, at) = m.entry(ip).or_insert((cap, now));
        *tokens = (*tokens + now.saturating_duration_since(*at).as_secs_f32() * refill).min(cap);
        *at = now;
        if *tokens >= 1.0 {
            *tokens -= 1.0;
            true
        } else {
            false
        }
    }

    fn keys(username: &str, ip: IpAddr) -> [String; 2] {
        [format!("u:{}", username.to_ascii_lowercase()), format!("ip:{ip}")]
    }

    /// Seconds until a login for `username` from `ip` may be tried again (0 = now).
    pub fn login_wait(&self, username: &str, ip: IpAddr) -> u64 {
        self.login_wait_at(username, ip, Instant::now())
    }

    pub fn login_wait_at(&self, username: &str, ip: IpAddr, now: Instant) -> u64 {
        let m = self.fails.lock().unwrap_or_else(|e| e.into_inner());
        Self::keys(username, ip)
            .iter()
            .filter_map(|k| m.get(k))
            .map(|&(n, last)| {
                if n < FREE_FAILURES {
                    return 0;
                }
                let lock = BASE_LOCK.saturating_mul(1 << (n - FREE_FAILURES).min(5)).min(MAX_LOCK);
                lock.saturating_sub(now.saturating_duration_since(last)).as_secs()
            })
            .max()
            .unwrap_or(0)
    }

    pub fn login_failed(&self, username: &str, ip: IpAddr) {
        self.login_failed_at(username, ip, Instant::now());
    }

    pub fn login_failed_at(&self, username: &str, ip: IpAddr, now: Instant) {
        let mut m = self.fails.lock().unwrap_or_else(|e| e.into_inner());
        if m.len() > PRUNE_AT {
            m.retain(|_, (_, last)| now.saturating_duration_since(*last) < FORGET);
        }
        for k in Self::keys(username, ip) {
            let e = m.entry(k).or_insert((0, now));
            if now.saturating_duration_since(e.1) > FORGET {
                e.0 = 0;
            }
            e.0 += 1;
            e.1 = now;
        }
    }

    /// Registrations share the failure backoff under their own per-IP key: 5 accounts from
    /// one address in an hour are free, then the same exponential wait applies.
    pub fn register_wait(&self, ip: IpAddr) -> u64 {
        let now = Instant::now();
        let m = self.fails.lock().unwrap_or_else(|e| e.into_inner());
        m.get(&format!("reg:{ip}"))
            .map(|&(n, last)| {
                if n < FREE_FAILURES {
                    return 0;
                }
                let lock = BASE_LOCK.saturating_mul(1 << (n - FREE_FAILURES).min(5)).min(MAX_LOCK);
                lock.saturating_sub(now.saturating_duration_since(last)).as_secs()
            })
            .unwrap_or(0)
    }

    pub fn registered(&self, ip: IpAddr) {
        let now = Instant::now();
        let mut m = self.fails.lock().unwrap_or_else(|e| e.into_inner());
        let e = m.entry(format!("reg:{ip}")).or_insert((0, now));
        if now.saturating_duration_since(e.1) > FORGET {
            e.0 = 0;
        }
        e.0 += 1;
        e.1 = now;
    }

    /// A successful login clears the username's record (not the IP's: one good account
    /// doesn't excuse guessing at others from the same address).
    pub fn login_ok(&self, username: &str) {
        self.fails.lock().unwrap_or_else(|e| e.into_inner()).remove(&format!("u:{}", username.to_ascii_lowercase()));
    }
}
