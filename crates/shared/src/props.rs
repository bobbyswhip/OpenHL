//! The property registry (docs/design/plugins.md §12): every gameplay tunable is a typed,
//! documented property with a default, overridable by the server owner (`server.toml`), by
//! plugins and by the console, and `docs/properties/*.md` is generated from it.
//!
//! **Declaring.** A module turns its constants into [`Tunable`] statics with [`tunables!`]:
//!
//! ```ignore
//! shared::tunables! {
//!     prefix = "combat";
//!     /// Seconds a knocked-out player lies down before the infirmary respawn.
//!     #[prop(unit = "s", min = 0.0, max = 120.0)]
//!     pub static KO_SECS: f32 = 5.0;
//!     /// Movement speed multiplier while slowed (Arresto Momentum).
//!     #[prop(min = 0.0, max = 1.0, scope = Predicted, reload = Restart)]
//!     pub static SLOW_FACTOR: f32 = 0.35;
//! }
//! ```
//!
//! Call sites read `KO_SECS.get()` (a read lock and a copy; cheap enough for per-hit and
//! per-body-per-tick use). The doc comment *is* the property's documentation. Keys are
//! `<prefix>.<lower-cased static name>` (`combat.ko_secs`).
//!
//! **Registering.** Each group's `register()` puts its statics in the process-wide registry
//! ([`register`]); the server registers every group at startup, the client the `shared` ones it
//! simulates with (it receives `replicated`/`predicted` values in `plugin_ui::PropertySync`).
//!
//! **Layers** ([`Layers`], lowest → highest): code default < `server.toml` < plugins < console;
//! keys listed as locked ignore the plugin layer. The effective value is written into the
//! [`Tunable`]; [`revision`] bumps on every change so systems can cheaply notice.
//!
//! **Scope** says who reads a property: `Server` only, `Replicated` (clients show it), or
//! `Predicted` (client simulation reads it: boot-locked in v1, i.e. `Reload::Restart`).

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        RwLock,
        atomic::{AtomicU8, AtomicU64, Ordering},
    },
};

use serde::{Deserialize, Serialize};

/// A property value on the wire and in config files.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub enum PropValue {
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    ListF(Vec<f64>),
    ListS(Vec<String>),
}

impl std::fmt::Display for PropValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PropValue::Bool(b) => write!(f, "{b}"),
            PropValue::Int(i) => write!(f, "{i}"),
            PropValue::Float(x) => write!(f, "{}", fmt_f(*x)),
            PropValue::Str(s) => write!(f, "\"{s}\""),
            PropValue::ListF(v) => write!(f, "[{}]", v.iter().map(|x| fmt_f(*x)).collect::<Vec<_>>().join(", ")),
            PropValue::ListS(v) => write!(f, "[{}]", v.iter().map(|s| format!("\"{s}\"")).collect::<Vec<_>>().join(", ")),
        }
    }
}

fn fmt_f(x: f64) -> String {
    // f32 sources widen to f64 with noise (0.35f32 = 0.3499999940395355): print the shortest form
    // that round-trips through f32 when it is one.
    let as32 = x as f32;
    if as32 as f64 == x {
        let s = format!("{as32}");
        if s.contains('.') || s.contains('e') || s.contains("inf") || s.contains("NaN") { s } else { format!("{s}.0") }
    } else {
        format!("{x}")
    }
}

impl PropValue {
    /// Parses console / TOML-ish text as a value of type `ty` (a [`PropType::TY`] name).
    pub fn parse(ty: &str, s: &str) -> Result<PropValue, String> {
        let s = s.trim();
        let unq = |t: &str| t.trim().trim_matches('"').to_owned();
        let list = |t: &str| -> Vec<String> {
            let t = t.trim().trim_start_matches('[').trim_end_matches(']');
            if t.trim().is_empty() { vec![] } else { t.split(',').map(|x| x.trim().to_owned()).collect() }
        };
        Ok(match ty {
            "bool" => PropValue::Bool(s.parse().map_err(|_| format!("{s:?}: true or false"))?),
            "f32" | "f64" => PropValue::Float(s.parse().map_err(|_| format!("{s:?}: a number"))?),
            "string" => PropValue::Str(unq(s)),
            // A structured property: its JSON text, as given.
            "table" => PropValue::Str(s.to_owned()),
            "list<f32>" | "list<f64>" => PropValue::ListF(list(s).iter().map(|x| x.parse::<f64>().map_err(|_| format!("{x:?}: a number"))).collect::<Result<_, _>>()?),
            "list<string>" => PropValue::ListS(list(s).iter().map(|x| unq(x)).collect()),
            _ => PropValue::Int(s.parse().map_err(|_| format!("{s:?}: an integer"))?),
        })
    }

