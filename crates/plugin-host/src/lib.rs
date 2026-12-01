// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 OpenHL contributors
//! The OpenHL server plugin host runtime (docs/design/plugins.md §3, §8): wasmtime + the
//! Component Model, one `Store` per plugin, an epoch watchdog, memory caps, crash isolation
//! (strikes → disable), a compiled-artifact cache, manifests and load order.
//!
//! This crate knows nothing about the game. The server implements the WIT host interfaces
//! (`bindings::openhl::plugin::{host, events, types}::Host`) on its own per-plugin context type `T`
//! and drives [`Loaded<T>`]s from its Bevy schedule.

pub mod manifest;
pub mod package;

use std::{
    collections::VecDeque,
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use sha2::{Digest, Sha256};
use wasmtime::{
    Config, Engine, Store, StoreLimits, StoreLimitsBuilder,
    component::{Component, HasSelf, Linker, ResourceTable},
};
use wasmtime_wasi::{FsPerms, WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView};

pub use manifest::{Found, Grant, Manifest};

/// Generated from `crates/plugin-api/wit/plugin.wit`.
pub mod bindings {
    wasmtime::component::bindgen!({
        path: "../plugin-api/wit",
        world: "plugin",
    });
}

pub use bindings::openhl::plugin::{events as wit_events, host as wit_host, types as wit_types};

/// Generated from `crates/plugin-api/wit-packs/packs.wit`: content packs, a sibling package of
/// the frozen `openhl:plugin@0.1.0` (docs/design/content-packs.md §5.2). Its 0.1 types are the
/// ones above; only the `packs` interface is new. Every plugin's linker gets it, so a
/// `plugin-packs` guest links and a 0.1 guest (which doesn't import it) instantiates as before.
pub mod bindings_packs {
    wasmtime::component::bindgen!({
        path: ["../plugin-api/wit", "../plugin-api/wit-packs"],
        world: "openhl:packs/plugin-packs",
        with: {
            "openhl:plugin": crate::bindings::openhl::plugin,
        },
    });
}

pub use bindings_packs::openhl::packs::packs as wit_packs;

/// Everything the server must implement for a plugin's imports.
pub trait Hosts: wit_host::Host + wit_events::Host + wit_types::Host + wit_packs::Host + Send + 'static {}
impl<T: wit_host::Host + wit_events::Host + wit_types::Host + wit_packs::Host + Send + 'static> Hosts for T {}

/// Host-wide limits (the `plugins.*` properties feed these).
#[derive(Clone, Debug)]
pub struct HostConfig {
    /// Where compiled `.cwasm` artifacts are kept (`plugins/.cache`).
    pub cache_dir: Option<PathBuf>,
    /// Hard ceiling for any manifest's `limits.memory_mb`.
    pub max_memory_mb: u32,
    /// Hard per-call wall-clock deadline (the epoch watchdog), ms.
    pub call_deadline_ms: u64,
    /// Deadline for on-load / on-enable / on-disable, ms.
    pub lifecycle_deadline_ms: u64,
    /// Traps within `strike_window` that disable a plugin.
    pub max_strikes: usize,
    pub strike_window: Duration,
}

impl Default for HostConfig {
    fn default() -> Self {
        HostConfig { cache_dir: None, max_memory_mb: 256, call_deadline_ms: 5, lifecycle_deadline_ms: 2000, max_strikes: 3, strike_window: Duration::from_secs(60) }
    }
}

/// The shared wasmtime engine and its epoch ticker (1 ms).
pub struct Runtime {
    pub engine: Engine,
    pub config: HostConfig,
    stop: Arc<AtomicBool>,
    ticker: Option<std::thread::JoinHandle<()>>,
}

impl Runtime {
    pub fn new(config: HostConfig) -> wasmtime::Result<Runtime> {
        let mut cfg = Config::new();
        cfg.wasm_component_model(true).epoch_interruption(true).max_wasm_stack(1 << 20).cranelift_opt_level(wasmtime::OptLevel::Speed).parallel_compilation(true);
        let engine = Engine::new(&cfg)?;
        let stop = Arc::new(AtomicBool::new(false));
        let (e, s) = (engine.clone(), stop.clone());
        let ticker = std::thread::Builder::new()
            .name("plugin-epoch".into())
            .spawn(move || {
                while !s.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(1));
                    e.increment_epoch();
                }
            })
            .map_err(|e| wasmtime::Error::msg(format!("epoch thread: {e}")))?;
        Ok(Runtime { engine, config, stop, ticker: Some(ticker) })
    }

    /// Compiles (or loads from the cache) a component.
    pub fn component(&self, wasm: &Path) -> Result<Component, String> {
        let bytes = std::fs::read(wasm).map_err(|e| format!("{}: {e}", wasm.display()))?;
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.engine.precompile_compatibility_hash().hash(&mut h);
        let digest = Sha256::digest(&bytes);
        let name = format!("{}-{:016x}.cwasm", digest.iter().map(|b| format!("{b:02x}")).collect::<String>(), h.finish());
        if let Some(dir) = &self.config.cache_dir {
            let cached = dir.join(&name);
            if cached.is_file() {
                // SAFETY: the file is our own `Component::serialize` output, keyed by the source
                // wasm's SHA-256 and this engine's compatibility hash; only the host writes there.
                if let Ok(c) = unsafe { Component::deserialize_file(&self.engine, &cached) } {
                    return Ok(c);
                }
            }
        }
        let c = Component::new(&self.engine, &bytes).map_err(|e| format!("{}: {e:#}", wasm.display()))?;
        if let Some(dir) = &self.config.cache_dir
            && std::fs::create_dir_all(dir).is_ok()
            && let Ok(ser) = c.serialize()
        {
            let _ = std::fs::write(dir.join(name), ser);
        }
        Ok(c)
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.ticker.take() {
            let _ = t.join();
        }
    }
}

