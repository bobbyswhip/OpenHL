//! OpenHL join tickets (docs/design/accounts.md "Verifying a ticket (game servers)"): the server never
//! sees a password; the launcher hands it a 60-second, single-use statement signed by the OpenHL service.
//!
//! `ticket` = `base64url(payload) "." base64url(signature)`. The signature is ES256 (ECDSA P-256 over
//! SHA-256 of the exact payload bytes, 64 bytes `r || s`), checked with `ring` (already built for rustls):
//! `ECDSA_P256_SHA256_FIXED`. ring accepts both the low-S and the high-S form of a valid signature (plain
//! ECDSA, no malleability rule); that is harmless here because a ticket is single use by its `jti`, which a
//! re-encoded signature cannot change.
//!
//! [`Verifier::verify`] runs the contract's checks in its order: size and shape, a known unexpired `kid`,
//! the signature (before any field is trusted), exact field types, time with [`SKEW_S`], `aud` = this
//! server's certificate SHA-256, `ip` = the connection's peer (IPv4-mapped IPv6 read as IPv4; loopback and
//! private peers excepted only by [`Expect::lan_ok`]), then `jti` single use. `addr` is informational.
//! `wallet` is optional (docs/design/login.md): the account's rewards address, `0x` and 40 hex digits; a
//! ticket without it is an account with no wallet, and any other shape is refused.
//!
//! Keys ([`KeySet`]): the built-in [`BUILT_IN_KEYS`], a development key from
//! `auth.trust_key`, and `GET <auth.service_url>/v1/keys`, cached for an hour, fetched again on an unknown
//! `kid` at most once a minute; when the service is unreachable the cached and built-in keys keep working.
//! Tickets are never logged.

use std::{
    collections::HashMap,
    net::IpAddr,
    sync::{Arc, Mutex},
};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::Value;

/// Largest ticket accepted (bytes).
pub const MAX_TICKET: usize = 2048;
/// Clock skew allowed on `exp` and `iat` (the contract allows up to 60 s and recommends 30).
pub const SKEW_S: i64 = 30;
/// Longest lifetime a ticket may claim (`exp - iat`).
pub const MAX_LIFETIME_S: i64 = 60;
/// Keys from the service are fetched again after this long.
pub const KEY_CACHE_S: i64 = 3600;
/// At most one fetch per this long (an unknown `kid`, or the service down).
pub const REFETCH_S: i64 = 60;
/// Most remembered `jti`s (each lives at most `exp + skew`, ~90 s); beyond it new tickets are refused
/// until older ones expire (fails closed).
pub const MAX_SEEN: usize = 200_000;

/// The OpenHL service's production ticket keys, built into the server: `(kid, x, y)` as `GET /v1/keys`
/// lists them (base64url, 32 bytes each). A rotated key reaches servers from the service
/// (`auth.service_url`) or `auth.trust_key` until the next release adds it here.
pub const BUILT_IN_KEYS: &[(&str, &str, &str)] = &[("oR95jXw4Ju-fHYa0", "bqIcPUpQb-xfMZzArxz7GBgH0q8SMW6ZpM0_K8blQaU", "LHVB1QFPAe-DJ5KZSLhZGUHuEht9c_2tm24t3FyJJ4k")];

/// One ES256 public key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublicKey {
    pub kid: String,
    /// SEC1 uncompressed point: `04 || x || y`.
    point: Vec<u8>,
    /// Unix seconds after which it is no longer valid (`None`: no end).
    pub not_after: Option<i64>,
}

impl PublicKey {
    /// From the JWK-style `x` / `y` (base64url, 32 bytes each).
    pub fn from_xy(kid: &str, x: &str, y: &str, not_after: Option<i64>) -> Option<PublicKey> {
        let (x, y) = (URL_SAFE_NO_PAD.decode(x).ok()?, URL_SAFE_NO_PAD.decode(y).ok()?);
        if x.len() != 32 || y.len() != 32 || kid.is_empty() || kid.len() > 64 || !kid.bytes().all(|b| b.is_ascii_graphic()) {
            return None;
        }
        let mut point = vec![4u8];
        point.extend_from_slice(&x);
        point.extend_from_slice(&y);
        Some(PublicKey { kid: kid.to_owned(), point, not_after })
    }

    fn valid_at(&self, now: i64) -> bool {
        self.not_after.is_none_or(|t| now <= t)
    }

    fn verifies(&self, msg: &[u8], sig: &[u8]) -> bool {
        ring::signature::UnparsedPublicKey::new(&ring::signature::ECDSA_P256_SHA256_FIXED, &self.point).verify(msg, sig).is_ok()
    }
}