    fn as_f64(&self) -> Option<f64> {
        match self {
            PropValue::Int(i) => Some(*i as f64),
            PropValue::Float(f) => Some(*f),
            _ => None,
        }
    }
}

/// Who reads a property.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Scope {
    /// Only the server.
    Server,
    /// Clients show it (HUD, UI); synced on change.
    Replicated,
    /// Client prediction simulates with it; must match the server on every tick.
    Predicted,
}

/// When a change takes effect.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Reload {
    Live,
    Restart,
}

/// Declaration metadata (`#[prop(...)]`).
#[derive(Clone, Copy, Debug)]
pub struct Meta {
    pub unit: &'static str,
    /// NaN = unbounded.
    pub min: f64,
    pub max: f64,
    pub scope: Scope,
    pub reload: Reload,
    /// Allowed values of a string property (empty = any).
    pub choices: &'static [&'static str],
}

impl Meta {
    pub const DEFAULT: Meta = Meta { unit: "", min: f64::NAN, max: f64::NAN, scope: Scope::Server, reload: Reload::Live, choices: &[] };
}

/// A property's full declaration (what the docs and `/prop` show).
#[derive(Clone, Debug)]
pub struct PropDecl {
    pub key: String,
    pub ty: &'static str,
    pub default: PropValue,
    pub doc: String,
    pub meta: Meta,
    /// Source file that declares it (`file!()`).
    pub source: &'static str,
}

impl PropDecl {
    /// Type and range check a candidate value (ints may be given as floats with no fraction).
    pub fn check(&self, v: &PropValue) -> Result<PropValue, String> {
        let v = match (self.ty, v) {
            ("f32" | "f64", PropValue::Int(i)) => PropValue::Float(*i as f64),
            (t, PropValue::Float(f)) if is_int(t) && f.fract() == 0.0 => PropValue::Int(*f as i64),
            ("list<f32>" | "list<f64>", PropValue::ListS(s)) if s.is_empty() => PropValue::ListF(vec![]),
            _ => v.clone(),
        };
        let kind_ok = match (&v, self.ty) {
            (PropValue::Bool(_), "bool") | (PropValue::Float(_), "f32" | "f64") | (PropValue::Str(_), "string" | "table") => true,
            (PropValue::ListF(_), "list<f32>" | "list<f64>") | (PropValue::ListS(_), "list<string>") => true,
            (PropValue::Int(_), t) => is_int(t),
            _ => false,
        };
        if !kind_ok {
            return Err(format!("{}: expected {}, got {v}", self.key, self.ty));
        }
        // NaN and infinities pass every min/max comparison: refused outright (they would reach
        // movement and physics: docs/design/security.md "Floats").
        if v.as_f64().is_some_and(|x| !x.is_finite()) || matches!(&v, PropValue::ListF(l) if l.iter().any(|x| !x.is_finite())) {
            return Err(format!("{}: not a finite number", self.key));
        }
        if let Some(x) = v.as_f64() {
            if !self.meta.min.is_nan() && x < self.meta.min {
                return Err(format!("{}: {x} is below the minimum {}", self.key, self.meta.min));
            }
            if !self.meta.max.is_nan() && x > self.meta.max {
                return Err(format!("{}: {x} is above the maximum {}", self.key, self.meta.max));
            }
        }
        if let (PropValue::Str(s), false) = (&v, self.meta.choices.is_empty())
            && !self.meta.choices.contains(&s.as_str())
        {
            return Err(format!("{}: {s:?} is not one of {:?}", self.key, self.meta.choices));
        }
        Ok(v)
    }
}

fn is_int(t: &str) -> bool {
    matches!(t, "u8" | "u16" | "u32" | "u64" | "usize" | "i8" | "i16" | "i32" | "i64")
}

/// A Rust type a property can hold.
pub trait PropType: Clone + Send + Sync + 'static {
    const TY: &'static str;
    fn to_value(&self) -> PropValue;
    fn from_value(v: &PropValue) -> Option<Self>;
    /// Scalars fit in 64 bits: [`Tunable::get`] then reads an atomic (no lock).
    fn to_bits(&self) -> Option<u64> {
        None
    }
    fn from_bits(_bits: u64) -> Self {
        unreachable!("from_bits on a non-scalar property type")
    }
}