/// A plugin's store data: WASI context + limits + the server's context `T`.
pub struct HostState<T> {
    wasi: WasiCtx,
    table: ResourceTable,
    limits: StoreLimits,
    pub user: T,
}

impl<T: Send + 'static> WasiView for HostState<T> {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView { ctx: &mut self.wasi, table: &mut self.table }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PluginState {
    Loaded,
    Enabled,
    Disabled,
    Failed,
}

/// Per-plugin cost counters (`/plugins`, `/plugin timings`).
#[derive(Default, Clone, Debug)]
pub struct Stats {
    pub calls: u64,
    pub traps: u64,
    pub total: Duration,
    pub max: Duration,
    /// Time spent in the current accounting window (the server resets it every tick).
    pub window: Duration,
}

/// One instantiated plugin.
pub struct Loaded<T: Hosts> {
    pub manifest: Manifest,
    pub dir: PathBuf,
    pub state: PluginState,
    pub stats: Stats,
    pub last_error: Option<String>,
    store: Store<HostState<T>>,
    inst: bindings::Plugin,
    strikes: VecDeque<Instant>,
    config: HostConfig,
}

impl<T: Hosts> Loaded<T> {
    /// Compiles + instantiates `found` with WASI (no network, no env; `<state dir>/data/`
    /// preopened as `/data`).
    pub fn instantiate(rt: &Runtime, found: &Found, user: T) -> Result<Loaded<T>, String> {
        let m = &found.manifest;
        let component = rt.component(&found.dir.join(&m.plugin.entry))?;
        let mut linker: Linker<HostState<T>> = Linker::new(&rt.engine);
        wasmtime_wasi::p2::add_to_linker_sync(&mut linker).map_err(|e| format!("wasi: {e:#}"))?;
        bindings::Plugin::add_to_linker::<HostState<T>, HasSelf<T>>(&mut linker, |s| &mut s.user).map_err(|e| format!("linker: {e:#}"))?;
        // Content packs (`openhl:packs/packs`): one more interface on the same linker.
        wit_packs::add_to_linker::<HostState<T>, HasSelf<T>>(&mut linker, |s| &mut s.user).map_err(|e| format!("linker (packs): {e:#}"))?;
        let data = found.state_dir.join("data");
        let mut wasi = WasiCtxBuilder::new();
        wasi.allow_ip_name_lookup(false).allow_tcp(false).allow_udp(false);
        if std::fs::create_dir_all(&data).is_ok() {
            wasi.preopened_dir(&data, "/data", FsPerms::ReadWrite).map_err(|e| format!("data dir: {e:#}"))?;
        }
        let mem = m.limits.memory_mb.min(rt.config.max_memory_mb) as usize;
        let state = HostState { wasi: wasi.build(), table: ResourceTable::new(), limits: StoreLimitsBuilder::new().memory_size(mem << 20).table_elements(100_000).build(), user };
        let mut store = Store::new(&rt.engine, state);
        store.limiter(|s| &mut s.limits);
        store.set_epoch_deadline(rt.config.lifecycle_deadline_ms);
        let inst = bindings::Plugin::instantiate(&mut store, &component, &linker).map_err(|e| format!("instantiate: {e:#}"))?;
        Ok(Loaded { manifest: m.clone(), dir: found.dir.clone(), state: PluginState::Loaded, stats: Stats::default(), last_error: None, store, inst, strikes: VecDeque::new(), config: rt.config.clone() })
    }