/// `GET /v1/keys`'s body: `{"keys":[{"kid","alg":"ES256","x","y","not_after"}]}`. `not_after` is null,
/// Unix seconds or RFC 3339 UTC (`2026-12-01T12:00:00Z`, as the service writes it). Keys that are not
/// ES256 or don't parse are skipped.
pub fn parse_keys(body: &[u8]) -> Result<Vec<PublicKey>, String> {
    let v: Value = serde_json::from_slice(body).map_err(|e| format!("keys: {e}"))?;
    let list = v.get("keys").and_then(Value::as_array).ok_or("keys: no \"keys\" list")?;
    let mut out = vec![];
    for k in list.iter().take(16) {
        let s = |f: &str| k.get(f).and_then(Value::as_str);
        if s("alg") != Some("ES256") {
            continue;
        }
        let not_after = match k.get("not_after") {
            None | Some(Value::Null) => None,
            Some(Value::Number(n)) => match n.as_i64() {
                Some(t) => Some(t),
                None => continue,
            },
            Some(Value::String(t)) => match parse_rfc3339(t) {
                Some(t) => Some(t),
                None => continue,
            },
            Some(_) => continue,
        };
        if let (Some(kid), Some(x), Some(y)) = (s("kid"), s("x"), s("y"))
            && let Some(pk) = PublicKey::from_xy(kid, x, y, not_after)
        {
            out.push(pk);
        }
    }
    Ok(out)
}

/// `YYYY-MM-DDTHH:MM:SSZ` -> Unix seconds.
pub fn parse_rfc3339(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() != 20 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' || b[16] != b':' || b[19] != b'Z' {
        return None;
    }
    let n = |r: std::ops::Range<usize>| -> Option<i64> { s.get(r).filter(|t| t.bytes().all(|c| c.is_ascii_digit()))?.parse().ok() };
    let (y, m, d, hh, mm, ss) = (n(0..4)?, n(5..7)?, n(8..10)?, n(11..13)?, n(14..16)?, n(17..19)?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || hh > 23 || mm > 59 || ss > 60 {
        return None;
    }
    // Howard Hinnant's days_from_civil.
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some((era * 146_097 + doe - 719_468) * 86_400 + hh * 3600 + mm * 60 + ss)
}

/// Where the service's keys come from (a blocking fetch; tests pass their own).
pub type Fetch = Arc<dyn Fn() -> Result<Vec<PublicKey>, String> + Send + Sync>;

/// The service's `GET <url>/v1/keys` over CA-verified HTTPS.
pub fn service_fetch(url: &str) -> Fetch {
    let url = format!("{}/v1/keys", url.trim().trim_end_matches('/'));
    Arc::new(move || {
        let (status, body) = shared::account::public_request("GET", &url, None).map_err(|e| e.to_string())?;
        if status != 200 {
            return Err(format!("HTTP {status}"));
        }
        parse_keys(&body)
    })
}

/// The keys a ticket may be signed with.
pub struct KeySet {
    /// Built-in and development keys (never expire from the cache).
    fixed: Vec<PublicKey>,
    fetch: Option<Fetch>,
    state: Mutex<Fetched>,
}

#[derive(Default)]
struct Fetched {
    keys: Vec<PublicKey>,
    /// When `keys` last came from the service.
    at: Option<i64>,
    /// When a fetch was last tried (success or not).
    tried: Option<i64>,
}

impl KeySet {
    pub fn new(fixed: Vec<PublicKey>, fetch: Option<Fetch>) -> Self {
        KeySet { fixed, fetch, state: Mutex::new(Fetched::default()) }
    }

    /// The built-in keys plus `extra` (a development key), and the service's.
    pub fn with_built_in(extra: Vec<PublicKey>, fetch: Option<Fetch>) -> Self {
        let mut fixed: Vec<PublicKey> = BUILT_IN_KEYS.iter().filter_map(|(k, x, y)| PublicKey::from_xy(k, x, y, None)).collect();
        fixed.extend(extra);
        Self::new(fixed, fetch)
    }

    /// No key at all (built-in, development or fetched so far).
    pub fn is_empty(&self) -> bool {
        self.fixed.is_empty() && self.state.lock().map(|s| s.keys.is_empty()).unwrap_or(true)
    }

    /// Fetches from the service if due (`force`: an unknown kid), at most once per [`REFETCH_S`].
    /// The network call runs without the lock held.
    pub fn refresh(&self, now: i64, force: bool) {
        let Some(fetch) = self.fetch.clone() else { return };
        {
            let Ok(mut s) = self.state.lock() else { return };
            let stale = s.at.is_none_or(|t| now - t >= KEY_CACHE_S);
            let may = s.tried.is_none_or(|t| now - t >= REFETCH_S);
            if !(may && (stale || force)) {
                return;
            }
            s.tried = Some(now);
        }
        match fetch() {
            Ok(keys) => {
                bevy::log::info!("auth: {} OpenHL ticket key(s) from the service", keys.len());
                if let Ok(mut s) = self.state.lock() {
                    s.keys = keys;
                    s.at = Some(now);
                }
            }
            // The cached and built-in keys keep working.
            Err(e) => bevy::log::warn!("auth: couldn't fetch the OpenHL ticket keys ({e}); using the ones already known"),
        }
    }