macro_rules! int_prop {
    ($($t:ty),*) => {$(
        impl PropType for $t {
            const TY: &'static str = stringify!($t);
            fn to_value(&self) -> PropValue { PropValue::Int(*self as i64) }
            fn from_value(v: &PropValue) -> Option<Self> {
                match v { PropValue::Int(i) => <$t>::try_from(*i).ok(), _ => None }
            }
            fn to_bits(&self) -> Option<u64> { Some(*self as i64 as u64) }
            fn from_bits(b: u64) -> Self { b as i64 as $t }
        }
    )*};
}
int_prop!(u8, u16, u32, u64, usize, i8, i16, i32, i64);

impl PropType for f32 {
    const TY: &'static str = "f32";
    fn to_value(&self) -> PropValue {
        PropValue::Float(*self as f64)
    }
    fn from_value(v: &PropValue) -> Option<Self> {
        v.as_f64().map(|x| x as f32)
    }
    fn to_bits(&self) -> Option<u64> {
        Some(f32::to_bits(*self) as u64)
    }
    fn from_bits(b: u64) -> Self {
        f32::from_bits(b as u32)
    }
}
impl PropType for f64 {
    const TY: &'static str = "f64";
    fn to_value(&self) -> PropValue {
        PropValue::Float(*self)
    }
    fn from_value(v: &PropValue) -> Option<Self> {
        v.as_f64()
    }
    fn to_bits(&self) -> Option<u64> {
        Some(f64::to_bits(*self))
    }
    fn from_bits(b: u64) -> Self {
        f64::from_bits(b)
    }
}
impl PropType for bool {
    const TY: &'static str = "bool";
    fn to_value(&self) -> PropValue {
        PropValue::Bool(*self)
    }
    fn from_value(v: &PropValue) -> Option<Self> {
        match v {
            PropValue::Bool(b) => Some(*b),
            _ => None,
        }
    }
    fn to_bits(&self) -> Option<u64> {
        Some(*self as u64)
    }
    fn from_bits(b: u64) -> Self {
        b != 0
    }
}
impl PropType for String {
    const TY: &'static str = "string";
    fn to_value(&self) -> PropValue {
        PropValue::Str(self.clone())
    }
    fn from_value(v: &PropValue) -> Option<Self> {
        match v {
            PropValue::Str(s) => Some(s.clone()),
            _ => None,
        }
    }
}
impl PropType for Vec<f32> {
    const TY: &'static str = "list<f32>";
    fn to_value(&self) -> PropValue {
        PropValue::ListF(self.iter().map(|x| *x as f64).collect())
    }
    fn from_value(v: &PropValue) -> Option<Self> {
        match v {
            PropValue::ListF(l) => Some(l.iter().map(|x| *x as f32).collect()),
            _ => None,
        }
    }
}
/// A structured property (a table, or records in a list): the value is JSON text in
/// [`PropValue::Str`] (the console and plugins), and a real TOML table under its key in
/// `server.toml` (`[properties.dungeon.loot]`). Its docs show the default as a JSON block.
#[derive(Clone, Debug, PartialEq)]
pub struct Table<T>(pub T);

#[cfg(feature = "net")]
impl<T: Serialize + serde::de::DeserializeOwned + Clone + Send + Sync + 'static> PropType for Table<T> {
    const TY: &'static str = "table";
    fn to_value(&self) -> PropValue {
        PropValue::Str(serde_json::to_string(&self.0).unwrap_or_default())
    }
    fn from_value(v: &PropValue) -> Option<Self> {
        match v {
            PropValue::Str(s) => serde_json::from_str(s).ok().map(Table),
            _ => None,
        }
    }
}

impl PropType for Vec<String> {
    const TY: &'static str = "list<string>";
    fn to_value(&self) -> PropValue {
        PropValue::ListS(self.clone())
    }
    fn from_value(v: &PropValue) -> Option<Self> {
        match v {
            PropValue::ListS(l) => Some(l.clone()),
            _ => None,
        }
    }
}

static REVISION: AtomicU64 = AtomicU64::new(0);

/// Bumps on every effective-value change anywhere; poll it to notice changes cheaply.
pub fn revision() -> u64 {
    REVISION.load(Ordering::Relaxed)
}

