//! Rate limiting for the auth endpoints: a per-IP token bucket on every request. In-memory (per
//! process): a restart resets it, which only ever loosens it for a moment.

use std::{
    collections::HashMap,
    net::IpAddr,
    sync::Mutex,
    time::Instant,
};

/// Burst / refill of the per-IP request bucket.
const BUCKET: f32 = 20.0;
const REFILL_PER_S: f32 = 1.0;
/// Map size that triggers pruning.
const PRUNE_AT: usize = 10_000;

pub struct Limits {
    bucket: f32,
    refill_per_s: f32,
    buckets: Mutex<HashMap<IpAddr, (f32, Instant)>>,
}

impl Default for Limits {
    fn default() -> Self {
        Limits::new(BUCKET, REFILL_PER_S)
    }
}

impl Limits {
    /// A per-IP bucket of `bucket` requests refilled at `refill_per_s`.
    pub fn new(bucket: f32, refill_per_s: f32) -> Self {
        Limits { bucket, refill_per_s, buckets: Mutex::default() }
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
}