    pub fn id(&self) -> &str {
        self.manifest.id()
    }

    /// The server's context for this plugin.
    pub fn user(&mut self) -> &mut T {
        &mut self.store.data_mut().user
    }

    pub fn user_ref(&self) -> &T {
        &self.store.data().user
    }

    pub fn alive(&self) -> bool {
        matches!(self.state, PluginState::Loaded | PluginState::Enabled)
    }

    /// Runs one guest call under the deadline. A trap counts a strike; too many disable the plugin.
    fn guarded<R>(&mut self, what: &str, deadline_ms: u64, f: impl FnOnce(&bindings::Plugin, &mut Store<HostState<T>>) -> wasmtime::Result<R>) -> Result<R, String> {
        if !self.alive() {
            return Err(format!("{} is {:?}", self.id(), self.state));
        }
        self.store.set_epoch_deadline(deadline_ms.max(1));
        let t0 = Instant::now();
        let r = f(&self.inst, &mut self.store);
        let dt = t0.elapsed();
        self.stats.calls += 1;
        self.stats.total += dt;
        self.stats.window += dt;
        self.stats.max = self.stats.max.max(dt);
        match r {
            Ok(v) => Ok(v),
            Err(e) => {
                self.stats.traps += 1;
                let now = Instant::now();
                self.strikes.push_back(now);
                while self.strikes.front().is_some_and(|t| now.duration_since(*t) > self.config.strike_window) {
                    self.strikes.pop_front();
                }
                let trap = e.downcast_ref::<wasmtime::Trap>().map(|t| format!("{t:?}")).unwrap_or_else(|| "error".into());
                let msg = format!("{} trapped in {what} after {:.2} ms ({trap}): {e:?}", self.id(), dt.as_secs_f64() * 1000.0);
                if self.strikes.len() >= self.config.max_strikes {
                    self.state = PluginState::Failed;
                }
                self.last_error = Some(msg.clone());
                Err(msg)
            }
        }
    }

    pub fn on_load(&mut self) -> Result<(), String> {
        let d = self.config.lifecycle_deadline_ms;
        self.guarded("on-load", d, |i, s| i.call_on_load(s))?.map_err(|e| format!("{}: on-load: {e}", self.id()))
    }

    pub fn on_enable(&mut self) -> Result<(), String> {
        let d = self.config.lifecycle_deadline_ms;
        let r = self.guarded("on-enable", d, |i, s| i.call_on_enable(s))?.map_err(|e| format!("{}: on-enable: {e}", self.id()));
        if r.is_ok() {
            self.state = PluginState::Enabled;
        }
        r
    }

    /// `reason`: stop | reload | dependency | failed. Not called on a failed plugin.
    pub fn on_disable(&mut self, reason: &str) {
        if self.state == PluginState::Enabled {
            let d = self.config.lifecycle_deadline_ms;
            let _ = self.guarded("on-disable", d, |i, s| i.call_on_disable(s, reason));
        }
        if self.state != PluginState::Failed {
            self.state = PluginState::Disabled;
        }
    }

    pub fn on_event(&mut self, d: &wit_events::Delivery) -> Result<wit_events::Outcome, String> {
        let dl = self.config.call_deadline_ms;
        self.guarded("on-event", dl, |i, s| i.call_on_event(s, d))
    }

    pub fn on_batch(&mut self, ds: &[wit_events::Delivery]) -> Result<Vec<wit_events::Outcome>, String> {
        let dl = self.config.call_deadline_ms.saturating_mul(4);
        self.guarded("on-batch", dl, |i, s| i.call_on_batch(s, ds))
    }

    pub fn on_command(&mut self, sender: Option<u64>, name: &str, args: &[String]) -> Result<Result<String, String>, String> {
        let dl = self.config.call_deadline_ms.saturating_mul(4);
        self.guarded("on-command", dl, |i, s| i.call_on_command(s, sender, name, args))
    }

    pub fn on_service(&mut self, name: &str, method: &str, payload: &[u8]) -> Result<Result<Vec<u8>, String>, String> {
        let dl = self.config.call_deadline_ms;
        self.guarded("on-service", dl, |i, s| i.call_on_service(s, name, method, payload))
    }
}