/// One property, held in a `static`.
pub struct Tunable<T: PropType> {
    raw_key: &'static str,
    doc: &'static str,
    meta: Meta,
    default: fn() -> T,
    source: &'static str,
    /// 0: the default is in effect; 1: `bits` holds the override (scalars); 2: `cur` holds it.
    mode: AtomicU8,
    bits: AtomicU64,
    cur: RwLock<Option<T>>,
}

impl<T: PropType> Tunable<T> {
    #[doc(hidden)]
    pub const fn new(raw_key: &'static str, doc: &'static str, meta: Meta, default: fn() -> T, source: &'static str) -> Self {
        Tunable { raw_key, doc, meta, default, source, mode: AtomicU8::new(0), bits: AtomicU64::new(0), cur: RwLock::new(None) }
    }

    /// The effective value. Scalars cost one atomic load (safe in per-body, per-tick loops).
    #[inline]
    pub fn get(&self) -> T {
        match self.mode.load(Ordering::Acquire) {
            0 => (self.default)(),
            1 => T::from_bits(self.bits.load(Ordering::Acquire)),
            _ => match self.cur.read() {
                Ok(g) => g.clone().unwrap_or_else(self.default),
                Err(_) => (self.default)(),
            },
        }
    }

    pub fn default_value(&self) -> T {
        (self.default)()
    }
}

/// Object-safe view of a [`Tunable`] for the registry.
pub trait AnyProp: Sync {
    fn decl(&self) -> PropDecl;
    fn key(&self) -> String;
    fn value(&self) -> PropValue;
    /// Writes an already-[`PropDecl::check`]ed effective value (`None` = back to default).
    fn put(&self, v: Option<&PropValue>) -> Result<(), String>;
    /// Does `v` convert to the Rust type (a table's JSON parses, an integer fits)?
    fn accepts(&self, v: &PropValue) -> bool;
}