    /// The valid key named `kid` (fetching once if it is unknown).
    pub fn find(&self, kid: &str, now: i64) -> Option<PublicKey> {
        self.refresh(now, false);
        let look = |s: &Fetched| self.fixed.iter().chain(s.keys.iter()).find(|k| k.kid == kid && k.valid_at(now)).cloned();
        if let Some(k) = self.state.lock().ok().and_then(|s| look(&s)) {
            return Some(k);
        }
        self.refresh(now, true);
        self.state.lock().ok().and_then(|s| look(&s))
    }
}

/// A ticket's standing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Standing {
    Ok,
    /// A maintainer network ban: its reason code (`a-z` and `_`) and end (`None`: no end).
    Banned { reason: String, until: Option<i64> },
}

/// A verified ticket.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ticket {
    /// The stable OpenHL account id.
    pub sub: String,
    /// The OpenHL username (validated: 3 to 16 letters, digits or `_`).
    pub name: String,
    pub addr: String,
    pub iat: i64,
    pub exp: i64,
    pub standing: Standing,
    /// The account's rewards address as the service wrote it (EIP-55 capitals), if it has a wallet.
    pub wallet: Option<String>,
}

/// Why a ticket was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reject {
    /// Too big, not two base64url parts, a signature that isn't 64 bytes, bad JSON or field types.
    Malformed,
    /// No valid key of that `kid` (unknown, past its `not_after`, or none known at all).
    UnknownKey,
    BadSignature,
    Expired,
    /// `iat` is in the future.
    NotYetValid,
    /// Made for another server (or this server before its certificate changed).
    WrongServer,
    /// Made for another IP address than the connection's.
    WrongIp,
    /// Already used.
    Replayed,
}

impl Reject {
    /// The stable word clients act on (`ApiError::code`).
    pub fn code(self) -> &'static str {
        match self {
            Reject::Malformed | Reject::BadSignature => "bad_ticket",
            Reject::UnknownKey => "unknown_key",
            Reject::Expired | Reject::NotYetValid => "ticket_expired",
            Reject::WrongServer => "wrong_server",
            Reject::WrongIp => "wrong_ip",
            Reject::Replayed => "ticket_used",
        }
    }

    /// The sentence for the player.
    pub fn message(self) -> &'static str {
        match self {
            Reject::Malformed | Reject::BadSignature => "that sign-in ticket isn't valid",
            Reject::UnknownKey => "this server can't check OpenHL sign-ins right now; try again later",
            Reject::Expired | Reject::NotYetValid => "that sign-in ticket has expired; try again (check your PC's clock if it keeps happening)",
            Reject::WrongServer => "that sign-in ticket was made for another server",
            Reject::WrongIp => "your connection to OpenHL and to this server come from different addresses (a VPN or proxy?); turn it off and try again",
            Reject::Replayed => "that sign-in ticket was already used; try again",
        }
    }
}

/// What a ticket must match on this connection.
#[derive(Clone, Copy, Debug)]
pub struct Expect<'a> {
    /// This server's certificate SHA-256, `AA:BB:..` upper case.
    pub aud: &'a str,
    /// The connection's peer address.
    pub peer: IpAddr,
    /// A ticket whose `ip` differs is still taken when the peer is loopback or a private address (a
    /// player on the host's own network, whom the service saw by its public address). Never a public peer.
    pub lan_ok: bool,
}

/// An address as compared: an IPv4-mapped IPv6 address is its IPv4 address.
pub fn canonical(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        v4 => v4,
    }
}

/// Loopback or private: 127/8, 10/8, 172.16/12, 192.168/16, ::1, fc00::/7.
pub fn local_or_private(ip: IpAddr) -> bool {
    match canonical(ip) {
        IpAddr::V4(v) => v.is_loopback() || v.is_private(),
        IpAddr::V6(v) => v.is_loopback() || (v.segments()[0] & 0xfe00) == 0xfc00,
    }
}