impl<T: PropType> AnyProp for Tunable<T> {
    fn key(&self) -> String {
        self.raw_key.to_ascii_lowercase()
    }
    fn decl(&self) -> PropDecl {
        PropDecl {
            key: self.key(),
            ty: T::TY,
            default: (self.default)().to_value(),
            doc: self.doc.lines().map(str::trim).collect::<Vec<_>>().join("\n").trim().to_owned(),
            meta: self.meta,
            source: self.source,
        }
    }
    fn value(&self) -> PropValue {
        self.get().to_value()
    }
    fn accepts(&self, v: &PropValue) -> bool {
        T::from_value(v).is_some()
    }
    fn put(&self, v: Option<&PropValue>) -> Result<(), String> {
        let new = match v {
            Some(v) => Some(T::from_value(v).ok_or_else(|| format!("{}: not a {}", self.key(), T::TY))?),
            None => None,
        };
        match new.as_ref().map(|v| v.to_bits()) {
            None => self.mode.store(0, Ordering::Release),
            Some(Some(b)) => {
                self.bits.store(b, Ordering::Release);
                self.mode.store(1, Ordering::Release);
            }
            Some(None) => {
                if let Ok(mut g) = self.cur.write() {
                    *g = new;
                }
                self.mode.store(2, Ordering::Release);
            }
        }
        REVISION.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

/// Declares a group of [`Tunable`] statics plus `pub fn register()` (see the module docs).
#[macro_export]
macro_rules! tunables {
    (
        prefix = $prefix:literal;
        $(
            $(#[doc = $doc:literal])*
            #[prop($($mk:ident = $mv:expr),* $(,)?)]
            $vis:vis static $name:ident : $ty:ty = $def:expr;
        )*
    ) => {
        $(
            $(#[doc = $doc])*
            $vis static $name: $crate::props::Tunable<$ty> = $crate::props::Tunable::new(
                concat!($prefix, ".", stringify!($name)),
                concat!($($doc, "\n",)*),
                {
                    #[allow(unused_imports)]
                    use $crate::props::{Reload::*, Scope::*};
                    $crate::props::Meta { $($mk: $mv,)* ..$crate::props::Meta::DEFAULT }
                },
                { fn __default() -> $ty { $def } __default },
                file!(),
            );
        )*
        /// Puts this group's properties into the process-wide registry (idempotent).
        pub fn register() {
            $crate::props::register(&[$(&$name),*]);
        }
    };
}

static REGISTRY: RwLock<BTreeMap<String, &'static dyn AnyProp>> = RwLock::new(BTreeMap::new());

/// Adds properties to the process-wide registry (a key registered twice keeps the first).
pub fn register(props: &[&'static dyn AnyProp]) {
    if let Ok(mut r) = REGISTRY.write() {
        for p in props {
            r.entry(p.key()).or_insert(*p);
        }
    }
}

/// Every registered declaration, sorted by key.
pub fn decls() -> Vec<PropDecl> {
    REGISTRY.read().map(|r| r.values().map(|p| p.decl()).collect()).unwrap_or_default()
}

pub fn decl(key: &str) -> Option<PropDecl> {
    REGISTRY.read().ok()?.get(key).map(|p| p.decl())
}

/// The effective value of a registered key.
pub fn get(key: &str) -> Option<PropValue> {
    REGISTRY.read().ok()?.get(key).map(|p| p.value())
}

fn accepts(key: &str, v: &PropValue) -> bool {
    REGISTRY.read().ok().and_then(|r| r.get(key).map(|p| p.accepts(v))).unwrap_or(false)
}

fn put(key: &str, v: Option<&PropValue>) -> Result<(), String> {
    let r = REGISTRY.read().map_err(|_| "registry poisoned".to_owned())?;
    let p = r.get(key).ok_or_else(|| format!("unknown property {key}"))?;
    p.put(v)
}

/// Client side: applies a server's [`crate::plugin_ui::PropertySync`] entries (unknown keys and
/// bad values are skipped and returned as messages).
/// Most entries one [`apply_remote`] call reads (the registry has a few hundred keys).
pub const MAX_REMOTE_ENTRIES: usize = 4096;

pub fn apply_remote(entries: &[(String, PropValue)], full: bool) -> Vec<String> {
    let mut errs = vec![];
    if full {
        let keys: Vec<String> = REGISTRY.read().map(|r| r.keys().cloned().collect()).unwrap_or_default();
        for k in keys {
            let d = decl(&k);
            if d.is_some_and(|d| d.meta.scope != Scope::Server) && !entries.iter().any(|(e, _)| *e == k) {
                let _ = put(&k, None);
            }
        }
    }
    for (k, v) in entries.iter().take(MAX_REMOTE_ENTRIES) {
        // A server-scope property is never set from the network (it is the server's own).
        let remote_ok = |d: &PropDecl| if d.meta.scope == Scope::Server { Err(format!("{k}: server-only property")) } else { d.check(v) };
        match decl(k).ok_or_else(|| format!("unknown property {}", crate::untrusted::log_text(k))).and_then(|d| remote_ok(&d)) {
            Ok(v) => {
                if let Err(e) = put(k, Some(&v)) {
                    errs.push(e);
                }
            }
            Err(e) => errs.push(e),
        }
    }
    errs
}

/// Which layer set a property's effective value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    Default,
    ServerToml,
    Plugin(String),
    Console,
}

impl std::fmt::Display for Source {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Source::Default => write!(f, "default"),
            Source::ServerToml => write!(f, "server.toml"),
            Source::Plugin(p) => write!(f, "plugin {p}"),
            Source::Console => write!(f, "console"),
        }
    }
}

/// The override layers (server side). Every mutation recomputes the key's effective value and
/// writes it into the registry.
#[derive(Default, Debug)]
pub struct Layers {
    toml: BTreeMap<String, PropValue>,
    /// key → (plugin id, value), in the order plugins set them (the last one wins).
    plugins: BTreeMap<String, Vec<(String, PropValue)>>,
    console: BTreeMap<String, PropValue>,
    locked: BTreeSet<String>,
    /// Restart-only keys changed at runtime (reported once).
    pub pending_restart: BTreeSet<String>,
    booted: bool,
}

impl Layers {
    /// Ends the boot phase: from now on `Reload::Restart` keys refuse runtime changes.
    pub fn finish_boot(&mut self) {
        self.booted = true;
    }

    /// Locks `key` against plugins (and drops any plugin override already in effect).
    pub fn lock(&mut self, key: &str) {
        self.locked.insert(key.to_owned());
        let _ = self.apply(key);
    }

    pub fn locked(&self, key: &str) -> bool {
        self.locked.contains(key)
    }

    fn checked(&self, key: &str, v: &PropValue) -> Result<(PropDecl, PropValue), String> {
        let d = decl(key).ok_or_else(|| format!("unknown property {key}"))?;
        let v = d.check(v)?;
        if !accepts(key, &v) {
            return Err(format!("{key}: not a valid {}{}", d.ty, if d.ty == "table" { " (see its default in docs/properties)" } else { "" }));
        }
        Ok((d, v))
    }

    fn restart_gate(&mut self, d: &PropDecl) -> Result<(), String> {
        if self.booted && d.meta.reload == Reload::Restart {
            self.pending_restart.insert(d.key.clone());
            return Err(format!("{} takes effect on restart only (reload = restart)", d.key));
        }
        Ok(())
    }

    pub fn set_toml(&mut self, key: &str, v: &PropValue) -> Result<(), String> {
        let (d, v) = self.checked(key, v)?;
        self.restart_gate(&d)?;
        self.toml.insert(key.to_owned(), v);
        self.apply(key)
    }

    pub fn set_plugin(&mut self, plugin: &str, key: &str, v: &PropValue) -> Result<(), String> {
        if self.locked(key) {
            return Err(format!("{key} is locked by the server owner ([properties.locked])"));
        }
        let (d, v) = self.checked(key, v)?;
        self.restart_gate(&d)?;
        let l = self.plugins.entry(key.to_owned()).or_default();
        l.retain(|(p, _)| p != plugin);
        l.push((plugin.to_owned(), v));
        self.apply(key)
    }

    /// Drops one plugin's override of `key` (or every override of that plugin with `key = None`).
    pub fn clear_plugin(&mut self, plugin: &str, key: Option<&str>) {
        let keys: Vec<String> = match key {
            Some(k) => vec![k.to_owned()],
            None => self.plugins.iter().filter(|(_, l)| l.iter().any(|(p, _)| p == plugin)).map(|(k, _)| k.clone()).collect(),
        };
        for k in keys {
            if let Some(l) = self.plugins.get_mut(&k) {
                l.retain(|(p, _)| p != plugin);
            }
            let _ = self.apply(&k);
        }
    }

    pub fn set_console(&mut self, key: &str, v: &PropValue) -> Result<(), String> {
        let (d, v) = self.checked(key, v)?;
        self.restart_gate(&d)?;
        self.console.insert(key.to_owned(), v);
        self.apply(key)
    }

    pub fn reset_console(&mut self, key: &str) -> Result<(), String> {
        self.console.remove(key);
        self.apply(key)
    }

    /// The winning layer's value for `key` and where it came from.
    pub fn effective(&self, key: &str) -> (Option<&PropValue>, Source) {
        if let Some(v) = self.console.get(key) {
            return (Some(v), Source::Console);
        }
        if !self.locked(key)
            && let Some((p, v)) = self.plugins.get(key).and_then(|l| l.last())
        {
            return (Some(v), Source::Plugin(p.clone()));
        }
        if let Some(v) = self.toml.get(key) {
            return (Some(v), Source::ServerToml);
        }
        (None, Source::Default)
    }

    /// Console overrides, for persisting across restarts.
    pub fn console_overrides(&self) -> &BTreeMap<String, PropValue> {
        &self.console
    }

    fn apply(&self, key: &str) -> Result<(), String> {
        let (v, _) = self.effective(key);
        put(key, v)
    }
}

#[cfg(feature = "net")]
/// Flattens a TOML-like nested table (from `server.toml [properties]`) into dotted keys.
pub fn flatten(prefix: &str, out: &mut Vec<(String, PropValue)>, v: &serde_json::Value) {
    use serde_json::Value as J;
    let key = |k: &str| if prefix.is_empty() { k.to_owned() } else { format!("{prefix}.{k}") };
    match v {
        J::Object(m) => {
            for (k, v) in m {
                // A `table` property takes its whole subtree, as JSON.
                if decl(&key(k)).is_some_and(|d| d.ty == "table") {
                    out.push((key(k), PropValue::Str(v.to_string())));
                    continue;
                }
                match v {
                    J::Object(_) => flatten(&key(k), out, v),
                    _ => {
                        if let Some(pv) = json_value(v) {
                            out.push((key(k), pv));
                        }
                    }
                }
            }
        }
        _ => {
            if let Some(pv) = json_value(v) {
                out.push((prefix.to_owned(), pv));
            }
        }
    }
}

#[cfg(feature = "net")]
fn json_value(v: &serde_json::Value) -> Option<PropValue> {
    use serde_json::Value as J;
    Some(match v {
        J::Bool(b) => PropValue::Bool(*b),
        J::Number(n) => match n.as_i64() {
            Some(i) => PropValue::Int(i),
            None => PropValue::Float(n.as_f64()?),
        },
        J::String(s) => PropValue::Str(s.clone()),
        J::Array(a) if a.iter().all(|x| x.is_number()) => PropValue::ListF(a.iter().filter_map(|x| x.as_f64()).collect()),
        J::Array(a) => PropValue::ListS(a.iter().map(|x| x.as_str().map_or_else(|| x.to_string(), str::to_owned)).collect()),
        J::Null | J::Object(_) => return None,
    })
}

fn pretty_json(s: &str) -> String {
    #[cfg(feature = "net")]
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(s)
        && let Ok(p) = serde_json::to_string_pretty(&v)
    {
        return p;
    }
    s.to_owned()
}

/// Markdown docs for every registered property (`openhl-server props dump`): `README.md` plus
/// one page per namespace (the key's first segment). Returns (file name, contents).
pub fn render_docs() -> Vec<(String, String)> {
    let all = decls();
    let mut by_ns: BTreeMap<String, Vec<PropDecl>> = BTreeMap::new();
    for d in all {
        let ns = d.key.split('.').next().unwrap_or("misc").to_owned();
        by_ns.entry(ns).or_default().push(d);
    }
    let esc = |s: &str| s.replace('|', "\\|").replace('\n', " ");
    let mut files = vec![];
    let mut index = String::from(
        "# Server properties\n\n\
         <!-- GENERATED by `openhl-server props dump` from the property registry (crates/shared/src/props.rs). Do not edit by hand; `props dump --check` fails when this is stale. -->\n\n\
         Every gameplay tunable of the server is a typed, documented property (docs/design/plugins.md §12).\n\n\
         **Layers** (lowest → highest): the code default < `server.toml` `[properties]` < plugins (`properties.set`) < the console (`/prop set`).\n\
         Keys listed in `[properties.locked]` ignore the plugin layer. `/prop get <key>` shows the effective value and which layer set it.\n\n\
         **Scope**: `server` = only the server reads it; `replicated` = clients show it (synced on change); `predicted` = client prediction\n\
         simulates with it (changes need a restart in v1).\n\n\
         **Reload**: `live` = takes effect at once; `restart` = set it in `server.toml` and restart.\n\n\
         ```toml\n# server.toml\n[properties]\ncombat.ko_secs = 8.0\n\n[properties.locked]\nkeys = [\"pvp.default\"]\n```\n\n\
         | Namespace | Properties |\n|---|---:|\n",
    );
    for (ns, list) in &by_ns {
        index.push_str(&format!("| [{ns}]({ns}.md) | {} |\n", list.len()));
        let mut page = format!("# `{ns}.*` properties\n\n<!-- GENERATED by `openhl-server props dump`. Do not edit by hand. -->\n\n");
        page.push_str("| Key | Type | Default | Unit | Range | Scope | Reload | Description | Source |\n|---|---|---|---|---|---|---|---|---|\n");
        let mut tables = String::new();
        for d in list {
            let range = match (d.meta.min.is_nan(), d.meta.max.is_nan()) {
                (true, true) if d.meta.choices.is_empty() => String::new(),
                (true, true) => d.meta.choices.join(" / "),
                (false, true) => format!("≥ {}", fmt_f(d.meta.min)),
                (true, false) => format!("≤ {}", fmt_f(d.meta.max)),
                (false, false) => format!("{} – {}", fmt_f(d.meta.min), fmt_f(d.meta.max)),
            };
            page.push_str(&format!(
                "| `{}` | {} | `{}` | {} | {} | {} | {} | {} | `{}` |\n",
                d.key,
                d.ty,
                if d.ty == "table" { format!("see [below](#{})", d.key.replace('.', "")) } else { esc(&d.default.to_string()) },
                d.meta.unit,
                range,
                format!("{:?}", d.meta.scope).to_ascii_lowercase(),
                format!("{:?}", d.meta.reload).to_ascii_lowercase(),
                esc(&d.doc),
                d.source.replace('\\', "/"),
            ));
            if let (PropValue::Str(json), "table") = (&d.default, d.ty) {
                tables.push_str(&format!(
                    "\n## `{}`\n\n{}\n\nDefault (in `server.toml`, write it as a TOML table under `[properties.{}]`):\n\n```json\n{}\n```\n",
                    d.key,
                    d.doc,
                    d.key,
                    pretty_json(json)
                ));
            }
        }
        page.push_str(&tables);
        files.push((format!("{ns}.md"), page));
    }
    files.insert(0, ("README.md".to_owned(), index));
    files
}

#[cfg(test)]
mod tests {
    use super::*;

    crate::tunables! {
        prefix = "ztest";
        /// A float with a range.
        /// Second doc line.
        #[prop(unit = "s", min = 0.0, max = 10.0)]
        pub static SECS: f32 = 2.5;
        /// A predicted, restart-only flag.
        #[prop(scope = Predicted, reload = Restart)]
        pub static FLAG: bool = true;
        /// A string with choices.
        #[prop(choices = &["allow", "deny"])]
        pub static MODE: String = "allow".to_owned();
        /// A list.
        #[prop()]
        pub static ANGLES: Vec<f32> = vec![0.0, 60.0];
    }

    /// F7: NaN / infinities never pass a property check (they slip through min/max), and a
    /// server-scope key is never set from the network.
    #[test]
    fn non_finite_and_server_only_values_are_refused() {
        register();
        let d = decl("ztest.secs").unwrap();
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(d.check(&PropValue::Float(bad)).is_err(), "{bad}");
        }
        assert!(decl("ztest.angles").unwrap().check(&PropValue::ListF(vec![1.0, f64::NAN])).is_err());
        let errs = apply_remote(&[("ztest.secs".into(), PropValue::Float(3.0))], false);
        assert!(errs.iter().any(|e| e.contains("server-only")), "{errs:?}");
    }

    #[test]
    fn declare_get_layers() {
        register();
        let d = decl("ztest.secs").unwrap();
        assert_eq!(d.ty, "f32");
        assert_eq!(d.doc, "A float with a range.\nSecond doc line.");
        assert_eq!(d.meta.unit, "s");
        assert_eq!(SECS.get(), 2.5);
        assert_eq!(decl("ztest.flag").unwrap().meta.scope, Scope::Predicted);

        let mut l = Layers::default();
        l.set_toml("ztest.secs", &PropValue::Int(4)).unwrap();
        assert_eq!(SECS.get(), 4.0);
        l.set_plugin("p1", "ztest.secs", &PropValue::Float(5.0)).unwrap();
        l.set_plugin("p2", "ztest.secs", &PropValue::Float(6.0)).unwrap();
        assert_eq!(SECS.get(), 6.0);
        assert_eq!(l.effective("ztest.secs").1, Source::Plugin("p2".into()));
        assert!(l.set_plugin("p1", "ztest.secs", &PropValue::Float(11.0)).is_err(), "range");
        l.set_console("ztest.secs", &PropValue::Float(1.0)).unwrap();
        assert_eq!(SECS.get(), 1.0);
        l.reset_console("ztest.secs").unwrap();
        l.clear_plugin("p2", None);
        assert_eq!(SECS.get(), 5.0);
        l.lock("ztest.secs");
        assert!(l.set_plugin("p3", "ztest.secs", &PropValue::Float(3.0)).is_err());
        assert_eq!(SECS.get(), 4.0, "locked: the plugin layer is ignored");

        assert!(l.set_toml("ztest.mode", &PropValue::Str("maybe".into())).is_err());
        l.set_toml("ztest.mode", &PropValue::Str("deny".into())).unwrap();
        assert_eq!(MODE.get(), "deny");

        l.finish_boot();
        assert!(l.set_console("ztest.flag", &PropValue::Bool(false)).is_err(), "restart-only after boot");
        assert!(l.pending_restart.contains("ztest.flag"));
        assert_eq!(PropValue::parse("list<f32>", "[1, 2.5]").unwrap(), PropValue::ListF(vec![1.0, 2.5]));
        assert_eq!(ANGLES.get(), vec![0.0, 60.0]);

        let docs = render_docs();
        let page = &docs.iter().find(|(n, _)| n == "ztest.md").unwrap().1;
        assert!(page.contains("| `ztest.secs` | f32 | `2.5` | s | 0.0 – 10.0 | server | live |"), "{page}");
    }

    #[cfg(feature = "net")]
    #[test]
    fn flatten_nested_tables() {
        let j: serde_json::Value = serde_json::json!({"combat": {"ko_secs": 8.0, "spell": {"stupefy": {"damage": 20}}}, "pvp": {"default": "deny"}});
        let mut out = vec![];
        flatten("", &mut out, &j);
        out.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(out[0], ("combat.ko_secs".into(), PropValue::Float(8.0)));
        assert_eq!(out[1], ("combat.spell.stupefy.damage".into(), PropValue::Int(20)));
        assert_eq!(out[2], ("pvp.default".into(), PropValue::Str("deny".into())));
    }
}