/// An OpenHL username as the service makes them: 3 to 16 letters, digits or `_`.
pub fn valid_name(n: &str) -> bool {
    (3..=16).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Checks tickets and remembers the used ones.
pub struct Verifier {
    pub keys: KeySet,
    seen: Mutex<HashMap<String, i64>>,
}

impl Verifier {
    pub fn new(keys: KeySet) -> Self {
        Verifier { keys, seen: Mutex::new(HashMap::new()) }
    }

    /// Runs every check (module doc). `now`: Unix seconds.
    pub fn verify(&self, ticket: &str, now: i64, want: &Expect) -> Result<Ticket, Reject> {
        // 1. Size, two base64url parts, a 64-byte signature.
        if ticket.len() > MAX_TICKET {
            return Err(Reject::Malformed);
        }
        let mut parts = ticket.split('.');
        let (Some(p64), Some(s64), None) = (parts.next(), parts.next(), parts.next()) else { return Err(Reject::Malformed) };
        let payload = URL_SAFE_NO_PAD.decode(p64).map_err(|_| Reject::Malformed)?;
        let sig = URL_SAFE_NO_PAD.decode(s64).map_err(|_| Reject::Malformed)?;
        if sig.len() != 64 {
            return Err(Reject::Malformed);
        }
        let v: Value = serde_json::from_slice(&payload).map_err(|_| Reject::Malformed)?;
        let obj = v.as_object().ok_or(Reject::Malformed)?;
        // 2. A known, unexpired key (the kid is only a lookup name until the signature checks).
        let kid = obj.get("kid").and_then(Value::as_str).ok_or(Reject::Malformed)?;
        let key = self.keys.find(kid, now).ok_or(Reject::UnknownKey)?;
        // 3. The signature over the exact payload bytes, before any field is trusted.
        if !key.verifies(&payload, &sig) {
            return Err(Reject::BadSignature);
        }
        // 4. Exact types.
        let s = |k: &str| obj.get(k).and_then(Value::as_str).ok_or(Reject::Malformed);
        let int = |k: &str| match obj.get(k) {
            Some(Value::Number(n)) if n.is_i64() || n.is_u64() => n.as_i64().ok_or(Reject::Malformed),
            _ => Err(Reject::Malformed),
        };
        if !matches!(obj.get("v"), Some(Value::Number(n)) if n.as_u64() == Some(1) && !n.is_f64()) {
            return Err(Reject::Malformed);
        }
        let (sub, name, aud, addr, ip, jti, standing) = (s("sub")?, s("name")?, s("aud")?, s("addr")?, s("ip")?, s("jti")?, s("standing")?);
        let (iat, exp) = (int("iat")?, int("exp")?);
        if exp < iat || exp - iat > MAX_LIFETIME_S {
            return Err(Reject::Malformed);
        }
        if sub.is_empty() || sub.len() > 64 || !sub.bytes().all(|b| b.is_ascii_graphic()) || jti.is_empty() || jti.len() > 64 || !valid_name(name) {
            return Err(Reject::Malformed);
        }
        let standing = match standing {
            "ok" => Standing::Ok,
            "banned" => {
                let ban = obj.get("ban").and_then(Value::as_object).ok_or(Reject::Malformed)?;
                let (Some(Value::String(_scope)), Some(Value::String(reason))) = (ban.get("scope"), ban.get("reason")) else { return Err(Reject::Malformed) };
                let until = match ban.get("until") {
                    Some(Value::Null) => None,
                    Some(Value::Number(n)) if n.is_i64() || n.is_u64() => n.as_i64(),
                    _ => return Err(Reject::Malformed),
                };
                // Untrusted text: only `a-z` and `_`, at most 32 (the contract's form), else a neutral word.
                let reason = if !reason.is_empty() && reason.len() <= 32 && reason.bytes().all(|b| b.is_ascii_lowercase() || b == b'_') { reason.clone() } else { "policy".to_owned() };
                Standing::Banned { reason, until }
            }
            _ => return Err(Reject::Malformed),
        };
        let wallet = match obj.get("wallet") {
            None => None,
            Some(Value::String(w)) if super::wallet::valid(w) => Some(w.clone()),
            Some(_) => return Err(Reject::Malformed),
        };
        // 5. Time.
        if now > exp + SKEW_S {
            return Err(Reject::Expired);
        }
        if iat > now + SKEW_S {
            return Err(Reject::NotYetValid);
        }
        // 6. This server.
        if aud != want.aud {
            return Err(Reject::WrongServer);
        }
        // 7. This connection's address.
        let peer = canonical(want.peer);
        let same = ip.parse::<IpAddr>().is_ok_and(|t| canonical(t) == peer);
        if !same && !(want.lan_ok && local_or_private(peer)) {
            return Err(Reject::WrongIp);
        }
        // 8. Once.
        {
            let mut seen = self.seen.lock().map_err(|_| Reject::Replayed)?;
            if seen.len() >= MAX_SEEN / 2 {
                seen.retain(|_, until| *until >= now);
            }
            if seen.contains_key(jti) || seen.len() >= MAX_SEEN {
                return Err(Reject::Replayed);
            }
            seen.insert(jti.to_owned(), exp + SKEW_S);
        }
        // 9. `addr` is informational (a server has several names).
        Ok(Ticket { sub: sub.to_owned(), name: name.to_owned(), addr: shared::untrusted::display_text(addr, 260), iat, exp, standing, wallet })
    }
}

/// `auth.trust_key`: a development key as `--print-key` prints it (`{"kid","alg":"ES256","x","y"}`).
pub fn parse_trust_key(s: &str) -> Option<PublicKey> {
    let v: Value = serde_json::from_str(s.trim()).ok()?;
    let g = |k: &str| v.get(k).and_then(Value::as_str);
    if g("alg").is_some_and(|a| a != "ES256") {
        return None;
    }
    PublicKey::from_xy(g("kid")?, g("x")?, g("y")?, None)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    /// A test signer (ring's own key generation; never a real key).
    pub(crate) struct Signer {
        pair: ring::signature::EcdsaKeyPair,
        pub kid: String,
    }

    impl Signer {
        pub(crate) fn new(kid: &str) -> Signer {
            let rng = ring::rand::SystemRandom::new();
            let pkcs8 = ring::signature::EcdsaKeyPair::generate_pkcs8(&ring::signature::ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
            let pair = ring::signature::EcdsaKeyPair::from_pkcs8(&ring::signature::ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng).unwrap();
            Signer { pair, kid: kid.to_owned() }
        }

        pub(crate) fn public(&self) -> PublicKey {
            use ring::signature::KeyPair;
            let p = self.pair.public_key().as_ref();
            PublicKey::from_xy(&self.kid, &URL_SAFE_NO_PAD.encode(&p[1..33]), &URL_SAFE_NO_PAD.encode(&p[33..65]), None).unwrap()
        }

        pub(crate) fn jwk(&self) -> String {
            use ring::signature::KeyPair;
            let p = self.pair.public_key().as_ref();
            serde_json::json!({"kid": self.kid, "alg": "ES256", "x": URL_SAFE_NO_PAD.encode(&p[1..33]), "y": URL_SAFE_NO_PAD.encode(&p[33..65])}).to_string()
        }

        pub(crate) fn sign_raw(&self, payload: &[u8]) -> String {
            let sig = self.pair.sign(&ring::rand::SystemRandom::new(), payload).unwrap();
            format!("{}.{}", URL_SAFE_NO_PAD.encode(payload), URL_SAFE_NO_PAD.encode(sig.as_ref()))
        }

        pub(crate) fn sign(&self, v: &Value) -> String {
            self.sign_raw(serde_json::to_string(v).unwrap().as_bytes())
        }
    }

    pub(crate) const AUD: &str = "AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99";
    pub(crate) const NOW: i64 = 1_796_119_323;

    pub(crate) fn claims(kid: &str, jti: &str) -> Value {
        serde_json::json!({"v":1,"kid":kid,"sub":"acct_1","name":"Ada_99","aud":AUD,"addr":"play.example.com:5000","ip":"203.0.113.7","iat":NOW,"exp":NOW + 60,"jti":jti,"standing":"ok"})
    }

    fn peer() -> IpAddr {
        "203.0.113.7".parse().unwrap()
    }

    /// docs/design/login.md: the optional `wallet` claim. Absent: no wallet. A well-formed address comes
    /// through as written. Any other shape refuses the ticket; a claim nobody signed changes nothing.
    #[test]
    fn the_wallet_claim() {
        const ADDR: &str = "0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed";
        let s = Signer::new("k1");
        let v = Verifier::new(KeySet::new(vec![s.public()], None));
        let want = Expect { aud: AUD, peer: peer(), lan_ok: false };
        assert_eq!(v.verify(&s.sign(&claims("k1", "w0")), NOW, &want).unwrap().wallet, None);
        let mut c = claims("k1", "w1");
        c["wallet"] = ADDR.into();
        let t = v.verify(&s.sign(&c), NOW, &want).unwrap();
        assert_eq!((t.wallet.as_deref(), t.sub.as_str()), (Some(ADDR), "acct_1"));
        for (i, bad) in [serde_json::json!("0x12"), serde_json::json!(""), serde_json::json!(5), serde_json::json!(null), serde_json::json!([ADDR]), serde_json::json!(format!("{ADDR}00")), serde_json::json!(ADDR.replace("0x", "0X"))].into_iter().enumerate() {
            let mut c = claims("k1", &format!("wb{i}"));
            c["wallet"] = bad.clone();
            assert_eq!(v.verify(&s.sign(&c), NOW, &want), Err(Reject::Malformed), "{bad}");
        }
        // Adding a wallet to a signed ticket breaks its signature.
        let signed = s.sign(&claims("k1", "w2"));
        let (p64, sig) = signed.split_once('.').unwrap();
        let mut forged: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(p64).unwrap()).unwrap();
        forged["wallet"] = ADDR.into();
        let forged = format!("{}.{sig}", URL_SAFE_NO_PAD.encode(serde_json::to_string(&forged).unwrap()));
        assert_eq!(v.verify(&forged, NOW, &want), Err(Reject::BadSignature));
    }

    fn want(peer: IpAddr) -> Expect<'static> {
        Expect { aud: AUD, peer, lan_ok: false }
    }

    fn verifier(s: &Signer) -> Verifier {
        Verifier::new(KeySet::new(vec![s.public()], None))
    }

    #[test]
    fn a_good_ticket_verifies_once() {
        let s = Signer::new("k1");
        let v = verifier(&s);
        let t = s.sign(&claims("k1", "j1"));
        let got = v.verify(&t, NOW + 5, &want(peer())).unwrap();
        assert_eq!((got.sub.as_str(), got.name.as_str(), got.standing.clone()), ("acct_1", "Ada_99", Standing::Ok));
        assert_eq!(v.verify(&t, NOW + 6, &want(peer())), Err(Reject::Replayed), "single use");
        // IPv4-mapped IPv6 peer is the IPv4 address; unknown keys are ignored.
        let mut c = claims("k1", "j2");
        c["future_field"] = serde_json::json!({"x": 1});
        let mapped: IpAddr = "::ffff:203.0.113.7".parse().unwrap();
        assert!(v.verify(&s.sign(&c), NOW, &want(mapped)).is_ok());
        // The skew: 30 s past exp still taken, 31 s not; iat up to 30 s ahead.
        assert!(v.verify(&s.sign(&claims("k1", "j3")), NOW + 90, &want(peer())).is_ok());
        assert_eq!(v.verify(&s.sign(&claims("k1", "j4")), NOW + 91, &want(peer())), Err(Reject::Expired));
        assert!(v.verify(&s.sign(&claims("k1", "j5")), NOW - 30, &want(peer())).is_ok());
        assert_eq!(v.verify(&s.sign(&claims("k1", "j6")), NOW - 31, &want(peer())), Err(Reject::NotYetValid));
    }

    #[test]
    fn negative_cases() {
        let s = Signer::new("k1");
        let v = verifier(&s);
        let p = peer();
        let with = |k: &str, val: Value, jti: &str| {
            let mut c = claims("k1", jti);
            c[k] = val;
            s.sign(&c)
        };
        // Wrong audience, wrong IP, the address only informational.
        assert_eq!(v.verify(&with("aud", "AA:BB".into(), "a"), NOW, &want(p)), Err(Reject::WrongServer));
        assert_eq!(v.verify(&with("aud", AUD.to_lowercase().into(), "a2"), NOW, &want(p)), Err(Reject::WrongServer), "the upper-case form only");
        assert_eq!(v.verify(&with("ip", "198.51.100.1".into(), "b"), NOW, &want(p)), Err(Reject::WrongIp));
        assert_eq!(v.verify(&with("ip", "not an ip".into(), "b2"), NOW, &want(p)), Err(Reject::WrongIp));
        assert!(v.verify(&with("addr", "other.example:1".into(), "c"), NOW, &want(p)).is_ok());
        // Expired / future iat / too long a life.
        assert_eq!(v.verify(&with("exp", (NOW - 31).into(), "d"), NOW, &want(p)), Err(Reject::Malformed), "exp before iat");
        let old = s.sign(&serde_json::json!({"v":1,"kid":"k1","sub":"a","name":"Ada","aud":AUD,"addr":"x:1","ip":"203.0.113.7","iat":NOW - 200,"exp":NOW - 140,"jti":"e","standing":"ok"}));
        assert_eq!(v.verify(&old, NOW, &want(p)), Err(Reject::Expired));
        assert_eq!(v.verify(&with("iat", (NOW + 40).into(), "f"), NOW, &want(p)), Err(Reject::NotYetValid), "iat 40 s ahead");
        assert_eq!(v.verify(&with("iat", (NOW + 61).into(), "f2"), NOW, &want(p)), Err(Reject::Malformed), "exp before iat");
        let future = s.sign(&serde_json::json!({"v":1,"kid":"k1","sub":"a","name":"Ada","aud":AUD,"addr":"x:1","ip":"203.0.113.7","iat":NOW + 100,"exp":NOW + 160,"jti":"g","standing":"ok"}));
        assert_eq!(v.verify(&future, NOW, &want(p)), Err(Reject::NotYetValid));
        assert_eq!(v.verify(&with("exp", (NOW + 61).into(), "h"), NOW, &want(p)), Err(Reject::Malformed), "more than 60 s of life");
        // Unknown kid (no fetch configured), tampered payload, wrong key.
        let other = Signer::new("k2");
        assert_eq!(v.verify(&other.sign(&claims("k2", "i")), NOW, &want(p)), Err(Reject::UnknownKey));
        let good = s.sign(&claims("k1", "j"));
        let (p64, s64) = good.split_once('.').unwrap();
        let mut raw = URL_SAFE_NO_PAD.decode(p64).unwrap();
        let at = raw.windows(6).position(|w| w == b"acct_1").unwrap();
        raw[at + 5] = b'2';
        assert_eq!(v.verify(&format!("{}.{s64}", URL_SAFE_NO_PAD.encode(&raw)), NOW, &want(p)), Err(Reject::BadSignature), "tampered payload");
        let forged = other.sign(&claims("k1", "k"));
        assert_eq!(v.verify(&forged, NOW, &want(p)), Err(Reject::BadSignature), "signed by another key under our kid");
        // Malformed base64, parts, signature length, size.
        for bad in ["", "abc", "a.b.c", "!!!.abc", &format!("{p64}.{s64}="), &format!("{p64}=.{s64}"), &format!("{p64}.{}", &s64[..s64.len() - 2]), &format!("{p64}.{}", URL_SAFE_NO_PAD.encode([0u8; 65]))] {
            assert_eq!(v.verify(bad, NOW, &want(p)), Err(Reject::Malformed), "{bad:?}");
        }
        assert_eq!(v.verify(&"a".repeat(MAX_TICKET + 1), NOW, &want(p)), Err(Reject::Malformed));
        // Exact types.
        for (k, val) in [("v", Value::from(2)), ("v", Value::from(1.0)), ("v", "1".into()), ("iat", Value::from(1.5)), ("iat", "1".into()), ("sub", Value::from(5)), ("name", "a b".into()), ("name", "ab".into()), ("standing", "maybe".into()), ("jti", Value::Null)] {
            assert_eq!(v.verify(&with(k, val.clone(), &format!("t-{k}-{val}")), NOW, &want(p)), Err(Reject::Malformed), "{k}={val}");
        }
        let mut no_jti = claims("k1", "x");
        no_jti.as_object_mut().unwrap().remove("jti");
        assert_eq!(v.verify(&s.sign(&no_jti), NOW, &want(p)), Err(Reject::Malformed));
        assert_eq!(v.verify(&s.sign_raw(b"[1,2]"), NOW, &want(p)), Err(Reject::Malformed));
        assert_eq!(v.verify(&s.sign_raw(b"{\"kid\":\"k1\""), NOW, &want(p)), Err(Reject::Malformed));
        // Nothing above was "accepted": the good ticket still works once.
        assert!(v.verify(&good, NOW, &want(p)).is_ok());
    }

    /// ring takes both the low-S and the high-S (n - s) form of a valid signature; the jti still makes
    /// the re-encoded ticket a replay.
    #[test]
    fn high_s_is_the_same_ticket() {
        let s = Signer::new("k1");
        let v = verifier(&s);
        let t = s.sign(&claims("k1", "hs"));
        let (p64, s64) = t.split_once('.').unwrap();
        let sig = URL_SAFE_NO_PAD.decode(s64).unwrap();
        // n of P-256, big-endian.
        let n: [u8; 32] = [0xFF, 0xFF, 0xFF, 0xFF, 0x00, 0x00, 0x00, 0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xBC, 0xE6, 0xFA, 0xAD, 0xA7, 0x17, 0x9E, 0x84, 0xF3, 0xB9, 0xCA, 0xC2, 0xFC, 0x63, 0x25, 0x51];
        let mut flipped = [0u8; 32];
        let mut borrow = 0i16;
        for i in (0..32).rev() {
            let d = n[i] as i16 - sig[32 + i] as i16 - borrow;
            borrow = i16::from(d < 0);
            flipped[i] = (d + if d < 0 { 256 } else { 0 }) as u8;
        }
        let mut other = sig[..32].to_vec();
        other.extend_from_slice(&flipped);
        let t2 = format!("{p64}.{}", URL_SAFE_NO_PAD.encode(&other));
        assert!(v.verify(&t2, NOW, &want(peer())).is_ok(), "ring verifies the other S as well");
        assert_eq!(v.verify(&t, NOW, &want(peer())), Err(Reject::Replayed), "same jti: refused");
    }

    #[test]
    fn banned_standing_and_lan_rule() {
        let s = Signer::new("k1");
        let v = verifier(&s);
        let mut c = claims("k1", "b1");
        c["standing"] = "banned".into();
        c["ban"] = serde_json::json!({"scope":"network","reason":"malware","until":null});
        assert_eq!(v.verify(&s.sign(&c), NOW, &want(peer())).unwrap().standing, Standing::Banned { reason: "malware".into(), until: None });
        c["jti"] = "b2".into();
        c["ban"] = serde_json::json!({"scope":"network","reason":"<script>","until":NOW + 99});
        assert_eq!(v.verify(&s.sign(&c), NOW, &want(peer())).unwrap().standing, Standing::Banned { reason: "policy".into(), until: Some(NOW + 99) }, "untrusted reason text is not passed on");
        c["jti"] = "b3".into();
        c.as_object_mut().unwrap().remove("ban");
        assert_eq!(v.verify(&s.sign(&c), NOW, &want(peer())), Err(Reject::Malformed), "banned needs its ban");
        // A LAN peer with a different (public) ticket ip: only with lan_ok; a public peer never.
        let lan: IpAddr = "192.168.1.20".parse().unwrap();
        assert_eq!(v.verify(&s.sign(&claims("k1", "l1")), NOW, &want(lan)), Err(Reject::WrongIp));
        assert!(v.verify(&s.sign(&claims("k1", "l2")), NOW, &Expect { lan_ok: true, ..want(lan) }).is_ok());
        assert!(v.verify(&s.sign(&claims("k1", "l3")), NOW, &Expect { lan_ok: true, ..want(IpAddr::V4(Ipv4Addr::LOCALHOST)) }).is_ok());
        let public: IpAddr = "198.51.100.9".parse().unwrap();
        assert_eq!(v.verify(&s.sign(&claims("k1", "l4")), NOW, &Expect { lan_ok: true, ..want(public) }), Err(Reject::WrongIp), "never a public peer");
        for (ip, local) in [("10.1.2.3", true), ("172.31.0.1", true), ("172.32.0.1", false), ("fd00::1", true), ("::1", true), ("::ffff:192.168.0.1", true), ("2001:db8::1", false), ("100.64.0.1", false)] {
            assert_eq!(local_or_private(ip.parse().unwrap()), local, "{ip}");
        }
    }

    #[test]
    fn keys_from_the_service() {
        let s = Signer::new("k9");
        let pk = s.public();
        let jwk: Value = serde_json::from_str(&s.jwk()).unwrap();
        let body = serde_json::json!({"keys":[
            {"kid":"k9","alg":"ES256","x":jwk["x"],"y":jwk["y"],"not_after":null},
            {"kid":"old","alg":"ES256","x":jwk["x"],"y":jwk["y"],"not_after":"2026-12-01T10:02:03Z"},
            {"kid":"num","alg":"ES256","x":jwk["x"],"y":jwk["y"],"not_after":NOW},
            {"kid":"rsa","alg":"RS256","x":"a","y":"b"},
            {"kid":"short","alg":"ES256","x":"AAAA","y":"AAAA"}
        ]})
        .to_string();
        let keys = parse_keys(body.as_bytes()).unwrap();
        assert_eq!(keys.iter().map(|k| k.kid.as_str()).collect::<Vec<_>>(), vec!["k9", "old", "num"]);
        assert_eq!(keys[1].not_after, Some(NOW));
        assert_eq!(parse_rfc3339("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_rfc3339("2000-02-29T00:00:00Z"), Some(951_782_400));
        assert_eq!(parse_rfc3339("2026-13-01T00:00:00Z"), None);
        assert!(parse_keys(b"{}").is_err());
        // Fetched on an unknown kid, at most once a minute; an expired key isn't used; the cache survives an outage.
        let calls = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let (c2, fetched) = (calls.clone(), keys.clone());
        let up = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let up2 = up.clone();
        let fetch: Fetch = Arc::new(move || {
            c2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if up2.load(std::sync::atomic::Ordering::SeqCst) { Ok(fetched.clone()) } else { Err("down".into()) }
        });
        let set = KeySet::new(vec![], Some(fetch));
        assert_eq!(set.find("k9", NOW).map(|k| k.kid), Some("k9".into()));
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(set.find("old", NOW + 1).is_none(), "past its not_after");
        assert!(set.find("nope", NOW + 2).is_none());
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1, "no refetch within a minute");
        up.store(false, std::sync::atomic::Ordering::SeqCst);
        assert!(set.find("nope", NOW + 61).is_none());
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2, "an unknown kid refetches after a minute");
        assert_eq!(set.find("k9", NOW + 4000).map(|k| k.kid), Some("k9".into()), "the service down: cached keys keep working");
        assert_eq!(pk, keys[0].clone());
        // A development key as `--print-key` prints it.
        assert_eq!(parse_trust_key(&s.jwk()), Some(pk));
        assert_eq!(parse_trust_key("{\"kid\":\"x\",\"alg\":\"RS256\",\"x\":\"a\",\"y\":\"b\"}"), None);
        // The production key is built in and parses: a server verifies tickets with the service unreachable.
        let built = KeySet::with_built_in(vec![], None);
        assert!(BUILT_IN_KEYS.iter().all(|(k, ..)| built.find(k, NOW).is_some()) && !built.is_empty());
    }
}
