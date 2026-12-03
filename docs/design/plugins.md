# Server plugins: design (2026-10-06; APPROVED by the owner 2026-10-06, PHASE 2 in progress)

**Owner direction (2026-10-06, governing).** Client and server are open-sourced under AGPL-3.0. The
server gets a Bukkit-style plugin system so server owners customise by plugin instead of forking:
*"basically everything needs to be not just implemented on our client but have it's properties in a
doc and everything be modifyable"*. Plugins are WebAssembly (sandboxed, multi-language,
hot-reloadable) and ship **with** the release (~2026-10-13). Gameplay systems themselves become
plugins (*"stuff like NPC scheduling should probably be a plugin than raw server infra"*); the
server shrinks to a thin authoritative core. *"Look at how bukkit does it because they add
classes/hooks for basically any ingame interation and this makes it so people can code things
together with a lot of freedom."* *"The plugins maybe should be in control of the custom server UIs
so people can make UIs also."*

Already decided elsewhere: PvP is unrestricted now; safezones and Azkaban punishment come later
(the first plugin use case). Ancient Magic is cut. Classes give Knowledge; combat gives Combat XP.

**Owner sign-off (2026-10-06).**

- **Design:** approved as written, including the v1 scope, the core/plugin split, and UI v1 limited
  to the HL widgets already bound (free windows come after the release).
- **Licence:** AGPL-3.0-or-later for the client, server and core. The WIT, SDK and template are
  MIT OR Apache-2.0, with the plugin boundary granted as an AGPL §7 additional permission.
- **Contributors:** DCO sign-off.
- **`lore/`** stays private (it is on the export denylist).
- **PvP stays unrestricted:** `openhl-pvp-rules` ships with safezones **disabled**. Its config
  carries two commented examples: the owner's planned sanctuaries (castle, Hogsmeade, hamlets,
  ±30 m around Floo flames, enforced by Azkaban) and the Hospital Wing / common-rooms set.
- **The "OpenHL" trademark** stays an open owner question; it does not block the release.
- **Nothing is published or pushed.** The export is local only.

§22 is kept for the record. Progress is logged in §23 and the handoff in §24.

Contents: 1 Goals · 2 Architecture · 3 Runtime · 4 The Bukkit model, mapped · 5 Events · 6 Object
model and data containers · 7 Host API (WIT) · 8 Lifecycle, manifest, services · 9 Commands,
permissions, chat · 10 Scheduler · 11 Config and storage · 12 Property registry · 13 Server-driven
UI · 14 Client side · 15 Custom content · 16 What a plugin may not do · 17 Performance and ECS
integration · 18 First-party plugins and migration · 19 Packaging, SDK, distribution · 20 Open-source
readiness · 21 One-week plan · 22 Sign-off list and open questions.

---

## 1. Goals and non-goals

**Goals**

1. **Bukkit breadth.** A hook (event) for basically every in-game interaction, cancellable or
   mutable wherever the server can honour it. An object model (players, NPCs, creatures,
   projectiles, world objects, items) with methods, persistent data containers, a scheduler, a
   services manager, commands with permissions and tab completion, per-plugin config, and
   lifecycle with depend / softdepend ordering.
2. **Everything is a documented property.** Every gameplay tunable (spell numbers, cooldowns,
   mana, curfew hours, prices, XP curves, respawn rules, PvP rules, NPC schedule knobs, netcode
   relevance distances) is a typed, documented registry entry with a default. Server config and
   plugins can override it, and `docs/properties/*.md` is generated from the registry.
3. **Gameplay as plugins, dogfooded.** First-party gameplay plugins use **only the public API**, so
   community plugins get exactly the same power. If a first-party plugin needs something, the API
   grows. There are no private back doors.
4. **Server-driven UI.** Plugins build UI as data (a declarative widget tree). The client renders
   it with HL's real widgets, textures and fonts through `hlui`. Players never run untrusted code.
5. **Safe by construction.** A plugin can't crash, stall or corrupt the server, can't read secrets,
   and can't touch the network or the disk outside its own data dir.
6. **Shippable in a week.** The host, SDK, registry, docs generator, NPC scheduling as a plugin and
   one sample (PvP rules / safezones) land before the release. Everything else migrates
   incrementally behind a stable API.

**Non-goals (v1)**

- Client mods. Clients never run plugin code; see §14. Client-side modding is out of scope for
  now.
- Plugins replacing the authoritative core: physics, movement prediction, netcode, persistence
  transactions, world streaming, auth and anti-cheat stay native.
- Lua/JS-in-process scripting. Every language reaches the server as a Wasm component.
- A plugin marketplace or downloader. Owners copy folders; nothing is fetched automatically (this
  matches the "no hosted downloads" rule).

---

## 2. Architecture

```
                         openhl-server (native Rust, AGPL)
 ┌─────────────────────────────────────────────────────────────────────────────────────────┐
 │  CORE: lightyear net · avian physics · shared::MovementPlugin (60 Hz) · world streaming   │
 │        auth (M8) · store (single writer) · transit · rooms/relevance (netstate) · nav      │
 │        combat mechanics (projectiles, lag comp, CC) · NPC runtime (embody/steer/stations)  │
 │        inventory ledger (audited) · clock · seasons · weather director · chat transport    │
 │                                                                                           │
 │  PROPERTY REGISTRY  (typed, documented; defaults < server.toml < plugins < console)       │
 │                                                                                           │
 │  PLUGIN HOST (crates/plugin-host)                                                         │
 │    event bus ── priorities, cancel, batching ── dispatch points in the Bevy schedule      │
 │    object model handles · PDC · scheduler · commands/permissions · services · UI router   │
 │    wasmtime Engine (Cranelift) · one Store per plugin · epoch watchdog · memory caps       │
 └───────────────▲──────────────────────────────────────────▲──────────────────────────────┘
                 │ WIT: openhl:plugin@0.1 (host imports +  │
                 │ guest exports), Component Model          │
     ┌───────────┴─────────┐  ┌──────────────────────┐  ┌───┴──────────────────┐
     │ openhl-schedules    │  │ openhl-pvp-rules     │  │ community plugin     │
     │ (first-party, wasm) │  │ (first-party, wasm)  │  │ (any language/licence)│
     └─────────────────────┘  └──────────────────────┘  └──────────────────────┘
```

**New crates**

| Crate | What | Licence |
|---|---|---|
| `crates/plugin-api` | The WIT package `openhl:plugin` (`wit/*.wit`), the single source of truth for the API. It also holds the property-registry types shared by server, client and docs generator. | MIT OR Apache-2.0 (§20) |
| `crates/plugin-host` | Host: wasmtime engine, loader, event bus, dispatch systems, every host-function implementation. A Bevy `Plugin` the server adds. | AGPL-3.0 |
| `crates/plugin-sdk` (`openhl-plugin-sdk`) | Guest SDK for Rust: `wit-bindgen` bindings, ergonomic wrappers, `#[openhl_plugin]`, typed config, test harness. | MIT OR Apache-2.0 |
| `crates/props-derive` | `#[derive(Properties)]` proc-macro (§12). | AGPL-3.0 (used by core only) |
| `plugins/` (its own Cargo workspace, target `wasm32-wasip2`) | First-party plugins: `openhl-schedules`, `openhl-pvp-rules`, later `openhl-school`, `openhl-economy`, … | AGPL-3.0 (first-party; community can pick any) |

`plugins/` is a **separate workspace** so `cargo build` of the game never compiles plugins for the
host target, and the repo's static-CRT host flags never touch wasm builds.

---

## 3. Runtime: wasmtime + Component Model + WIT

### 3.1 Choice

| Option | Pure Rust / no user deps | Multi-language | Typed interfaces | Speed | Verdict |
|---|---|---|---|---|---|
| **wasmtime 49 (Cranelift JIT) + Component Model** | Yes (Cranelift is Rust; the one C helper is built by `cc`, which follows `/MT`) | Rust, C/C++, Go (TinyGo), C# (componentize-dotnet), JS (jco), Python (componentize-py) | **WIT**: records, variants, resources, results, generated bindings both sides | Near-native; host↔guest call cost measured in §3.6 | **Chosen** |
| wasmer | Mostly | Same languages, but **no Component Model** | Hand-rolled ABI | Similar | No: we'd reinvent WIT |
| wasmi (interpreter) | Yes, tiny | Same core-module languages | No Component Model | 10–50× slower | Keep as a **fallback idea** for platforms with no JIT (none today) |
| extism | Wraps wasmtime | Many PDKs | Bytes in/out + JSON | Fine | Thin, untyped; we'd lose WIT's typed API |
| mlua / rhai | mlua needs a C Lua; rhai is pure Rust | Lua only / rhai only | Dynamic | OK | One language, not sandboxed to the same standard |

The Component Model is what makes "multi-language with one typed API" true. A plugin author in Go
or C# runs `wit-bindgen` / `componentize-*` over the same `openhl:plugin` WIT and gets the same
types we do.

### 3.2 Build under the repo's static-CRT msvc config

`.cargo/config.toml` sets `-C target-feature=+crt-static` for `x86_64-pc-windows-msvc`.
wasmtime is Rust apart from small C/asm helpers compiled by `cc`, which honours `/MT`, so there is
no CRT mix. **Verified 2026-10-06**: see §3.6 for the probe build and its run.

Features we enable (`default-features = false`): `std, runtime, cranelift, component-model,
pooling-allocator, parallel-compilation`. `wat` is enabled in dev/tests only. We leave out `cache`
because we keep our own compiled-artifact cache (§3.5). `wasmtime-wasi` (WASI preview 2) is added for stdout/stderr,
clocks, random and the preopened data dir; **sockets are never linked** (§16). The client binary
does **not** link wasmtime at all.

### 3.3 Engine and store configuration

```rust
let mut cfg = wasmtime::Config::new();
cfg.wasm_component_model(true)
   .epoch_interruption(true)           // wall-clock watchdog (below)
   .consume_fuel(false)                // fuel only with --plugin-fuel (deterministic budgets in tests)
   .cranelift_opt_level(OptLevel::Speed)
   .parallel_compilation(true)
   .allocation_strategy(InstanceAllocationStrategy::Pooling(pool)); // fast instantiate on reload
// One Engine per server. One Store<PluginState> + one component instance per plugin.
```

- **Epoch watchdog.** A host thread calls `engine.increment_epoch()` every 1 ms. Before each
  guest call the host sets `store.set_epoch_deadline(budget_ms)`. A guest that runs past its
  deadline **traps** (it is not suspended). The per-call hard cap is 5 ms by default
  (`plugins.call_deadline_ms`), and init/enable get 2 s.
- **Fuel** is off in production: epoch checks are cheaper than fuel metering. `--plugin-fuel`
  turns fuel on for reproducible per-call cost measurements in tests and benchmarks.
- **Memory caps.** A `StoreLimits` per plugin: linear memory (default 64 MiB, manifest may request
  up to the server cap `plugins.max_memory_mb` = 256), tables (10k elements), instances (1). A
  failing `memory.grow` returns -1 to the guest. The host never aborts on guest allocation.
- **Stack.** `max_wasm_stack` = 1 MiB, so deep guest recursion traps instead of overflowing the
  host stack.

### 3.4 Crash isolation

- Every guest call goes through one host wrapper: `call_guarded(plugin, |store| ...)`. A trap
  (panic, `unreachable`, out-of-bounds, epoch deadline, stack overflow) is caught as
  `wasmtime::Error`. It is **never** a host panic.
- **Transactional effects.** Writes a call makes go into a per-call effect list (§17.3). If the
  call traps, its effects are **discarded**, and the event continues to the next handler as if
  this one had returned "no change".
- **Strikes.** Each trap is logged with the plugin, the export, the event and the guest backtrace
  (wasmtime symbolises it when the component has a name section). Three traps in 60 s **disable**
  the plugin: `on-disable` is not called, because its state is suspect. Its subscriptions,
  scheduled tasks, commands and UI windows are dropped, dependents get `plugin.disable`, and
  `/plugins` shows `FAILED`. `/plugin enable <id>` re-instantiates it fresh.
- **Host functions never trust guest input.** Every host function validates handles (stale
  generation → `error::stale-handle`), ranges, string lengths and permissions, and returns
  `result<_, error>`. None of them can panic on guest data (this is enforced by review and
  `#![deny(clippy::unwrap_used)]` in `plugin-host`).

### 3.5 Hot reload

- **Triggers.** `/plugin reload <id>`, or `plugins.watch = true` (default on loopback/dev servers,
  off otherwise), which polls `plugin.wasm`'s mtime/size once a second. No `notify` dependency is
  needed.
- **Compile off-thread.** The new component compiles on a worker thread (Cranelift, typically
  50–500 ms) while the old one keeps running. Compiled artifacts are cached as
  `plugins/.cache/<sha256(wasm)>-<engine-hash>.cwasm` (`Component::serialize`). Only the host
  writes that directory, and a hash mismatch recompiles.
- **Swap at a safe point**, the start of the next `PluginSet::Lifecycle` (§17):
  1. old `on-disable(reason: reload)` (budget 2 s);
  2. optional state hand-off: the old instance's `save-state() -> list<u8>` feeds the new
     instance's `load-state(bytes)` (the SDK makes both default to no-op);
  3. drop the old instance's subscriptions, timers, commands, services, property overrides and
     UI windows. **Entities it spawned stay** and transfer to the new instance (same plugin id)
     unless the manifest says `despawn_on_unload = true`;
  4. new `on-load` → `on-enable`. It re-registers everything, and property overrides re-apply
     (live properties only: §12.4).
- **Failed reloads keep the old instance.** If compile, `on-load` or `on-enable` fails, the old
  instance is restored when it's still alive; otherwise the plugin shows `FAILED`.
- **Manifest changes on reload.** A changed permission set needs the owner's grant again (§8.3).
  A changed `api` major is refused.

### 3.6 Probe results (wasmtime 49.0.2, static CRT, this PC)

This probe was run on 2026-10-06. It is a standalone crate in the agent scratchpad, built through
`cargo-guard.sh` with `--release` and the repo's `.cargo/config.toml` (which supplies `+crt-static`).
The dependency is `wasmtime 49.0.2`, `default-features = false`, with features `std, runtime,
cranelift, component-model, pooling-allocator, wat, parallel-compilation, async`.

| Check | Result |
|---|---|
| Builds under `x86_64-pc-windows-msvc` + `crt-static` | **Yes.** No CRT DLL imports in the exe: no `VCRUNTIME140` / `MSVCP140` / `api-ms-win-crt-*`. The only DLLs it references are `kernel32`, `ntdll`, `bcryptprimitives`, `dbghelp`, `api-ms-win-core-synch` (all OS). The exe is 15 MB (probe + Cranelift); expect about +8–10 MB on `openhl-server.exe`. |
| Fuel: infinite loop | Trapped `OutOfFuel` after 0.28 ms (1M fuel); the host carried on |
| Memory cap: `memory.grow` past a 4 MiB `StoreLimits` | Guest got `-1`; no host OOM |
| Epoch watchdog: deadline 1, a thread bumps the epoch at 5 ms | Trapped `Interrupt` after 5.4 ms; the host carried on |
| Component Model: WAT component export via typed API | `inc(41) = 42` |
| Host→guest call overhead, core function | **14 ns/call** |
| Host→guest call overhead, component typed function | **40 ns/call** (+ `post_return`) |

**API note for phase 2:** wasmtime 49 has its own `wasmtime::Error`, which no longer converts
into `anyhow::Error`, so the host uses `wasmtime::Result` at the boundary. `TypedFunc::post_return`
is deprecated in 49 and is no longer needed. Not yet probed: `wasmtime-wasi` (it pulls in tokio,
which is pure Rust). That gets checked on day 1 of phase 2.

**What the numbers mean.** A component call costs about 40 ns. A batched gate over a 100-player
fight (≤ 600 hits/s, §17.5) is one call per subscriber per tick, so the call overhead is
negligible. The cost is whatever the plugin itself does, and the budget in §17.5 is what bounds
that.

---

## 4. The Bukkit model, mapped

The owner's reference is Bukkit/Spigot/Paper. This is how each Bukkit concept lands here.

| Bukkit / Paper | OpenHL | Notes |
|---|---|---|
| `JavaPlugin` + `plugin.yml` | Wasm component + `plugin.toml` (§8) | `id`, `version`, `api`, `depend`, `softdepend`, `loadbefore`, `commands`, `permissions` |
| `onLoad` / `onEnable` / `onDisable` | guest exports `on-load`, `on-enable`, `on-disable` | Same order and meaning (§8.2) |
| `Event` hierarchy (`PlayerEvent`, `EntityEvent`, `BlockEvent`, `InventoryEvent`, `ServerEvent`…) | WIT `variant event` grouped into families `player.*`, `entity.*`, `object.*` (≈ block), `inventory.*`, `combat.*`, `npc.*`, `world.*`, `school.*`, `server.*`, `ui.*` (§5) | ≈95 event kinds at v0.1 |
| `Cancellable`, `setCancelled` | `cancellable` events: the handler returns `outcome.cancel` | |
| `@EventHandler(priority, ignoreCancelled)` | `subscribe(kind, priority, ignore-cancelled, filter)` | `LOWEST, LOW, NORMAL, HIGH, HIGHEST, MONITOR`, identical meaning |
| Mutable event fields (`setDamage`, `setFormat`, `setRespawnLocation`) | per-event `…-mut` records the handler may return | Applied in priority order |
| `HandlerList` ordering across plugins | priority, then plugin load order (topological by depends, then id) | Deterministic (§5.2) |
| `Player`, `Entity`, `LivingEntity`, `Item`, `Projectile`, `Block`/`BlockState` | resource handles `player`, `npc`, `creature`, `projectile`, `world-object`, `item-stack` (§6) | Methods on resources |
| `PersistentDataContainer` + `NamespacedKey` | `data-container` per player/character, entity, world object, item, world (§6.3) | Persisted in the store |
| `Metadatable` (transient metadata) | `entity.set-meta` / `get-meta` (transient, cleared on despawn/reload) | |
| `BukkitScheduler` (`runTask`, `runTaskLater`, `runTaskTimer`, async) | `scheduler` interface: ticks / ms / game-time triggers, repeating; async = worker instance (§10) | |
| `ServicesManager` | `services.register(name@major, priority)` / `services.call` (§8.5) | Inter-plugin API |
| `CommandExecutor` + `TabCompleter` | `commands.register` + guest exports `on-command` / `on-tab-complete` (§9) | |
| Permissions (`plugin.yml`, `hasPermission`, `op`) | Permission nodes + groups in `server.toml` / store; `player.has-permission` (§9.2) | No ops; an `admin` group |
| `getConfig()` / `config.yml` | `config.toml` per plugin, typed via SDK, schema declared → docs (§11.1) | |
| Custom items / recipes (`ShapedRecipe`, `ItemMeta`) | `content` interface: custom items, spells, recipes, NPCs, vendors from HL's assets (§15) | |
| Scoreboards, boss bars, titles, inventories-as-GUIs | Server-driven UI (§13) on HL widgets | |
| Paper `AsyncPlayerPreLoginEvent` / `PlayerLoginEvent` | `player.pre-login` (allow/deny) (§5) | |

---

## 5. Events

### 5.1 Semantics

- **Kinds.** Every event is either **informational** (handlers observe it) or **cancellable**
  (any handler before MONITOR may cancel it). Many events also carry **mutable** fields, such as
  damage amount, price, respawn point, chat text and recipients, loot list or Floo cost. A handler
  returns an `outcome`: `pass`, `cancel(reason?)`, `uncancel` (Bukkit allows un-cancelling at a
  later priority), or `modify(<event>-mut)`.
- **Priorities.** `lowest → low → normal → high → highest → monitor`, as in Bukkit: lowest runs
  first, highest has the final say, and monitor only observes. A monitor handler's returned
  changes are ignored and logged once as a plugin bug, and it sees the **final** state, including
  `cancelled`.
- **`ignore-cancelled`.** When true, the handler is skipped while the event is cancelled at the
  time its turn comes.
- **Filters (host-side, zero guest calls).** A subscription may carry a filter evaluated natively:
  `players-only`, `npcs-only`, `entity-kinds`, `zones` (only inside these zone ids), `worlds`
  (overland/dungeon keys), `spells`, `items`. Handlers on hot events should filter. A filtered-out
  event costs nothing.
- **Mutations are validated.** The host clamps and validates every returned change. For example,
  damage must be ≥ 0, a respawn point must lie in a loaded world, a price must be ≥ 0, and chat
  recipients must be a subset of online players. A handler can't widen what the core can honour.
- **What can't be cancelled.** Some outcomes are already done by the time the event fires. In
  particular, anything the client **predicts** (its own movement, mode changes like broom
  take-off) is only observable after the fact. Restricting those uses **zone flags**: the rules are
  replicated, so the client predicts them too (§13.8, §17.4). The catalogue marks these "info
  (predicted)".

### 5.2 Ordering and determinism

Handlers of one event run in `(priority, plugin order, subscription order)`. Plugin order is the
topological order of `depend`/`softdepend`/`loadbefore` (§8.2), ties broken by plugin id. Events
of one kind fire in the order the core produced them. Each dispatch point (§17.1) runs at a fixed
place in the Bevy schedule. Given the same inputs, the same plugins see the same events in the same
order.

### 5.3 Delivery shapes

| Shape | Used for | How |
|---|---|---|
| **Single, synchronous** | Low-rate cancellable events (pre-login, interact, buy, Floo, chat, command…) | One guest call per subscribed handler, in order, before the core acts |
| **Batched gate** | Hot cancellable events: `combat.cast`, `combat.projectile-launch`, `entity.damage`, `entity.ko`, `npc.target` | The core collects the tick's pending items. Each subscribed handler gets **one** call with `list<event>` and returns `list<outcome>`, and the next handler sees the updated list. Same semantics as sequential Bukkit handlers, but N items cost one call |
| **Batched notify** | Informational events | Collected over the frame. One `on-events(list<event>)` call per plugin per dispatch point, in production order |
| **Sampled** | Continuous state (movement) | `player.move` is **not** per tick. It's sampled at 4 Hz per player (the `update_rooms` cadence), batched, info only. Region and zone boundary crossings are exact events |

### 5.4 Event catalogue (v0.1)

Legend: **C** = cancellable, **M** = has mutable fields, **I** = informational, **B** = batched
gate, **(p)** = predicted on the owning client, so observe-only. "Fires in" names the existing
`crates/server/src` function where the host call goes (new code is marked NEW).

**Server and plugin lifecycle**

| Event | Fields | Kind | Fires in |
|---|---|---|---|
| `server.started` | world name, regions, protocol id, plugin count | I | `main.rs` `start_server` (Startup) |
| `server.stopping` | reason | I (handlers get 2 s) | `persist::flush_on_exit` (Last, `AppExit`) |
| `server.console-command` | line, args | C M (line) | `main.rs` `console` (before routing) |
| `plugin.enabled` / `plugin.disabled` | plugin id, version, reason | I | plugin-host loader |
| `timer.fired` | task id, token, late-by ms | I | plugin-host scheduler (§10) |
| `service.event` | topic, source plugin, payload | I | `services.publish` (§8.5) |

**Connection and player lifecycle** (≈ `PlayerEvent`)

| Event | Fields | Kind | Fires in |
|---|---|---|---|
| `player.pre-login` | account (opaque id), character id, name, client version, bot, auth mode, first-ever join | C (deny with reason → kick text) | `main.rs` `spawn_joins`, once the character is loaded (before the spawn) |
| `player.join` | player, first join, spawn point **M**, world | C M | `main.rs` `spawn_joins` (before spawn) |
| `player.ready` | player, waited s | I | `main.rs` `place_players` (body placed) |
| `player.quit` | player, reason (disconnect / kick / timeout / replaced session) | I | `persist::on_player_removed` |
| `player.kick` | player, reason **M**, by (console / plugin) | C M | `main.rs` `console` `/kick`, `player.kick()` API |
| `player.move` | player, pos, vel, world, region | I sampled 4 Hz (p) | `main.rs` `update_rooms` cadence |
| `player.region-change` | player, from region, to region | I (p) | `main.rs` `update_rooms` |
| `player.zone-enter` / `player.zone-leave` | player, zone id, zone flags | I (p) | NEW plugin-host zones (4 Hz + every teleport) |
| `player.world-change` | player, from world, to world | I | `dungeons::advance` (release) |
| `player.teleport` | player, from, to **M**, cause (command / floo / dungeon / respawn / curfew / plugin) | C M | `transit::begin` |
| `player.floo` | player, from point, to point, powder cost **M** | C M | `floo::receive_requests` |
| `player.floo-discover` | player, point | C | `floo::discover` |
| `player.dungeon-enter` / `player.dungeon-leave` | player, dungeon key, marker | C | `dungeons::receive_requests` |
| `player.mode-change` | player, from mode, to mode, phase (walk / sprint / broom / mount-ground / mount-fly / swim / glide / seated) | I (p) | `main.rs` `log_mode_changes` (FixedLast) |
| `player.mount` / `player.dismount` | player, mount kind | I (p) | derived from `player.mode-change` |
| `player.broom-takeoff` / `player.broom-land` | player, pos | I (p) | derived from `player.mode-change` |
| `player.appearance-change` | player, appearance **M** | C M | `main.rs` `receive_appearance` |
| `player.chat` | player, channel, text **M**, recipients **M** | C M | NEW core chat (`shared::net::ChatSend`, §9.4) |
| `player.command` | player, line **M**, command, args | C M (pre-process) | NEW core chat (lines starting `/`) |
| `player.ui` | player, window id, widget id, action (click / submit / select / change / close), value | I (validated) | NEW plugin-host UI router (§13) |

**Interaction and world objects** (≈ `BlockEvent`, `PlayerInteractEvent`)

| Event | Fields | Kind | Fires in |
|---|---|---|---|
| `object.interact` | player, object id, family (chest / trial piece / statue / table / door…), pos | C | `collectibles::object_use_requests` (E in reach) |
| `object.unlock` | player, object id (door / chest), lock level, minigame result | C | `locks::unlock_requests` |
| `object.door-change` | door id, from, to (open / closed / locked / unlocked), by | I | `doors::drive_doors`, `dungeon_world` gates |
| `object.chest-open` | player, chest id, kind (stash / cache / boss cache), danger band, loot **M** | C M | `collectibles::object_use_requests`, `dungeon_world` chests (`dungeon_loot` roll) |
| `object.collectible-found` | player, collectible id, kind (field guide page, moth frame, balloon…) | C | `collectibles::object_use_requests` / `apply_spell_hits` |
| `object.spell-react` | caster, spell, object id, reaction (freeze / burn / break / explode / reveal / push / pull) | C | `worldfx::apply_world_hits` / `apply_cones`, `spelldoors`, `utility::casts` (Revelio) |
| `object.state-change` | object id, from, to (burning / charred / gone / respawned / solved) | I | `worldfx::tick_states`, `collectibles::WorldObjects::solve_shared` |
| `object.puzzle-solved` | puzzle id, world, by players, gates opened | I | `dungeon_world` (brazier/piece clusters), Merlin trials (`utility`) |
| `object.stairs` | stair manager id, built / released | I | `ambient` flying stairs |

**Inventory, items and economy** (≈ `InventoryEvent`)

| Event | Fields | Kind | Fires in |
|---|---|---|---|
| `inventory.equip` / `inventory.unequip` | player, slot, item | C | `inventory::handle_equip` / `handle_unequip` |
| `inventory.use` | player, item, effect (potion / plant turret / food) | C | `inventory::handle_use` |
| `inventory.pickup` | player, items **M**, source (creature loot / chest / harvest / plugin) | C M | `inventory::drain_enemy_loot`, `grant_chest_loot` |
| `inventory.change` | player, diff (item, before, after), money delta, reason, audit id | I (after commit) | `persist::take_inventory_change` / `save_inventory_if_changed` |
| `inventory.drop` | — | future (HL has no item dropping; reserved) | — |
| `vendor.open` | player, vendor id, catalog **M** (lines, prices, stock) | C M | `inventory::handle_vendor_open` |
| `vendor.buy` | player, vendor, item, qty **M**, unit price **M** | C M | `inventory::handle_buy` |
| `vendor.sell` | player, vendor, item, qty **M**, unit price **M** | C M | `inventory::handle_sell` |
| `craft.start` | player, station, recipe, inputs, outputs **M**, duration **M** | C M | `gathering::act` (brew / pot) |
| `craft.collect` | player, station, recipe, outputs **M** | C M | `gathering::act` (collect) |
| `gather.harvest` | player, node id, item, qty **M**, regrow s **M** | C M | `gathering::act` / `spell_harvest` |
| `gather.capture` | player, beast, species, capture s **M** | C M | `gathering::handle_requests` → `beasts::captures` |

**Combat** (≈ `EntityDamageEvent`, `ProjectileLaunchEvent`)

| Event | Fields | Kind | Fires in |
|---|---|---|---|
| `combat.cast` | caster (player / creature), spell, aim dir, view tick, mana cost **M**, cooldown **M** | C M **B** | `combat::receive_casts` (players + `ServerCasts` for AI) |
| `combat.utility-cast` | caster, spell (Lumos / Nox / Revelio / Disillusionment), on | C | `utility::casts`, `combat` self-buff path |
| `combat.projectile-launch` | projectile, caster, spell, origin, dir, speed **M**, flags | C M **B** | `combat::step_projectiles` (FireWand moment) |
| `combat.projectile-hit` | projectile, caster, spell, hit (entity / world point / object) | I | `combat::step_projectiles` |
| `entity.damage` | victim, attacker?, cause (spell / combo / finisher / melee / explosion / takedown / reflect / plugin), spell?, base, amount **M**, effect **M** (stun / lift / push… + secs), blocked, world, zones | C M **B** | `combat::resolve_hit`, `explode`, `apply_melee` (refactored into propose → gate → apply, §17.2) |
| `entity.ko` | victim, killer?, cause, pos, world | C (cancel → victim keeps 1 hp) **B** | same three sites, at hp ≤ 0 |
| `entity.heal` | entity, amount **M**, cause (potion / plugin / respawn) | C M | `inventory::handle_use`, `gathering::apply_potions` (natural regen is a property, not an event) |
| `combat.block` / `combat.perfect-block` / `combat.perfect-dodge` / `combat.combo` / `combat.takedown` | actor, other, spell | I | `combat` (`SpellFx` kinds) |
| `player.respawn` | player, at **M** (default `combat::RespawnPoint` infirmary), ko secs **M**, curfew pass | M | `combat::combat_tick` (wake) |
| `combat.pvp-result` | winner, loser, duration, damage dealt, xp | I | `school::xp::pvp` |

**Progression and school** (≈ `PlayerExpChangeEvent`, `PlayerLevelChangeEvent`)

| Event | Fields | Kind | Fires in |
|---|---|---|---|
| `player.xp-gain` | player, amount **M**, source (pvm / pvp / plugin), creature?, banked | C M | `school::xp::award` |
| `player.level-change` | player, from CL, to CL | I | `school::xp::grant` / `settle` |
| `player.knowledge-gain` | player, subject, year, amount **M**, source (lesson / catch-up / exam) | C M | `school::lessons` rewards |
| `player.spell-learned` | player, spell, source (lesson / grant) | C | `school::lessons`, `/grantspell` |
| `player.year-change` | player, from, to, grades | I | `school::exams` promotion |
| `school.house-points` | player?, house, delta **M**, reason, idempotency key | C M | `school::commit` (house ledger) |
| `school.bell` | kind (warning / start), class, subject, year, room | C (suppress) | `school::bells` |
| `school.announcement` | kind (meal / lights out / curfew), text **M** | C M | `school::bells` |
| `school.lesson-start` / `school.lesson-end` | lesson id, subject, room, professor, students, scores | I | `school::lessons` |
| `school.curfew-change` | active, start / end hhmm | I | `school::curfew::tick` |
| `school.curfew-caught` | player, watcher, ladder step **M** | C M | `school::curfew::apply_catch` |
| `school.exam-result` | player, grades, pass | I | `school::exams` |

**NPCs and creatures** (≈ `EntitySpawnEvent`, `EntityTargetEvent`)

| Event | Fields | Kind | Fires in |
|---|---|---|---|
| `npc.embody` / `npc.disembody` | npc, character id, pos | C (embody) | `population::embody` |
| `npc.activity-change` | npc, from, to (location, activity label) | I | `population::resolve` |
| `npc.arrive` | npc, location, station? | I | `population::steer` / `use_stations` |
| `npc.station` | npc, station id, task (sit / eat / read / talk / lean) | C | `population::use_stations` |
| `npc.path-failed` | npc, goal, reason | I | `population::plan_paths` (incomplete A*) |
| `creature.spawn` | creature, enemy id, volume, level **M**, world | C M | `enemies::spawn_enemy` (`spawners`) |
| `creature.target` | creature, target **M**, reason (sight / hurt / alert) | C M **B** | `enemies::think` (10 Hz) |
| `creature.defeat` | creature, killer?, credited players, loot **M**, xp each | M | `enemies` (LootDrops push) |
| `beast.spawn` / `wildlife.spawn` | agent, species, den / herd | C | `beasts::den_spawns`, `wildlife` |

**World, time and environment** (≈ `WeatherChangeEvent`, `TimeSkipEvent`)

| Event | Fields | Kind | Fires in |
|---|---|---|---|
| `world.minute` | day, weekday, hhmm, phase | I (once per game minute) | `clock::tick_clock` |
| `world.time-phase` | dawn / day / dusk / night | I | `clock::tick_clock` |
| `world.time-set` | from, to, by | C M | `clock::commands_in`, `world.set-time` API |
| `world.weather-change` | from, to **M**, forced | C M | `weather::tick` / `commands_in` |
| `world.season-change` | season, holiday | I | `seasons::recheck` / `commands` |
| `world.event-start` | event map, locator, kind (creature / vignette) | C | `worldevents` |
| `world.dungeon-reset` | dungeon key | I | `dungeon_world` (empty for `reset_secs`) |
| `world.train` | departs / arrives, line pos | I | `train` |

That is ≈95 kinds. New kinds are additive within a minor API version: a guest that doesn't know a
kind never subscribes to it.

---

## 6. Object model and data containers

### 6.1 Handles

Plugins never see Bevy `Entity` values. The host hands out **WIT resources** backed by a
generation-checked slot (`u32 index + u32 generation`). A handle to a despawned or quit object
returns `error::stale-handle`. It never aliases a new object.

| Resource | Backed by | Stable id across sessions |
|---|---|---|
| `player` | a `ServerPlayer` entity | `character-id: s64` (store), or `dev:<name>` for unpersisted |
| `npc` | a `population` named character, embodied or virtual | HL `CharacterID` (string) |
| `creature` | an `enemies` / `beasts` / `wildlife` agent | none (transient) |
| `projectile` | a `shared::combat::Projectile` | none |
| `world-object` | a `WorldObjectId` (doors, chests, braziers, trial pieces, reactables) | the `WorldObjectId` string |
| `item-stack` | an item id + count in an inventory | item id (stacks are fungible) |
| `zone` | a host zone (§7.8) | zone id string |

### 6.2 Methods (summary; the WIT is in §7)

- **All living entities** (`player`, `npc`, `creature`): `id`, `name`, `kind`, `position`,
  `rotation`, `world`, `region`, `health`, `max-health`, `damage(amount, cause, attacker?)`,
  `heal(amount)`, `set-health`, `effects()` (stun / slow / disarm / stealth / buff until-ticks),
  `apply-effect(effect, secs)`, `clear-effects`, `is-knocked-out`, `data()`, `meta`.
- **`player`**: `character-id`, `account` (opaque), `house`, `year`, `combat-level`, `xp`,
  `knowledge(subject)`, `mana`, `gold`, `inventory()`, `equipped()`, `give(item, qty, reason)`,
  `take(item, qty, reason)`, `add-gold`, `teleport(pos, yaw, world?)` (always through
  `transit::begin`, as the server agent asked: never a raw `Position` write), `kick(reason)`,
  `has-permission(node)`, `send-*` UI (§13), `spells-learned`, `learn-spell` / `revoke-spell`,
  `loadout`, `appearance` (read), `is-bot`, `ping-ms`, `movement-mode`.
- **`npc`**: `character-id`, `display-name`, `npc-kind` (student / professor / ghost / vendor /
  townsperson…), `house`, `year`, `is-embodied`, `activity`, `go-to(location | pos, activity,
  station-hint)`, `set-override` / `clear-override` (the `ScheduleOverrides` hook, generalised),
  `say(line-id)` (parked chatter stays off), `task`.
- **`creature`**: `enemy-id`, `level`, `faction`, `target`, `set-target`, `leash-home`.
- **`world-object`**: `object-id`, `family`, `state`, `set-open`, `set-locked`, `reset`.
- **`projectile`**: `spell`, `caster`, `origin`, `dir`, `speed`, `remove`.

### 6.3 Persistent data containers (Bukkit `PersistentDataContainer`)

Every holder exposes `data() -> data-container`. Keys are namespaced `"<plugin-id>:<key>"`. A
plugin may **write** only its own namespace and **read** any namespace not marked private (the
same openness Bukkit has; `set-private(key)` hides it).

| Holder | Lifetime | Stored in |
|---|---|---|
| player (per **character**) | permanent | store table `plugin_data` (holder `char:<id>`) |
| account | permanent | `plugin_data` (holder `acct:<id>`) |
| world object | permanent | `plugin_data` (holder `obj:<id>`) |
| npc (named) | permanent | `plugin_data` (holder `npc:<CharacterID>`) |
| item **type** | permanent | `plugin_data` (holder `item:<id>`); per-instance item data is future work, because HL items are fungible stacks today |
| world / server | permanent | `plugin_data` (holder `world`) |
| creature / projectile | entity lifetime | memory only |

Values: `bool | s64 | f64 | string | bytes | list<string> | list<s64>`. Containers load with the
holder (a player's at join, alongside the M8 restore) into memory. Reads are synchronous, and
writes are write-behind through the store's single writer (FIFO, so they can never reorder against
the character save). Caps: 64 KiB per holder per plugin, and 16 MiB in memory per plugin.

**Transient metadata** (Bukkit `Metadatable`): `set-meta` / `get-meta` on any handle. It lives in
memory only and is cleared on despawn or plugin reload.

---

## 7. Host API (WIT sketches)

Package `openhl:plugin@0.1.0`, files under `crates/plugin-api/wit/`. These sketches show shape and
breadth; the final WIT is written in phase 2 and reviewed against this list. The host implements
every interface. The guest implements `world plugin`'s exports.

### 7.1 Common types

```wit
package openhl:plugin@0.1.0;

interface types {
  record vec3 { x: f32, y: f32, z: f32 }
  type tick = u32;                       // lightyear tick, 60 Hz, shared by every peer
  enum world-kind { overland, dungeon }
  record world-ref { kind: world-kind, key: string }   // dungeon key, "" = overland
  enum house { gryffindor, hufflepuff, ravenclaw, slytherin }
  enum priority { lowest, low, normal, high, highest, monitor }

  variant error {
    stale-handle,
    denied(string),          // missing permission node or capability
    invalid(string),         // bad argument (range, length, unknown id)
    unavailable(string),     // subsystem off on this server (no game DB, --no-db…)
    budget,                  // per-tick budget exhausted (calls refused for this tick)
    internal(string),
  }

  enum damage-cause { spell, combo, finisher, melee, explosion, takedown, reflect, plugin }
  variant effect {
    none, stun(f32), disarm(f32), slow(f32), stealth(f32),
    lift(tuple<f32, f32>), pull(tuple<f32, f32, f32>), push(tuple<f32, f32, f32>),
  }
  enum spell-id-kind { builtin, custom }
  record spell-ref { kind: spell-id-kind, key: string }   // "stupefy", or "myplugin:frostbolt"
}
```

### 7.2 Entities and players

```wit
interface entities {
  use types.{vec3, world-ref, error, effect, damage-cause, house, tick, spell-ref};
  use data.{data-container};

  enum entity-kind { player, npc, creature, beast, wildlife, projectile }

  resource entity {
    kind: func() -> entity-kind;
    name: func() -> string;
    position: func() -> result<vec3, error>;
    yaw: func() -> result<f32, error>;
    world: func() -> result<world-ref, error>;
    region: func() -> option<string>;
    health: func() -> result<f32, error>;
    max-health: func() -> result<f32, error>;
    set-health: func(hp: f32) -> result<_, error>;                // perm: entity.health
    damage: func(amount: f32, cause: damage-cause, attacker: option<borrow<entity>>) -> result<_, error>;
    heal: func(amount: f32) -> result<_, error>;
    apply-effect: func(e: effect) -> result<_, error>;            // perm: entity.effects
    knocked-out: func() -> bool;
    data: func() -> result<data-container, error>;
    set-meta: func(key: string, value: list<u8>);
    get-meta: func(key: string) -> option<list<u8>>;
    as-player: func() -> option<player>;
    as-npc: func() -> option<npc>;
    as-creature: func() -> option<creature>;
  }

  resource player {
    entity: func() -> entity;
    character-id: func() -> s64;            // 0 = unpersisted dev/bot
    account: func() -> string;              // opaque, stable, never the username/email/IP
    house: func() -> option<house>;
    year: func() -> u8;
    combat-level: func() -> u32;
    xp: func() -> u64;
    knowledge: func(subject: string) -> u32;
    mana: func() -> f32;
    gold: func() -> u64;
    is-bot: func() -> bool;
    ping-ms: func() -> u32;
    movement-mode: func() -> string;        // walk | broom | mount-ground | mount-fly | swim | …
    has-permission: func(node: string) -> bool;
    teleport: func(to: vec3, yaw: f32, world: option<world-ref>) -> result<_, error>; // via transit
    kick: func(reason: string) -> result<_, error>;                                   // perm: player.kick
    inventory: func() -> inventory.bag;
    award-xp: func(amount: u64, reason: string) -> result<_, error>;                  // perm: progression.xp
    award-house-points: func(delta: s32, reason: string, key: string) -> result<_, error>;
    learn-spell: func(spell: spell-ref) -> result<_, error>;
    revoke-spell: func(spell: spell-ref) -> result<_, error>;
  }

  resource npc {
    entity: func() -> option<entity>;       // none while virtual (not embodied)
    character-id: func() -> string;         // HL CharacterID
    npc-kind: func() -> string;
    activity: func() -> string;
    location: func() -> option<string>;     // HL LocationID
    go-to: func(target: npc-goal) -> result<_, error>;      // perm: npc.control
    set-override: func(location: string, activity: string) -> result<_, error>;
    clear-override: func();
  }
  variant npc-goal { location(tuple<string, string>), point(tuple<vec3, f32>) }

  resource creature {
    entity: func() -> entity;
    enemy-id: func() -> string;
    level: func() -> u32;
    target: func() -> option<entity>;
    set-target: func(t: option<borrow<entity>>) -> result<_, error>;
  }

  // Queries (bounded results; the host caps lists at 512)
  online-players: func() -> list<player>;
  player-by-name: func(name: string) -> option<player>;
  player-by-character: func(id: s64) -> option<player>;
  near: func(at: vec3, radius: f32, kinds: list<entity-kind>, world: option<world-ref>) -> list<entity>;
  in-zone: func(zone: string, kinds: list<entity-kind>) -> list<entity>;
  npc-by-id: func(character-id: string) -> option<npc>;
  npcs: func() -> list<npc>;

  // Spawning (perm: entity.spawn); plugin owns what it spawns
  spawn-creature: func(enemy-id: string, at: vec3, world: option<world-ref>, level: option<u32>) -> result<creature, error>;
  spawn-npc: func(def: content.npc-def, at: vec3) -> result<npc, error>;
  despawn: func(e: borrow<entity>) -> result<_, error>;    // own spawns; others need entity.manage-any
}
```

### 7.3 Events (guest-side handler exports + host-side subscribe)

```wit
interface events {
  use types.{priority, vec3, world-ref, effect, damage-cause, spell-ref, tick};
  use entities.{player, entity, npc, creature};

  enum event-kind {
    server-started, server-stopping, server-console-command, plugin-enabled, plugin-disabled,
    player-pre-login, player-join, player-ready, player-quit, player-kick, player-move,
    player-region-change, player-zone-enter, player-zone-leave, player-world-change,
    player-teleport, player-floo, player-floo-discover, player-dungeon-enter, player-dungeon-leave,
    player-mode-change, player-appearance-change, player-chat, player-command, player-ui,
    object-interact, object-unlock, object-door-change, object-chest-open, object-collectible-found,
    object-spell-react, object-state-change, object-puzzle-solved,
    inventory-equip, inventory-unequip, inventory-use, inventory-pickup, inventory-change,
    vendor-open, vendor-buy, vendor-sell, craft-start, craft-collect, gather-harvest, gather-capture,
    combat-cast, combat-utility-cast, combat-projectile-launch, combat-projectile-hit,
    entity-damage, entity-ko, entity-heal, combat-block, combat-perfect-block, combat-perfect-dodge,
    combat-combo, combat-takedown, player-respawn, combat-pvp-result,
    player-xp-gain, player-level-change, player-knowledge-gain, player-spell-learned,
    player-year-change, school-house-points, school-bell, school-announcement,
    school-lesson-start, school-lesson-end, school-curfew-change, school-curfew-caught, school-exam-result,
    npc-embody, npc-disembody, npc-activity-change, npc-arrive, npc-station, npc-path-failed,
    creature-spawn, creature-target, creature-defeat, beast-spawn,
    world-minute, world-time-phase, world-time-set, world-weather-change, world-season-change,
    world-event-start, world-dungeon-reset, world-train,
    timer-fired, service-event,
  }

  record filter {
    players-only: bool,
    entity-kinds: list<entities.entity-kind>,
    zones: list<string>,
    worlds: list<world-ref>,
    spells: list<spell-ref>,
    items: list<string>,
  }

  /// Subscribe; returns a subscription id the handler export receives back.
  subscribe: func(kind: event-kind, prio: priority, ignore-cancelled: bool, f: option<filter>) -> u32;
  unsubscribe: func(id: u32);

  // ---- payloads (a representative subset; one record per kind) ----
  record damage {
    victim: borrow<entity>, attacker: option<borrow<entity>>, cause: damage-cause,
    spell: option<spell-ref>, base: f32, amount: f32, effect: effect, blocked: bool,
    world: world-ref, victim-zones: list<string>, attacker-zones: list<string>,
  }
  record damage-mut { amount: option<f32>, effect: option<effect> }

  record vendor-buy { player: borrow<player>, vendor: string, item: string, qty: u32, unit-price: u32 }
  record vendor-buy-mut { qty: option<u32>, unit-price: option<u32> }

  record chat { player: borrow<player>, channel: string, text: string, recipients: list<borrow<player>> }
  record chat-mut { text: option<string>, recipients: option<list<borrow<player>>> }

  record respawn { player: borrow<player>, at: vec3, world: world-ref, ko-secs: f32 }
  record respawn-mut { at: option<tuple<vec3, world-ref>>, ko-secs: option<f32> }

  variant event {
    player-join(tuple<borrow<player>, bool, vec3>),
    entity-damage(damage),
    vendor-buy(vendor-buy),
    player-chat(chat),
    player-respawn(respawn),
    // … one case per event-kind
  }
  variant event-mut {
    player-join(vec3), entity-damage(damage-mut), vendor-buy(vendor-buy-mut),
    player-chat(chat-mut), player-respawn(respawn-mut),
    // … one case per mutable kind
  }

  variant outcome { pass, cancel(option<string>), uncancel, modify(event-mut), cancel-and-modify(tuple<option<string>, event-mut>) }

  record delivery { sub: u32, cancelled: bool, ev: event }
}
```

The guest exports (in `world plugin`, §7.14):

```wit
  export on-event:  func(d: events.delivery) -> events.outcome;            // single, synchronous
  export on-batch:  func(sub: u32, ds: list<events.delivery>) -> list<events.outcome>; // gates
  export on-events: func(ds: list<events.delivery>);                       // batched notify
```

The SDK hides the three shapes behind typed handlers, so authors write
`#[on(EntityDamage, priority = High, ignore_cancelled)] fn f(e: &mut Damage) -> Outcome`.

### 7.4 Inventory, items, economy

```wit
interface inventory {
  use types.{error};
  resource bag {
    count: func(item: string) -> u32;
    items: func() -> list<tuple<string, u32>>;
    equipped: func() -> list<tuple<string, string>>;      // slot, item
    give: func(item: string, qty: u32, reason: string) -> result<u32, error>;   // perm: inventory.give
    take: func(item: string, qty: u32, reason: string) -> result<u32, error>;   // perm: inventory.take
    add-gold: func(delta: s64, reason: string) -> result<u64, error>;          // perm: economy.gold
  }
  // Every change is one audited store transaction (M8 rule): reason = "<plugin-id>: <reason>".
  item-exists: func(item: string) -> bool;
  item-info: func(item: string) -> option<item-info>;
  record item-info { id: string, name: string, category: string, buy-price: u32, sell-price: option<u32>, stackable: bool }
  vendors: func() -> list<string>;
  vendor-catalog: func(vendor: string) -> list<tuple<string, u32, u32>>;   // item, price, stock
}
```

### 7.5 Commands and permissions

```wit
interface commands {
  use types.{error};
  use entities.{player};
  record command-spec {
    name: string, aliases: list<string>, usage: string, description: string,
    permission: option<string>,            // node checked before on-command is called
    console: bool,                         // runnable from the server console
  }
  register: func(spec: command-spec) -> result<_, error>;      // conflicts → "<plugin>:<name>" only
  variant sender { console, player(borrow<player>), plugin(string) }
  // guest exports: on-command(sender, name, args) -> result<string, string>
  //                on-tab-complete(sender, name, args) -> list<string>
}

interface permissions {
  use entities.{player};
  has: func(p: borrow<player>, node: string) -> bool;
  declare: func(node: string, description: string, default: permission-default);
  enum permission-default { everyone, admin, nobody }
  grant: func(p: borrow<player>, node: string, secs: option<u32>) -> result<_, types.error>;   // perm: permissions.manage
  revoke: func(p: borrow<player>, node: string) -> result<_, types.error>;
}
```

### 7.6 Scheduler

```wit
interface scheduler {
  variant when {
    ticks(u32),                 // server ticks (60 Hz)
    millis(u32),                // real time
    game-minutes(u32),          // on the game clock (scales with --clock-scale; pauses at 0)
    game-time(tuple<option<u8>, u16>),  // next (weekday?, hhmm)
  }
  /// Fires timer-fired with `token` (the guest's own id). Repeating if `every` is set.
  schedule: func(first: when, every: option<when>, token: u64) -> u32;
  cancel: func(id: u32);
  /// Async (Bukkit runTaskAsynchronously): runs `on-async(token, input)` in a SEPARATE instance of
  /// this plugin on a worker thread. That instance has no world access (entities/ui/… return
  /// unavailable), only compute + storage. Result comes back as timer-fired with the output.
  run-async: func(token: u64, input: list<u8>) -> u32;
}
```

### 7.7 Config, storage, data containers

```wit
interface config {
  /// The plugin's config.toml as TOML text (the SDK deserialises it with serde into the
  /// author's struct). Written from declared defaults on first run.
  read: func() -> string;
  /// Declares the config schema (key, type, default, doc) so docs/properties includes it (§12).
  declare: func(entries: list<properties.prop-decl>);
}

interface data {
  variant value { b(bool), i(s64), f(f64), s(string), bytes(list<u8>), strs(list<string>), ints(list<s64>) }
  resource data-container {
    get: func(key: string) -> option<value>;          // "plugin:key"
    set: func(key: string, v: value) -> result<_, types.error>;   // own namespace only
    remove: func(key: string);
    keys: func(namespace: string) -> list<string>;
    set-private: func(key: string);
  }
  world: func() -> data-container;
  account: func(account: string) -> data-container;
  world-object: func(id: string) -> data-container;
  item-type: func(id: string) -> data-container;
  npc: func(character-id: string) -> data-container;
}

interface storage {
  /// Plugin KV (global, write-behind, cached; 16 MiB per plugin).
  kv-get: func(key: string) -> option<list<u8>>;
  kv-set: func(key: string, v: list<u8>);
  kv-delete: func(key: string);
  kv-scan: func(prefix: string, limit: u32) -> list<tuple<string, list<u8>>>;
  /// SQL (perm: storage.sql). Tables are confined to the plugin's prefix `p_<id>_` in the server DB.
  /// Runs on the store thread; the result arrives as timer-fired(token) with rows.
  migrate: func(version: u32, sql: string) -> result<_, types.error>;   // on-load only
  query: func(sql: string, params: list<data.value>, token: u64) -> result<_, types.error>;
  record rows { columns: list<string>, rows: list<list<data.value>> }
  take-result: func(token: u64) -> option<result<rows, string>>;
}
```

### 7.8 World, zones, time, weather, game data

```wit
interface world {
  use types.{vec3, world-ref, error};
  record clock { day: u32, weekday: u8, hhmm: u16, scale: f32 }
  now: func() -> clock;
  set-time: func(weekday: option<u8>, hhmm: u16) -> result<_, error>;   // perm: world.time
  weather: func() -> string;
  set-weather: func(kind: string, secs: option<u32>) -> result<_, error>; // perm: world.weather
  season: func() -> tuple<string, option<string>>;
  tick: func() -> types.tick;
  region-at: func(at: vec3) -> option<string>;
  ground-at: func(at: vec3) -> option<vec3>;                    // down-ray on loaded collision
  line-of-sight: func(from: vec3, to: vec3) -> bool;
  line-of-sight-batch: func(pairs: list<tuple<vec3, vec3>>) -> list<bool>;  // ≤256 per call
  path: func(from: vec3, to: vec3, max-expansions: u32) -> option<list<vec3>>; // core nav, budgeted
  location: func(hl-location-id: string) -> option<location>;  // HL Locations: point + volume
  record location { id: string, point: vec3, yaw: f32, extent: option<vec3>, rot-z: f32, parent: option<string> }
  world-object-state: func(id: string) -> option<string>;
  set-door: func(id: string, open: bool, locked: option<bool>) -> result<_, error>; // perm: world.objects
}

interface zones {
  use types.{vec3, world-ref, error};
  variant shape {
    sphere(tuple<vec3, f32>),
    box(tuple<vec3, vec3>),                        // min, max
    prism(tuple<list<tuple<f32, f32>>, f32, f32>), // xz polygon, y min, y max
    hl-location(string),                           // an HL Locations oriented volume
    region(string),                                // a world region key (hw_*, hm_*…), glob ok
  }
  record zone-def {
    id: string, name: string, world: option<world-ref>, shape: shape, priority: s32,
    flags: list<tuple<string, string>>,   // well-known flags below, plus plugin-defined ones
    show-banner: bool,                    // HL zone banner on enter
  }
  define: func(z: zone-def) -> result<_, error>;   // perm: zones.define
  remove: func(id: string);
  at: func(at: vec3, world: option<world-ref>) -> list<string>;      // highest priority first
  flag: func(at: vec3, world: option<world-ref>, flag: string) -> option<string>;
}
```

Well-known zone flags, evaluated natively by the core with no guest call: `pvp=deny|allow`,
`damage=deny`, `broom=deny`, `mount=deny`, `cast=deny`, `entry=deny` (pushed back out through
transit), `curfew=exempt`, `safe-logout=true`. Flags that affect **predicted** movement (`broom`,
`mount`) are replicated to clients with the zones (§14), so prediction refuses the same take-off
the server would.

```wit
interface gamedb {
  /// Read-only SELECT over the player's own PhoenixGameData.sqlite (perm: gamedb.read).
  /// The connection is opened read-only with an authorizer that denies everything but SELECT/READ.
  /// Results are capped (10k rows) and the call is budgeted.
  query: func(sql: string, params: list<data.value>) -> result<storage.rows, types.error>;
}
```

`gamedb` is how first-party plugins keep "all content from the player's install". The schedules
plugin reads `CharacterDefinition`, `ActivityDefinition`, `Schedule_Overland` and friends exactly
as `population.rs` does today. Data stays on the server. Plugins can't read asset bytes (paks); the
asset provider is not exposed.

### 7.9 Combat and content

```wit
interface combat {
  use types.{spell-ref, error};
  record spell-def {
    key: spell-ref, name: string, base: string,   // base = builtin spell whose visuals/delivery it uses
    damage: f32, mana: f32, cooldown: f32, range: f32, speed: option<f32>, radius: option<f32>,
    effect: types.effect, blockable: bool, breaks-protego: bool, category: string,
  }
  spell: func(key: spell-ref) -> option<spell-def>;
  spells: func() -> list<spell-def>;
  // Builtin numbers are changed through properties (spell.<key>.*, §12), not here.
}

interface content {
  use types.{error};
  use combat.{spell-def};
  record item-def { id: string, base-item: string, name: string, description: string,
                    category: string, buy-price: u32, sell-price: option<u32>, stack: u32,
                    gear-stats: option<list<tuple<string, f32>>>, use-effect: option<string> }
  record recipe-def { id: string, station: string, inputs: list<tuple<string, u32>>,
                      outputs: list<tuple<string, u32>>, secs: f32 }
  record npc-def { id: string, name: string, base-character: option<string>,   // HL CharacterID look
                   appearance: option<string>, kind: string, house: option<types.house> }
  record vendor-def { id: string, npc: string, lines: list<tuple<string, u32, u32>> }
  register-item: func(d: item-def) -> result<_, error>;       // perm: content.items
  register-spell: func(d: spell-def) -> result<_, error>;     // perm: content.spells
  register-recipe: func(d: recipe-def) -> result<_, error>;   // perm: content.recipes
  register-vendor: func(d: vendor-def) -> result<_, error>;   // perm: content.vendors
}
```

### 7.10 UI

The UI interface is in §13.6.

### 7.11 Properties

```wit
interface properties {
  variant prop-value { b(bool), i(s64), f(f64), s(string), list-f(list<f64>), list-s(list<string>) }
  enum scope { server, replicated, predicted }
  enum reload { live, restart }
  record prop-decl {
    key: string, ty: string, default: prop-value, doc: string, unit: option<string>,
    min: option<f64>, max: option<f64>, choices: list<string>, scope: scope, reload: reload,
  }
  get: func(key: string) -> option<prop-value>;
  /// Override (perm: properties.write:<glob>). Applies at the plugin layer (§12.3).
  set: func(key: string, v: prop-value) -> result<_, types.error>;
  clear: func(key: string);
  declare: func(d: prop-decl) -> result<_, types.error>;   // under plugin.<id>.* only
  // guest export: on-property-change(key, value) for subscribed keys
  watch: func(key-glob: string);
}
```

### 7.12 Services and inter-plugin calls

```wit
interface services {
  use types.{error, priority};
  /// Provide a service, e.g. "economy@1". Highest service priority wins (Bukkit ServicePriority).
  register: func(name: string, prio: priority) -> result<_, error>;
  provider: func(name: string) -> option<string>;       // plugin id
  /// Synchronous call into the provider's export `on-service(name, method, payload) -> result<list<u8>, string>`.
  /// Re-entrancy: depth ≤ 4, no plugin twice on one call stack. Payloads: the SDK encodes
  /// with postcard/serde (typed client crates), any encoding is allowed.
  call: func(name: string, method: string, payload: list<u8>) -> result<list<u8>, error>;
  /// Custom events on the bus (service-event), delivered next dispatch point.
  publish: func(topic: string, payload: list<u8>);
  subscribe-topic: func(topic: string);
}
```

### 7.13 Logging and misc

```wit
interface log {
  enum level { trace, debug, info, warn, error }
  log: func(l: level, msg: string);    // → server.log as "plugin <id>: …", rate-limited
}
```

The guest also gets WASI p2 `wasi:clocks`, `wasi:random` and `wasi:cli/stdout|stderr` (routed to
`log`), plus `wasi:filesystem` preopened to `plugins/<id>/data/` only (quota 256 MiB). There are
no sockets, no environment variables (`wasi:cli/environment` returns empty) and no process
spawning.

### 7.14 The world

```wit
world plugin {
  import types; import entities; import events; import inventory; import commands;
  import permissions; import scheduler; import config; import data; import storage;
  import world; import zones; import gamedb; import combat; import content; import ui;
  import properties; import services; import log;

  export on-load: func() -> result<_, string>;         // declare props/config/permissions, migrate SQL
  export on-enable: func() -> result<_, string>;       // subscribe, register commands/services, spawn
  export on-disable: func(reason: string);             // stop | reload | dependency | server-stop
  export on-event: func(d: events.delivery) -> events.outcome;
  export on-batch: func(sub: u32, ds: list<events.delivery>) -> list<events.outcome>;
  export on-events: func(ds: list<events.delivery>);
  export on-command: func(s: commands.sender, name: string, args: list<string>) -> result<string, string>;
  export on-tab-complete: func(s: commands.sender, name: string, args: list<string>) -> list<string>;
  export on-service: func(name: string, method: string, payload: list<u8>) -> result<list<u8>, string>;
  export on-async: func(token: u64, input: list<u8>) -> list<u8>;
  export on-property-change: func(key: string, v: properties.prop-value);
  export save-state: func() -> list<u8>;
  export load-state: func(s: list<u8>);
}
```

The SDK provides default implementations of every export, so a plugin implements only what it
uses.

---

## 8. Lifecycle, manifest, ordering, services

### 8.1 `plugin.toml`

```toml
[plugin]
id = "openhl-pvp-rules"              # [a-z0-9-], unique; namespace for data keys, props, commands
name = "PvP Rules & Safezones"
version = "0.1.0"                    # semver
api = "0.1"                          # openhl:plugin WIT version it was built against (§19.2)
authors = ["OpenHL contributors"]
license = "AGPL-3.0-or-later"        # informational; any licence is allowed (§20.2)
description = "PvP on/off per zone, safezones, combat-logging rules."
entry = "plugin.wasm"

[dependencies]                       # hard: present + enabled first (Bukkit depend)
[soft-dependencies]                  # loaded first when present (softdepend)
"openhl-schedules" = "^0.1"
[load-before]                        # loadbefore
ids = []

[provides]
services = ["pvp-rules@1"]

[permissions]                        # capabilities the plugin needs (§8.3)
capabilities = ["zones.define", "entity.effects", "ui.send", "properties.write:pvp.*", "storage.kv"]

[limits]                             # requests; the server caps them
memory_mb = 32
tick_budget_us = 300                 # average per tick over 1 s (§17.5)

[[commands]]                         # declared up front for /help + docs; registered in on-enable
name = "safezone"
usage = "/safezone <add|remove|list> …"
permission = "pvp-rules.admin"

[[permission-nodes]]
node = "pvp-rules.admin"
default = "admin"
description = "Define and remove safezones."
```

### 8.2 Load order and lifecycle

1. **Discover.** Scan `plugins/*/plugin.toml`. Disabled in `server.toml` → skip.
2. **Resolve.** Build the graph from `dependencies`, `soft-dependencies` and `load-before`. A
   missing hard dependency or a version mismatch keeps that plugin (and its dependants) unloaded,
   with a clear log line. Cycles → refuse every plugin in the cycle. The order is topological,
   with ties broken by id.
3. **Compile / instantiate** each one (in parallel, off the main thread).
4. **`on-load`** in order. A plugin may: declare properties, config and permission nodes, run
   `storage.migrate`, register content (items, spells, recipes). It may **not** subscribe, touch
   entities or send UI (`error::unavailable`).
5. Apply property overrides and build the client sync tables.
6. **`on-enable`** in order: subscribe, register commands and services, schedule, define zones,
   spawn.
7. Runtime.
8. **`on-disable`** in reverse order (server stop, `/plugin disable`, reload, dependency
   disabled).

Plugins finish enabling **before** the server starts listening (`start_server` waits for the
plugin host's `Ready` state), so the first player to join already sees every rule.

### 8.3 Capabilities: the owner approves

A manifest lists capabilities. The server owner grants them in `server.toml`:

```toml
[plugins.openhl-pvp-rules]
enabled = true
grant = ["zones.define", "entity.effects", "ui.send", "properties.write:pvp.*", "storage.kv"]
# or: grant = "all-requested"   (first-party plugins ship pre-granted in the default server.toml)
```

If a plugin requests capabilities that aren't granted, it does not load, and the log lists what is
missing. A host function needing an ungranted capability returns `error::denied`, never a trap.
Capabilities (v0.1): `entity.health`, `entity.effects`, `entity.spawn`, `entity.manage-any`,
`player.kick`, `player.teleport`, `player.wallet` (read a player's verified wallet address:
`data-get(player, "openhl:wallet")`, [login.md](login.md)), `inventory.give`, `inventory.take`, `economy.gold`,
`progression.xp`, `progression.house-points`, `progression.spells`, `npc.control`, `world.time`,
`world.weather`, `world.objects`, `zones.define`, `content.items`, `content.spells`,
`content.recipes`, `content.vendors`, `properties.write:<glob>`, `storage.kv`, `storage.sql`,
`gamedb.read`, `ui.send`, `ui.broadcast`, `chat.send`, `commands.register`,
`permissions.manage`, `services.provide`.

### 8.4 Admin console

- `/plugins` lists each plugin's id, version, state (ENABLED / DISABLED / FAILED / WAITING-DEP),
  µs/tick (average and p99), memory and strikes.
- `/plugin enable|disable|reload|info <id>`.
- `/plugin timings` shows per-handler cost, like Paper's `/timings`.

In-game, the same commands need the `openhl.admin.plugins` permission.

### 8.5 Services manager (Bukkit `ServicesManager`)

`services.register("economy@1", normal)` exposes a service. Any plugin resolves the provider and
calls `services.call("economy@1", "balance", payload)`. Rules:

- The major version is in the name. A breaking change means a new name (`economy@2`), and a
  provider may serve both.
- Typed client crates: a provider can publish a small Rust crate (`openhl-economy-api`) with its
  method structs and serde encodings. Other languages use the documented encoding (postcard by
  default; JSON is allowed).
- Calls are synchronous and nest at most 4 deep, with no plugin appearing twice on one call stack.
  The callee's time is charged to the callee.

**The core's façades are services in disguise.** `player.award-xp`, `award-house-points` and
`inventory` call native modules today. When `openhl-school` becomes a plugin it registers
`progression@1`, and the façade forwards to it. Callers never change. This is how gameplay leaves
the core without breaking the API.

---

## 9. Commands, permissions, chat

### 9.1 Commands

- One command registry serves the console and players. The `main.rs` `console` match moves onto
  it: core commands (`/list`, `/tp`, `/kick`, `/say`, `/time`, `/save`, `/school`…) register
  natively with the same `command-spec`, so `/help` lists everything, core or plugin.
- Conflicts: the first registrant in load order gets `/name`, and `/<plugin-id>:name` always
  works. A `server.toml` alias table can remap.
- Tab completion: the client sends `ChatComplete { line }`, and the server answers through
  `on-tab-complete` (10/s per player).
- Rate limits: `chat.command_rate` (5/s, burst 10); lines are capped at 256 chars. The host splits
  arguments and supports quoted strings.

### 9.2 Permissions

- Nodes are dotted strings with wildcards (`pvp-rules.*`).
- Groups live in `server.toml` (`[permissions.groups.admin] nodes = ["*"]`), and per-character
  grants live in the store (table `permissions`, migration 8).
- Node defaults are `everyone | admin | nobody`. The console is always allowed.
- Resolution order: explicit deny > explicit grant > group > default.

### 9.3 Chat (new core transport)

Text chat doesn't exist yet (`docs/FEATURE-GAPS.md`: "biggest pure-MP gap"). It becomes core
**transport**:

- `ChatSend { channel, text }` (client → server), `ChatLine { channel, from, text, style }`
  (server → client), and `ChatComplete` / `ChatCompletions`.
- Channels: `say` (proximity, `chat.say_radius_m` = 30), `house`, `whisper`, `global`, `system`.
- `player.chat` fires before delivery. It is cancellable, and handlers can mutate the text and the
  recipients. That is enough for community plugins to do formatting, filters, mutes or RP
  channels.

The chat box is client work (UI agent). Until it ships, commands come from the console, and
plugins can use a `text-input` dialog (§13).

---

## 10. Scheduler (Bukkit `BukkitScheduler`)

- **Sync tasks** fire as `timer-fired` at the Dispatch point (§17.1) on the main thread, with full
  API access.
  - Triggers: ticks, real ms, game minutes, or the next game time (`weekday?, hhmm`). Tasks can
    repeat.
  - Game-time triggers follow `/time` jumps, and a jump never replays more than one missed firing
    (`school::bells`' rule).
- **Async tasks** (`runTaskAsynchronously`): `run-async(token, input)` runs a **second instance**
  of the same component on a worker thread, with no shared memory.
  - Its world-facing host functions return `unavailable`. Storage, `gamedb` and compute work.
  - The output returns to the main instance as `timer-fired`.
  - Example use: the schedules plugin indexing the timetable at load.
- Limits: 1,000 live timers per plugin, a period of at least 1 tick, and 2 concurrent async jobs
  per plugin.

---

## 11. Config and storage

### 11.1 Config (Bukkit `getConfig()`)

- `plugins/<id>/config.toml` is the owner's file. On first run it is written from the plugin's
  **declared** schema, with each key's doc as a TOML comment, so it documents itself.
- Config keys **are properties** under `plugin.<id>.*` (§12). They get type checking, a docs page,
  `/prop get|set` and change notifications (`on-property-change`). `config.read()` returns the
  effective TOML, and the SDK deserialises it into the author's struct.
- A malformed file keeps the plugin disabled, and the log gives the TOML error with line and
  column. The server keeps running.

### 11.2 Storage

| What | API | Where | Sync? |
|---|---|---|---|
| Data containers (§6.3) | `data.*` | store table `plugin_data` | reads sync (cached), write-behind |
| Plugin KV | `storage.kv-*` | store table `plugin_kv(plugin, key, value, updated)` | reads sync (cached at enable, cap 16 MiB), write-behind |
| Plugin SQL | `storage.migrate` / `query` | server DB, tables `p_<id>_*` only | async on the store thread; result at the next dispatch |
| Files | WASI fs | `plugins/<id>/data/` (quota 256 MiB) | sync (small files) |

- **One database**, as the owner asked ("on the server DB"). Plugin tables live in the same
  SQLite file, so the nightly `VACUUM INTO` backup, WAL and migration snapshots cover them. Core
  migration 8 adds `plugin_kv`, `plugin_data`, `plugin_sql_versions` and `permissions`.
- **SQL confinement.** rusqlite's authorizer (feature `hooks`) runs on every plugin statement. It
  denies any table outside `p_<id>_`, and denies `ATTACH`, `DETACH`, `PRAGMA`, `VACUUM`,
  `load_extension` and every core table. A 50 ms `progress_handler` cap per statement stops a
  runaway query from stalling the single writer. Each plugin's migrations are versioned in
  `plugin_sql_versions`.
- **Limitation (v1):** no cross-transaction between core and plugin writes. Inventory and gold
  changes are atomic inside the core's audited transaction, and the plugin's own rows are
  separate. An SDK idempotency-key helper covers the "grant once" case.

---

## 12. Property registry ("everything has its properties in a doc")

### 12.1 What it replaces

Today's tunables are scattered:

- ≈225 `const`s in `crates/server/src` and ≈268 in `crates/shared/src`;
- `pub static SPELLS` in `shared::combat`;
- CLI flags (`--curfew`, `--lesson-secs`, `--enemy-respawn`…);
- the side-file `dungeon_loot.json`;
- `OPENHL_*` A/B env switches.

Two modules already show the target shape. `server::netstate::NetStateTuning` is a documented
`Resource` whose `Default` holds the shipped values; per the server agent, overriding it today
means inserting your own before the plugin. `server::npc_tuning` is a documented const module that
names this doc as its destination. The registry generalises that pattern.

### 12.2 Declaring: `#[derive(Properties)]`

```rust
/// Combat rules every body is held to (docs/properties/combat.md).
#[derive(Resource, Properties, Clone)]
#[props(prefix = "combat")]
pub struct CombatTuning {
    /// Seconds a knocked-out player lies down before the infirmary respawn.
    #[prop(unit = "s", min = 0.0, max = 120.0, scope = server, reload = live)]
    pub ko_secs: f32,
    /// Mana regenerated per second while Protego is down.
    #[prop(unit = "mana/s", min = 0.0, scope = replicated)]
    pub mana_regen: f32,
    /// Movement speed multiplier while slowed (Arresto Momentum).
    #[prop(min = 0.0, max = 1.0, scope = predicted, reload = restart)]
    pub slow_factor: f32,
}
impl Default for CombatTuning {
    fn default() -> Self { Self { ko_secs: 5.0, mana_regen: 8.0, slow_factor: 0.35 } }
}
```

What the derive generates:

- A `PropertySet` impl: a static list of `PropDecl { key: "combat.ko_secs", ty, default, doc
  (from the `///` comment), unit, range, choices, scope, reload, source: file!() }` plus typed
  get/set by key.
- `app.register_properties::<CombatTuning>()` inserts the resource with the effective values and
  updates it on change. **Systems read the resource** (`Res<CombatTuning>`), which costs the same
  as reading a const.

Beyond scalar fields:

- **Tables of records** (`#[prop(table)]`) produce keys like `spell.stupefy.damage`.
  `shared::combat::SPELLS` becomes a `SpellTable` resource whose defaults are today's static rows,
  and `spell.def()` call sites move to `Res<SpellTable>` (a mechanical change).
- **Curves**: `ty = "curve"` is piecewise-linear `[[x, y], …]` or a named formula with parameters.
- **Install-derived defaults**: `from_install("SpellDefinition.CooldownTime")`. The docs show the
  source, not a copied value.

### 12.3 Layers (lowest → highest)

1. **Code default** (`Default`, or the install-derived value).
2. **`server.toml [properties]`**: the owner's base values. CLI flags (`--curfew`…) stay as
   shortcuts that write this layer, so no launch script breaks.
3. **Plugins**: `properties.set`, which needs `properties.write:<glob>`. If two plugins set one
   key, the later one in load order wins, with a one-off conflict log line.
4. **`server.toml [properties.locked]`**: keys plugins may **not** override (`set` → `denied`).
5. **Console**: `/prop set <key> <value>` at runtime; `/prop reset` drops it. It persists in
   `world_state` as `prop:<key>`.

`/prop get <key>` prints the effective value **and which layer set it**.

### 12.4 Scope and reload

| Scope | Meaning | Runtime change |
|---|---|---|
| `server` | Only the server reads it | `live`: next read. `restart`: logged "takes effect on restart" |
| `replicated` | Clients read it for UI/HUD (curfew hours, max mana for the bar, prices, zone flags) | Pushed to clients (§14) within one send |
| `predicted` | The client **simulation** reads it (movement speeds, slow factor, dodge cooldown, broom limits, cast gating) | **Boot-locked in v1** (restart), because server and predicting client must agree on every tick. v2: tick-scheduled activation (`effective_tick = now + 2 × max RTT`, announced ahead) |

**Ancient Magic is cut.** `Spell::AncientFinisher` / `AncientThrow` and the meter become
`spell.ancient_*.enabled = false` (and `combat.ancient_meter = false`) first. Removing the code is
the combat owner's call.

### 12.5 Generated docs

`openhl-server props dump --out docs/properties/` runs with no install, DB or network. It writes:

- `README.md`: the index of namespaces and counts, and how layering works.
- One page per namespace: `combat.md`, `spell.md`, `pvp.md`, `xp.md`, `school.md`, `curfew.md`,
  `economy.md`, `npc.md`, `enemy.md`, `dungeon.md`, `gathering.md`, `floo.md`, `world.md`,
  `netstate.md`, `persist.md`, `chat.md`, `plugins.md` (the host's own limits), and
  `plugin.<id>.md` per first-party plugin.
- `properties.schema.json`: a JSON Schema for `server.toml`, so editors can complete and validate
  it.

`props dump --check` fails in CI and in the release script (`tools/release/build-release.ps1`) when
the committed docs differ from the registry, so the docs can't rot. A generated row looks like
this:

| Key | Type | Default | Range | Scope | Reload | Description | Source |
|---|---|---|---|---|---|---|---|
| `combat.ko_secs` | f32 (s) | 5.0 | 0–120 | server | live | Seconds a knocked-out player lies down before the infirmary respawn. | `crates/server/src/combat.rs` |

### 12.6 Property inventory (first pass, from today's code)

| Namespace | From | Examples |
|---|---|---|
| `spell.<key>.*` | `shared::combat::SPELLS` | damage, mana, cooldown, range, speed, radius, effect secs, blockable, breaks_protego, enabled |
| `combat.*` | `shared::combat` consts, `combat.rs` | max_health/mana, mana_regen, health_regen(+delay), ko_secs, protego_drain, dodge_*, combo_*, finisher_*, reflect cap, global_cooldown, max_casts_per_sec, max_rewind_secs, slow_factor, infirmary point |
| `pvp.*` | `dungeon_world` (`PVP_REPEAT_SECS`, `PVP_DROP_FRAC`, `PVP_DROP_CAP`), `school::xp::pvp` | default (allow), contested_drop_frac / cap, repeat_secs, xp_base (40), pair decay 24 h, minimum engagement, daily soft cap |
| `xp.*` | `school::xp` | kill formula `10 × level × rank × diff × share`, credit threshold 10 %, rank/tier tables, Year cap `8 + 6 × Year`, banking |
| `school.*` | `--progression`, `--lesson-secs`, `--detention-secs`, `school::{lessons, house, exams}` | progression mode, lesson_secs, section_seats (24), catch-up KP, hp_week_cap, term_weeks (4), exam thresholds (400…1000), retake fee |
| `curfew.*` | `--curfew`, `school::curfew` | start/end, suspicion rates, catch_s 3, search_s 20, portrait_m 8, infirmary_pass_s 120, ladder |
| `economy.*` | `inventory` (`STARTING_MONEY` 150, `MAX_BUY_QTY`, buy floor), `floo` | starting_gold, buy_floor, sell multiplier, floo powder prices/costs, starting floo powder |
| `npc.*` | `population` (`EMBODY_M`, `DISEMBODY_M`, `WAKE`, `BEDTIME`, crowd fill), `npc_tuning`, `--npcs`, `--crowd` | embody_m, max_bodies, max_crowd, virtual_speed, bedtime, talk_group … |
| `enemy.*` / `wildlife.*` / `beast.*` | `enemies`, `wildlife`, `beasts`, CLI | max, respawn_secs, wake/cull m, den refill |
| `dungeon.*` | `dungeon_world`, `dungeon_loot.json` | reset_secs, loot bands (a table property; the JSON file is retired), reach |
| `gathering.*` | `gathering`, `--harvest-respawn` | forage_respawn, node wake/cull |
| `floo.*` | `floo` | discover_m, interact_m, min_hold_s, combat_lock_s, default_discovered |
| `world.*` | `--clock`, `--clock-scale`, `weather`, `seasons` | clock_scale, weather weights, lightning delays, season pin, holiday dates |
| `netstate.*` | `NetStateTuning` | player_hide_m, ai_hide_m, tier_* |
| `persist.*` | `--save-interval`, backup flags | save_interval, backup_hour, backup_keep |
| `chat.*`, `plugins.*` | new | say_radius_m, command_rate; call_deadline_ms, max_memory_mb, budgets |

NPC **schedules** are data, not properties. They come from the install, and owner overrides go in
the schedules plugin's `schedules.toml` (§18.3). Their **knobs** are properties.

---

## 13. Server-driven UI

### 13.1 Model

Plugins declare UI **as data**: a widget tree sent over the protocol, never code. The client
renders it with HL's **real** widgets, textures and fonts through `crates/client/src/hlui`, which
is the renderer.

UI agent v2 (owner of `hlui`) confirmed what hlui can do today:

- `hlui::build::spawn_widget(ui, theme, "<UI_BP_name>", …)` instantiates **any** decoded HL UMG
  blueprint generically, with its layout, textures, fonts, brushes, switchers, scroll boxes and
  animations (`HlAnimPlayer`).
- Widgets are driven **by named child**: set text / image / shown / opacity / tint, and add a
  click component on a named button. Each HL widget therefore needs a small **binding table**
  (which child is the title, body, icon, button).

So **a protocol widget kind exists exactly when its HL widget has a binding table**. That keeps the
UI authentic, and players never run untrusted code.

### 13.2 Primitives

| Kind | Rendered with (HL) | Release (v1)? |
|---|---|---|
| `toast` | `TextNotificationPanel` / `UI_BP_TextNotificationItem` (`HlTextToast`) | **yes** (bound) |
| `notify` (item / gold strip) | `UI_BP_NotificationPanel` / `UI_BP_NotificationItem` (`HlNotify`) | **yes** (bound) |
| `hint` (HL hint plate) | `HintHUD` / `UI_BP_HUDHint` | **yes** (bound) |
| `zone-banner` | `HUD_ZoneNotification` | **yes** (bound) |
| `beacon` (world marker, edge arrow, distance) | `BeaconHUDPanel` / `UI_BP_CompassIcon` | **yes** (bound) |
| `confirm` dialog (title, body, 1–3 buttons) | `UI_BP_GenericPopupScreen` + `UI_BP_MenuTextButton` | **yes** (bound) |
| `item-grid` (icon, count, rarity, price) | `UI_BP_InventoryIconButton` grid (`vendor.rs` `bind_icon`) | **yes** (bound) |
| `text-input` | `UI_BP_InputButton` (needs the 500×60 holder fix from `launcher/hl_screens.rs`) | **yes**, one per window |
| `list` (text rows) | `UI_BP_SavedGameButton` / `UI_BP_CharacterSelectButton` rows | if time, else post-release |
| `tabs` | `UI_BP_FG_CategoryBarButton` | post-release |
| `legend` (key hints) | `UI_BP_LegendBar` / `LegendItem` | post-release |
| `window` / `panel` (HL frame styles, free layout) | HL frame textures + new `hlui` layout code | **post-release** (each new screen has cost 2–3 tester rounds) |
| `text` / `image` / `button` placed freely | HL fonts, `/Game/UI/` textures, `MenuTextButton` | post-release (inside `window`) |
| `progress` | a MaterialNode shader per meter (HL meters are material-drawn) | post-release |
| `slider` / `toggle` | settings-row widgets (bound by name in `settings.rs` today, not generic) | post-release |
| `tooltip` | item tooltips with stats (natively filled in HL) | post-release |
| `hud-anchor` (corner widget: timer, scoreboard) | a `window` docked to a HUD corner | post-release |
| `nameplate` / free world marker | new | post-release |

**Text** is plain text plus a small tag subset (`<b>`, theme colours by name). Any string may be a
**localisation key** with args (`key("pvp.safezone.enter", [name])`), resolved from the plugin's
`lang/<locale>.toml`, which the server sends in the UI sync.

**Images** are referenced **by HL path only**, whitelisted to `/Game/UI/**` textures, at most
1024 px, and never materials. An 8K texture is 40+ MB. The client loads them from its own install,
so no image bytes cross the wire.

### 13.3 Interaction

- **Events in.** Every widget has an id, unique within its window. The client sends `UiEvent {
  window, widget, action: click | submit(text) | select(index) | change(value) | close }`. It
  arrives as the `player.ui` event and is delivered **only to the plugin that owns the window**.
- **The server validates every response.** The host drops events for:
  - windows the player doesn't have open;
  - unknown widgets;
  - actions the widget doesn't support;
  - text longer than the input's declared max;
  - selection indexes out of range.

  Plugins still treat values as untrusted. The SDK's typed widgets help: a `select` arrives as an
  index into the list the plugin itself sent.
- **Updates are patches, not resends.** `open(window)` sends the tree once. After that,
  `patch(window, ops)` sends ops by widget id: `set-text`, `set-shown`, `set-enabled`,
  `set-items`, `set-rows`, `set-value`, `insert`, `remove`. A scoreboard tick sends one string.
- **Patches are despawn-safe.** The client applies patches with `get_entity` / `try_insert`
  guards, because panels can despawn under them. `hudextra` beacons once panicked on exactly that.

### 13.4 Limits and trust

- **Budgets** (per plugin per player): 4 open windows, 32 live beacons, **300 nodes per tree**,
  64 KiB per tree, 20 patches/s, 2 toasts/s. The HUD alone is ~3.1k nodes and layout cost scales
  with node count, so hidden panels collapse with `Display::None`, not `Visibility`. The host
  enforces all of this **before** sending, and overflow is dropped with a log line.
- **The player is always in control.** Esc closes the top plugin window, and the plugin gets
  `close`. A plugin can never cover or drive:
  - the launcher and account screens (sign-in, recovery code, passwords);
  - settings and key remap;
  - Exit / Exit-to-menu and the Field Guide pause (Esc ownership);
  - the HUD vitals, spell loadout and cooldowns;
  - the Floo travel confirm;
  - debug tools (`OPENHL_UI_*`).

  The client enforces these rules; they don't depend on the server.
- **No spoofing.** Plugin windows carry a "server content" mark: the server's name in the frame,
  and a tint on plugin toasts and hints. Plugin text can never use the system notice style, and
  `ServerNotice` and kick text stay core-only.
- **No focus stealing.** A plugin `confirm` or window takes input focus only when the player caused
  it in the last 2 s (interact, command, UI click). Otherwise it queues as a toast: "press F to
  open".

### 13.5 Built-in screens on the same API

The way to prove the API's power is for first-party gameplay screens to use it, wherever an
HL-bound primitive exists:

| Screen today | Becomes | When |
|---|---|---|
| Safezone enter/leave, PvP scoreboard | zone-banner + hint/toast + beacon (`openhl-pvp-rules`) | **release** |
| Curfew notices, bells, announcements (`SchoolEvent`) | toasts / hints / banner from `openhl-school` | with the school migration |
| Dungeon rewards (`ChestLooted`) | `notify` | with the dungeon migration |
| Vendor shop (`VendorCatalog`, `hlui::vendor`) | `openhl-economy` item-grid window | with `openhl-economy`; the native vendor UI stays until then |
| House Cup standings (`HouseStandings`) | `list` window | when `list` ships |
| Class timetable (`school_panels`) | `window` + `tabs` | when `window`/`tabs` ship |

### 13.6 WIT sketch

```wit
interface ui {
  use types.{vec3, error, house};
  use entities.{player};

  variant text { plain(string), key(tuple<string, list<string>>) }     // literal | loc key + args

  record item-cell { id: string, item: string, count: u32, price: option<u32>, enabled: bool, tooltip: option<text> }
  record button { id: string, label: text, enabled: bool }

  variant widget {
    text-block(tuple<string, text>),                     // id, text
    image(tuple<string, string, u16, u16>),             // id, /Game/UI/… texture, w, h
    button(button),
    item-grid(tuple<string, u8, list<item-cell>>),      // id, columns, cells
    %list(tuple<string, list<tuple<string, text>>>),    // id, rows (row id, text)
    text-input(tuple<string, text, u16>),               // id, placeholder, max chars
    tabs(tuple<string, list<tuple<string, text>>>),     // post-release
    progress(tuple<string, f32, text>),                 // post-release
    toggle(tuple<string, text, bool>),                  // post-release
    slider(tuple<string, text, f32, f32, f32>),         // post-release
    group(tuple<string, list<widget>>),                 // layout container (post-release free layout)
  }

  enum frame { popup, vendor, panel, hud-top-left, hud-top-right, hud-bottom-left }
  record window { id: string, title: text, frame: frame, body: list<widget>, closable: bool }

  variant patch-op {
    set-text(tuple<string, text>), set-shown(tuple<string, bool>), set-enabled(tuple<string, bool>),
    set-items(tuple<string, list<item-cell>>), set-rows(tuple<string, list<tuple<string, text>>>),
    set-value(tuple<string, f32>), insert(tuple<string, u32, widget>), remove(string),
  }

  variant target { player(borrow<player>), zone(string), all, house(house) }

  open: func(to: borrow<player>, w: window) -> result<_, error>;          // perm: ui.send
  patch: func(to: borrow<player>, window: string, ops: list<patch-op>) -> result<_, error>;
  close: func(to: borrow<player>, window: string);
  confirm: func(to: borrow<player>, id: string, title: text, body: text, buttons: list<button>) -> result<_, error>;

  toast: func(to: target, t: text) -> result<_, error>;                     // non-player targets: ui.broadcast
  notify: func(to: target, header: text, item: option<string>, count: u32) -> result<_, error>;
  hint: func(to: borrow<player>, id: string, title: text, body: text, once: bool) -> result<_, error>;
  zone-banner: func(to: borrow<player>, title: text, subtitle: text) -> result<_, error>;

  record beacon { id: string, at: vec3, follow: option<u64>, label: text, icon: option<string>,
                  max-distance: option<f32>, ttl-secs: option<f32> }
  beacon-set: func(to: borrow<player>, b: beacon) -> result<_, error>;
  beacon-clear: func(to: borrow<player>, id: string);
  // input: events.player-ui { window, widget, action, value }
}
```

### 13.7 Example: a plugin-defined shop window

```rust
const STOCK: &[(&str, u32)] = &[("Wiggenweld", 40), ("Edurus", 60), ("Maxima", 80)];

#[on(ObjectInteract)]
fn open_shop(e: &mut ObjectInteract) -> Outcome {
    if e.object != "hm_apothecary_counter" { return Outcome::Pass; }
    let cells = STOCK.iter().map(|(id, p)| ItemCell::new(*id, *id).price(*p)).collect();
    ui::open(&e.player, Window::new("brew-shop", text!("Dogweed & Deathcap"), Frame::Vendor)
        .with(Widget::item_grid("stock", 6, cells))
        .with(Widget::text_block("gold", text!("Galleons: {}", e.player.gold()))))
        .ok();
    Outcome::Cancel(None)                          // the counter's default use doesn't run
}

#[on(PlayerUi, window = "brew-shop")]
fn buy(e: &PlayerUi) {
    let UiAction::Click = e.action else { return };
    let Some((item, price)) = STOCK.iter().find(|(id, _)| *id == e.widget) else { return }; // validate
    let bag = e.player.inventory();
    if bag.add_gold(-(*price as i64), "brew-shop").is_ok() {      // audited, refuses below 0
        bag.give(item, 1, "brew-shop").ok();
        ui::patch(&e.player, "brew-shop", &[PatchOp::set_text("gold", text!("Galleons: {}", e.player.gold()))]).ok();
    }
}
```

### 13.8 Example: a PvP scoreboard HUD

In v1 this is a hint plate refreshed by patch, plus a beacon following the leader. After the
release it becomes a `hud-top-right` window with a `list`, and the plugin code barely changes.

```rust
#[on(EntityKo, players_only, priority = Monitor)]
fn tally(e: &EntityKo) {
    let Some(killer) = e.killer.as_ref().and_then(|k| k.as_player()) else { return };
    if !zones::at(e.pos, None).contains(&"arena".into()) { return; }
    killer.entity().data().incr("pvp-rules:arena_kos", 1);
    let board = top3_text();                                   // "1. Ominis 7  2. Poppy 5  3. …"
    let leader = arena_leader();
    for p in arena_players() {
        ui::hint(&p, "arena-score", text!("Arena"), board.clone(), false).ok();
        if let Some(l) = &leader {
            ui::beacon_set(&p, Beacon::follow(l, text!("Leader: {}", l.entity().name()))).ok();
        }
    }
}
```

---

## 14. Client side

**Clients never run server plugin code.** Everything a plugin changes reaches clients as **data**
over the protocol (one `PROTOCOL_ID` bump):

| Message (server → client) | When | Contents |
|---|---|---|
| `PropertySync { rev, full, entries }` | full at join, deltas on change | every `replicated` + `predicted` property (`u32` key id → value), plus key-name table at join |
| `ZoneSync` | join + on change, by room | zone shapes + flags, so prediction honours `broom=deny` etc. and the client can draw banners on enter |
| `ContentSync` | join + on change | custom items, spells (base visuals + numbers), recipes, vendor lines, NPC defs, plugin `lang/*.toml` strings |
| `FeatureSync` | join + on change | enabled feature flags (`curfew`, `house_cup`, `chat.global`, `pvp`…) so client UI hides what the server turned off |
| `PluginUi` (open / patch / close / toast / notify / hint / banner / beacon / confirm) | as sent | §13 |
| `ChatLine`, `ChatCompletions` | as sent | §9.3 |

Client → server: `UiEvent`, `ChatSend`, `ChatComplete`.

The client reads properties through the same generated types, from a `ServerProps` resource. For
example, the HUD's mana bar max is `ServerProps::get::<CombatTuning>().max_mana`, not a `const`.
Today `shared::combat` constants are compiled into both binaries. They become property-backed
resources that the client fills from `PropertySync`, defaulting to the same values when connected
to an older server. Predicted properties are applied **before** the player's body is placed (`spawn_joins`
sends `PropertySync` ahead of the first replicated frame) and are boot-locked (§12.4).

**Client mods are out of scope** for now. That covers custom client UI code, shaders, models, and
local scripts that change what the client renders or sends. The only client-side extension point
is the server-driven UI and data above. This keeps the client self-contained (no downloaded code
or assets, consistent with the release rules) and keeps anti-cheat simple.

---

## 15. Custom content hooks (items, spells, recipes, NPCs, vendors)

Plugins add content **built from HL's existing assets**. Every definition names a **base** the
client already knows how to draw from the player's install, and the plugin supplies only numbers,
names and rules. No mesh, texture or audio bytes ever cross the wire. All registration happens in
`on-load` and reaches clients through `ContentSync` (§14).

| Content | Defined by | Base (from the install) | What changes in the core |
|---|---|---|---|
| **Item** | `content.register-item` | `base-item`: an HL `ItemDefinition` / `GearItems` id. Icon, mesh and appearance come from it. | The `GearCatalog` / item tables gain a plugin layer, ids `"<plugin>:<id>"`. Prices, sellability and gear stats come from the def. `use-effect` names a built-in effect (`heal`, `buff-offence`, `invisibility`, …) or `plugin`, which fires `inventory.use` for the plugin to handle. |
| **Spell** | `content.register-spell` | `base`: a built-in spell, which supplies the VFX, sound, cast animation and delivery shape | `shared::combat::Spell` (a `u8` enum) becomes a **spell registry**: `u16` ids, with the built-ins keeping 1–18. `Cooldowns.spell_ready` and the loadout become id-keyed maps. The client draws a custom spell with its base's visuals, tinted (`tint` field). **This is a protocol change and lands post-release (§21).** |
| **Recipe** | `content.register-recipe` | Station kind (HL brewing station / potting table), plus HL items as inputs and outputs | `gathering`'s `CraftCatalog` gains a plugin layer |
| **NPC** | `entities.spawn-npc(npc-def)` | `base-character`: an HL `CharacterID`, whose look comes from `/Game/Data/CC/...` exactly as `population::load_named_looks` does today. Or an `Appearance` string. | Joins the NPC runtime like a scheduled character, and is driven by `npc.go-to` / assignments |
| **Vendor** | `content.register-vendor` | An NPC id (HL vendor or plugin NPC) with item lines | `inventory`'s vendor table gains a plugin layer; the `vendor.*` events still fire |
| **Creature variant** | `entities.spawn-creature(enemy-id, level)` plus `creature.spawn` mutations | An HL `EnemyDefinition` row (with art on the client roster) | Plugins can override stats via properties `enemy.<id>.*` |
| **Zone** | `zones.define` | HL location volumes, regions, or shapes | §7.8 |

Custom content uses the plugin's namespace, so two plugins can't collide. If a plugin is removed,
players' items from it stay in the inventory as **unknown items**: they keep their id and count,
show the base's icon, and are flagged "from a removed plugin". They come back to life if the plugin
returns. Nothing is ever deleted silently.

---

## 16. What a plugin may NOT do (the sandbox boundary)

**Enforced by construction** (nothing is linked, so there is nothing to call):

- **No networking.** `wasi:sockets` and `wasi:http` are not linked. A plugin can't open sockets,
  make HTTP requests or reach other hosts. A future `http` capability, if ever added, would be
  owner-granted and outbound-only through a host proxy (post-1.0 discussion).
- **No filesystem** outside `plugins/<id>/data/`, which is the only preopen and has a quota. Not
  the install, the server's DB, other plugins' folders, the cache, or `server.toml`.
- **No process, environment, threads or FFI.** No `wasi:cli/environment` values, no spawning, no
  native libraries. Wasm can't load native code.
- **No raw ECS access.** Only the typed API. There is no generic "get component by name".
- **No raw store access.** Only the plugin's KV, data containers and `p_<id>_*` tables, via the
  authorizer. Core tables are unreachable.
- **No secrets or private data.** Not exposed through any API: passwords, hashes, session or
  refresh tokens, connect tokens, netcode keys, the TLS key, account usernames, recovery codes,
  IP addresses or emails. Players appear as handles, character ids, character names and an
  **opaque account id** (HMAC of the account id under a per-server key), so a plugin can link a
  player's alts without learning who they are.
- **No asset bytes.** Plugins get `gamedb` read-only SQL over the game data tables. They do not get
  the pak provider, textures, meshes or audio.
- **No client code.** Nothing a plugin sends is executed on a client (§14). UI is data rendered by
  HL widgets under client-side limits (§13.4).

**Enforced by the host at runtime:**

- Writes outside granted capabilities → `error::denied`.
- Writes through the API respect core invariants:
  - inventory changes are audited transactions;
  - teleports go through `transit` (TpHold / Transit; the server agent's requirement);
  - NPC movement goes through the NPC runtime (goals, never raw positions);
  - predicted properties can't change at runtime (§12.4).
- Rate, size and node limits on UI, chat, commands, timers, storage and spawns.
- CPU (epoch deadlines + tick budgets), memory (StoreLimits), stack (`max_wasm_stack`), and trap
  strikes → disable.

**Not prevented (by design; it's the owner's server):** a plugin with granted capabilities can make
bad gameplay decisions, like giving everyone 1M gold. Capabilities are the owner's consent, and the
audit log names the plugin on every inventory/gold change.

---

## 17. Performance and Bevy ECS integration

### 17.1 Where plugin code runs in the schedule

The server runs `MinimalPlugins` at 120 Hz with a 60 Hz `FixedUpdate` (physics, movement, combat,
AI). Plugin code runs **on the main thread** at fixed points:

```
First ─ lightyear receive
PreUpdate ─ message handlers
FixedUpdate (60 Hz)        movement, combat_tick, enemy AI          ← no plugin calls
FixedPostUpdate            physics → record_history → step_projectiles (PROPOSE hits)
                           → [PluginSet::FixedGate]  entity.damage / entity.ko batched gates   (exclusive)
                           → apply_hits (resolve_hit body: vitals, CC, KO)
                           → [PluginSet::FixedApply] effects queued by those handlers
FixedLast                  write_netloco, log_mode_changes (→ queue player.mode-change)
Update
  [PluginSet::Lifecycle]   reload swaps, enable/disable, async results              (exclusive)
  core systems             receive_hello (pre-login gate) · spawn_joins (join gate) · receive_casts
                           (cast gate, batched) · floo/dungeon/vendor/interact/chat handlers
                           (single gates through the PluginGate system param) · population ·
                           school · inventory …                                        (queue notify)
  [PluginSet::Dispatch]    batched notify events, timers, scheduler, zone enter/leave (exclusive)
  [PluginSet::Apply]       queued effects: spawns, despawns, teleports (transit::begin), UI sends,
                           property changes, NPC assignments                          (exclusive)
PostUpdate ─ netstate NetState build, replication send
```

- **Gates inside core systems** use a `PluginGate` system param (`ResMut<PluginHost>` +
  `Res<WorldView>`). A gate call is synchronous, so a cancelled buy never happens and a modified
  price is the one charged in the same frame. Systems that take `PluginGate` serialise with each
  other. That is acceptable, because plugin time is budgeted (§17.5) and these systems are
  low-rate.
- **Notify, timers and effects** run in exclusive systems with `&mut World` at the three
  `PluginSet` points. This order is fixed, so dispatch is deterministic (§5.2).

### 17.2 The combat refactor (propose → gate → apply)

Today damage is computed **and** applied inline, at three points in three schedules:

- cones and takedowns in `combat_tick` (FixedUpdate, before physics);
- bolts and Confringo blasts in `step_projectiles` (FixedPostUpdate);
- creature melee in `apply_melee` (Update).

The server agent (v5) pointed out that one deferred apply point would shift knockback by a physics
step, and would change outcomes when two hits land on one body in a tick. So **each producer
splits in place**, with the same three steps chained where it runs today. `combat::HitGate` is
configured in all three schedules, and the plugin host adds its gate system to each. The agreed
types, all in `server::combat`:

- `PendingHit { victim, attacker, cause: HitCause, spell, base, amount, effect, blocked, cancelled }`
- `HitCause { Spell, Combo, Finisher, Melee, Explosion, Takedown, Reflect }`
- `PendingHits` (a Resource, drained by each apply)
- `HitGate` (a SystemSet)

Apply re-evaluates live state in proposal order (block/shield, combo, KO, "target already KO'd →
drop"), and KO is decided after the gate. One documented difference remains: a second bolt in the
same tick picks its target before the first bolt's damage is applied. The steps:

1. **Propose.** Collision and lag-compensated sweeps stay exactly as they are. Each hit pushes a
   `PendingHit` into `PendingHits`.
2. **Gate** (`combat::HitGate`, in that producer's schedule). Two steps:
   - **Native fast path, no wasm:** zone flags `pvp=deny` / `damage=deny` at the victim's or
     attacker's position cancel at once (a safezone costs nothing per hit).
   - Then, only if some plugin subscribed to `entity.damage`: one batched call per subscriber per
     tick (§5.3), in priority order. Then the same for `entity.ko` on the hits that would knock out.
3. **Apply.** Today's `resolve_hit` body runs with the gated amount and effect: vitals, CC, KO,
   `SpellFx`, `LastAttacker`, combo bookkeeping.

With an empty gate, every per-hit number and effect is identical. v5 adds a test comparing the old
and new paths over every spell × flag × state combination, plus a headless lagged duel.
`combat.rs` belongs to v5, who does this split (ETA 2026-10-07, after the jog-rollback fix). It is
the one invasive core change the release needs. Until it lands, the host doesn't fire
`entity.damage`.

**As built (gameplay v6, 2026-10-07).**

- **Sets.** `combat::HitPropose → HitGate → HitApply` is chained in Update, FixedUpdate and
  FixedPostUpdate. In FixedPostUpdate the chain runs after `PhysicsSystems::Last`.
- **Producers.** There are no hits in FixedUpdate: cones and takedowns resolve in `receive_casts`
  in Update.
  - Update: `receive_casts` (cones, takedowns) and `propose_melee`.
  - FixedPostUpdate: `step_projectiles` (bolts, then the Confringo blast around them).
- **Apply.** One system, `apply_hits`, runs in both schedules.
- **Fields.** `PendingHit` carries the plugin-visible fields: victim/attacker entity, `PlayerId`,
  `is_player`, position at propose time, cause, spell, `base`, `amount`, `effect`, `blocked` and
  `cancelled`.
  - `amount` and `effect` are the numbers apply would use on the state the hit was proposed
    against (`hit_numbers`).
  - Apply uses the gate's `amount`/`effect` only when they differ from the proposed ones. So an
    empty gate gives the pre-split numbers. The test `combat::tests::proposal_matches_ungated_apply`
    checks this over every spell × finisher/reflect flag × target state × block × gear.
- **Not damage.** These resolve in the producer and are never proposed: perfect blocks (the
  reflect), perfect dodges, wall impacts, fizzles and interrupts.
- **Cancelling.** A cancelled hit applies nothing: no hp, CC, combo spend, shield break or meter.
  A cancelled bolt is still spent, and clients see an `Impact` puff where it struck.
- **Same-tick difference** (the documented one): a second hit in the same tick picks its target,
  and a perfect block is judged, before the first hit applies. Apply drops a hit whose target an
  earlier hit already knocked out.
- **KO signal.** `combat::KnockedOut { victim, victim_id, killer, killer_id, pos }` (a Message) is
  written on the knock-out edge in `combat_tick`, for any source. `killer` is set when a combat
  hit did it.
- **World hits (gameplay v7, 2026-10-07).** `worldfx` object blasts, `inventory` thrown potions
  (`ThrowStun`) and `/ko` push into `combat::WorldHits` from any system, through
  `WorldHits::push`. `collect_world_hits` moves them into `PendingHits` in the next `HitPropose`
  (Update or FixedPostUpdate), so they are gated and applied like any other hit. They land at
  most a frame later than they used to.
  - WIT causes are frozen, so these reuse existing ones:
    - thrown potions are `explosion`, with the thrower as attacker, so `pvp=deny` cancels them
      against players;
    - object blasts are `explosion` with no attacker, so `pvp=deny` doesn't stop them;
    - `/ko` is `takedown` with no attacker, and `amount` is the body's hp.
  - `spell` is `None` for all three.
  - Ungated, they apply the pre-v7 numbers. Test: `combat::tests::world_hits_are_gated_and_apply_like_before`.
  - Thunderbrew and plant-turret strikes on creatures (`gathering::strike`) use
    `WorldHits::push_strike`: cause `spell`, the drinker or thrower as attacker, and the
    strike's `spell` (Thunderbrew: Stupefy; plants: Diffindo for Tentacula, otherwise Basic Cast). Their strikes on players already went
    through `propose_melee`.
  - Nothing writes hit damage to `Vitals` outside `apply_hits` any more.

### 17.3 What a handler sees, and when its writes land

- **Reads.** Event payloads carry the live values that matter (damage amount, position, hp
  before). Other reads during a handler go to the **`WorldView`**, a per-frame snapshot of every
  player, NPC and creature: position, world, region, zones, vitals, combat state, names, house,
  year and level. It is refreshed at `First` and again before `FixedGate`, so it is never more than
  one frame old (≤ 8 ms). The snapshot keeps plugin reads cheap (no query per call) and safe (no
  world borrow inside a gate).
- **Writes** go into a per-call effect list:
  - **Component-state writes** (`set-health`, `apply-effect`, `set-target`) apply at the end of the
    current dispatch phase (`FixedApply` for gates in the fixed loop, `Apply` in Update), in plugin
    order and then call order.
  - **Structural writes** (spawn, despawn, teleport, UI, assignments) always apply at `Apply`.
  - A trapping call's effect list is discarded (§3.4).
- **Event outcomes** (cancel / modify) apply immediately; they are the gate's return value.

### 17.4 Determinism and client prediction

The server isn't lockstep. "Deterministic" here means fixed ordering (§5.2) and no
plugin-introduced nondeterminism beyond what the plugin itself does (its own `wasi:random`). The
prediction contract is what matters:

1. The client predicts **its own body's movement** (shared `MovementPlugin`) from inputs plus the
   replicated `CombatState`, `Flight` and `Transit`. Plugins never write `Position`, `Rotation` or
   `LinearVelocity` of a player.
2. **Teleports** go through `transit::begin` (TpHold / Transit, echoed by `echo_active` /
   `echo_release`). The client then covers the screen, pins its predicted body at the same spot and
   answers `TransitReady`, so there is no rollback storm (the server agent's rule).
3. **CC from plugins** (`apply-effect`) writes the same `CombatState` deadlines combat already
   writes, so the client sees it with the same latency as a spell's stun. No new rollback class.
4. **Predicted properties** are boot-locked in v1 (§12.4).
5. **Restrictions on predicted actions** (broom / mount / cast in a zone) are **zone flags**, and
   the client predicts them from `ZoneSync`. Plugins don't cancel predicted actions after the fact.
6. **NPC bodies** are server-only and interpolated on clients. NPC plugins issue **goals** and
   **assignments**, and the NPC runtime moves the bodies through the existing `NetLoco` /
   `NetState` path. Replication is automatic (server agent).

### 17.5 Budgets and hot paths

**Load estimate, 100 players in one area, worst case**

| Event | Raw rate | Plugin calls per subscriber |
|---|---|---|
| `combat.cast` | ≤ 6/s per player (`MAX_CASTS_PER_SEC`) = 600/s | one batch per frame in Update (120 Hz) |
| `entity.damage` | ≤ ~600/s | one batch per fixed tick (60 Hz), only when the tick had hits |
| `player.move` (sampled) | 400/s | one batch per frame |
| `world.minute` | 1 per game minute (2 s at scale 0.5) | 1 call |
| join, chat, buy, interact, Floo | < 10/s | single calls |

At 40 ns per call (§3.6), crossing the boundary is free. The cost is the guest's own work, so it is
budgeted:

| Property | Default | Meaning |
|---|---|---|
| `plugins.tick_budget_us` | 300 | Per plugin: average plugin-thread time per 60 Hz tick over a 1 s window. The manifest may request up to `plugins.max_tick_budget_us` (2000). |
| `plugins.total_budget_us` | 4000 | All plugins together per tick (24 % of a 16.7 ms tick) |
| `plugins.call_deadline_ms` | 5 | Hard per-call epoch deadline. A call past it traps (§3.4). |
| `plugins.gate_timeout_policy` | `pass` | What a gate that trapped or timed out means. `pass` keeps the game moving. A subscription may request `cancel` for "fail closed" rules: a safezone that must never leak damage uses the native zone flag, which can't time out. |

**Over budget:** after 5 s over budget, a log line plus a `/plugins` warning. After 10 s at 3× the
budget, its sampled events (`player.move`) are coalesced (latest per player only), then its notify
batches are capped. After 30 s, it is disabled with a notice to admins. **Gates are never skipped
silently.** A skipped gate is an outcome (`gate_timeout_policy`), and it is counted.

**Fast paths that keep plugins out of the hot loop:**

- Host-side filters on subscriptions (§5.1).
- Native zone flags (§7.8).
- Properties read as plain `Res<…>`.
- `WorldView` snapshot reads.
- Batched gates and notifies.

`perf.rs`'s `net-in / sim / post` buckets gain a `plugins` bucket, and `/plugin timings` breaks it
down per handler.

### 17.6 Threads

v1 is **single-threaded** (main thread) for all plugin calls. Async tasks (§10) run on worker
threads in separate instances. A later step can run the notify batches of **different plugins in
parallel** on Bevy's `ComputeTaskPool`. Each plugin has its own `Store`, notify handlers only queue
effects, and the effects still apply in plugin order. This is deferred until profiling shows a
need.

---

## 18. First-party plugins: inventory, classification, migration

**Rule:** first-party gameplay plugins use **only the public `openhl:plugin` API**. If one needs
something, the API grows, so community plugins get the same power. No `#[cfg(first_party)]`, no
private capabilities, no host functions reserved for our ids.

### 18.1 Server systems today → core or default plugin

| Module (`crates/server/src`) | What it does | Classification | Plugin (when) |
|---|---|---|---|
| `main.rs` | net lifecycle, rooms, join/spawn, console | **Core** (console → command registry) | — |
| `auth/`, `store/`, `persist.rs` | accounts, store, saves, backups | **Core** | — |
| `netstate.rs`, `netdiag.rs`, `perf.rs`, `objcache.rs` | bandwidth, relevance, diagnostics | **Core** (`NetStateTuning` → properties) | — |
| `transit.rs` | one travel state machine | **Core** (`player.teleport` façade) | — |
| `clock.rs`, `seasons.rs` | game clock, calendar, collision season | **Core services** (time/season API + events) | — |
| `weather.rs` | weather director | **Core service**; rotation weights = properties; plugins can force | — |
| `nav.rs` | grid A* | **Core** (`world.path` API) | — |
| `population.rs` | NPC roster, schedule resolution, virtual walks, embodiment, steering, crowds | **Split.** The NPC **runtime** (roster and looks from the install, virtual walk, embody/disembody, nav, steering, stations, crowd bodies, rooms) stays core. The **scheduling decision** (who should be where, doing what, now) becomes a plugin. | `openhl-schedules` (**release, pilot**) |
| `stations.rs`, `seats.rs` | HL stations, classroom seats | **Core** (NPC runtime) | — |
| `voices.rs` | NPC chatter (parked, off) | Future plugin | `openhl-npc-chatter` (only when the owner reopens it) |
| `ambient.rs`, `doors.rs`, `locks.rs`, `spelldoors.rs`, `utility.rs`, `worldfx.rs`, `swim.rs` | world state tied to collision | **Core world simulation**; rules → properties, interactions → events | — |
| `collectibles.rs` | per-player claims, shared trials | **Core ledger + events** | later, low priority |
| `combat.rs`, `loadout.rs` | mechanics: projectiles, lag comp, CC, Protego, dodge, KO/respawn | **Core mechanics**; numbers → properties; policy → gates/events | PvP policy → `openhl-pvp-rules` (**release, sample**) |
| `inventory.rs` | bag, equip, use, vendors, prices, loot grants | **Split.** Ledger, equip, use stay core (audited). Vendors, catalogs and pricing become a plugin. | `openhl-economy` (post-release #3) |
| `gathering.rs`, `beasts.rs` | brewing/potting jobs, nodes, captures | **Core** timers/ledger; recipes and rules → content/properties | `openhl-crafting` (later) |
| `enemies.rs`, `wildlife.rs`, `train.rs`, `worldevents.rs` | AI agents at 10 Hz, ambient world | **Core execution** (hot loops); spawn policy → events/properties | `openhl-encounters` (later: spawn tables, respawn, loot rolls) |
| `dungeons.rs` | separate worlds, physics layers | **Core** | — |
| `dungeon_world.rs`, `dungeon_puzzles.rs` | puzzle gating (collision), chests, contested PvP drop | **Split.** Gating stays core. Contested PvP rules move into `openhl-pvp-rules`; loot becomes a plugin. | `openhl-dungeon-loot` (post #4) |
| `dungeon_loot.rs` | loot bands | Plugin (its JSON → plugin config) | `openhl-dungeon-loot` (post #4) |
| `floo.rs` | discovery, travel, powder cost | **Split.** Travel stays core (transit). Discovery and economy rules become a plugin. | `openhl-floo` (later) |
| `school/bells.rs` | bells, announcements | Plugin | `openhl-school` part 1 (post #1) |
| `school/house.rs`, `school/xp.rs` | house points, Cup, combat XP | Plugin (provides `progression@1`) | `openhl-progression` (post #2) |
| `school/curfew.rs`, `school/hogsmeade.rs` | curfew AI rules, ladder, village permission | Plugin (exercises `npc.set-override`, `world.line-of-sight-batch`) | `openhl-curfew` (post #5) |
| `school/lessons.rs`, `school/exams.rs`, `school/data.rs`, `school/mod.rs` | timetable sessions, activities, exams, gating | Plugin | `openhl-school` part 2 (post #6) |
| `voice.rs` | voice relay | **Core** (moderation via commands) | — |
| chat (new) | transport | **Core** | `openhl-chat` sample (formatting, channels) later |

The resulting core is networking, physics/movement, persistence, world streaming, auth, transit,
the NPC/AI runtimes, combat mechanics, the inventory ledger, and the world simulation tied to
collision. Gameplay **decisions** (schedules, rules, rewards, prices, progressions, punishments)
live in plugins.

### 18.2 Migration order

| Step | What | Why this order |
|---|---|---|
| **R** (release) | Host, registry (**every** tunable, including systems not yet migrated), docs generator, `openhl-schedules`, `openhl-pvp-rules` | The registry delivers "everything has its properties in a doc" right away, whatever still runs natively. The two plugins prove the read path (NPCs) and the gate path (combat). |
| 1 | `openhl-school` part 1: bells and announcements | Pure events → UI; low risk; moves `SchoolEvent` onto plugin UI |
| 2 | `openhl-progression`: XP and house points, `progression@1` | Proves the "services in disguise" façade |
| 3 | `openhl-economy`: vendors and prices; shop on `item-grid` | Proves gameplay UI on the plugin API |
| 4 | `openhl-dungeon-loot` + contested PvP in `openhl-pvp-rules` | Loot tables as plugin config |
| 5 | `openhl-curfew` | Proves the NPC override API + batched LOS |
| 6 | `openhl-school` part 2: lessons and exams | Biggest; last |
| 7 | `openhl-floo`, `openhl-crafting`, `openhl-encounters` | Rules-only splits |

Each step:

- keeps the native path behind `<area>.native = true|false` (a property) for one release, so the
  owner can flip back without a rebuild;
- runs an offline **parity test** of native vs plugin over recorded inputs (never on the live
  server);
- then deletes the native path.

### 18.3 Pilot: `openhl-schedules` (NPC scheduling as a plugin)

**What moves.** The decision logic of `population.rs`:

- `Population::load` timetable reading (`CharacterDefinition`, `Registry`, `ActivityDefinition`,
  `ActivityTypes`, `Schedule_Overland`, `Locations` lookup);
- `Population::resolve` (students' week: classes by Year, meals at the house table, clubs and
  excursions, common room in the evening, free-time spots, bed 21:30–07:00; everyone else by
  `Priority` and narrowest window; `GoToBed` → asleep);
- `prefer_desk` intent.

It all moves into `plugins/openhl-schedules`, which reads the game DB through `gamedb.query`
(read-only, server-side; still "content from the player's install").

**What stays core** (the NPC runtime): the roster entities and HL looks (asset reads), virtual
walks, embodiment within `npc.embody_m`, nav, steering, station and seat claims, crowds (the
`SeatFillerSchedule` bodies; their *rows* may move to the plugin in v2), rooms and `NetState`.

**Interface** (new in `entities` / `npc`):

```wit
record assignment {
  character-id: string,
  location: option<string>,       // HL LocationID; none = asleep / absent
  activity: string,               // label shown in Npc::activity ("Charms (Year 3)")
  station-pref: option<string>,   // e.g. "desk" for professors (prefer_desk)
  spot-seed: u32,                 // which spot inside the location volume (stable per character)
}
assign: func(batch: list<assignment>) -> result<u32, error>;   // perm: npc.control; returns # changed
```

**Flow.**

1. `on-load`: an async task builds the timetable index from `gamedb`.
2. `on-enable`: subscribe to `world.minute` and `world.time-set`.
3. On each event: compute everyone's assignment for `(day, hhmm)` and send **only the changes**
   with `assign`.
4. The core's new `apply_assignments` system does exactly what `resolve` does after
   `pop.resolve(...)` today:
   - release places;
   - start the virtual walk, or call `brain.go(...)` for an embodied body;
   - set `Npc::activity`;
   - log the change.

**Precedence.** `ScheduleOverrides` (curfew patrols, written by `school::curfew` today and later by
`openhl-curfew` through `npc.set-override`) beat plugin assignments, exactly as overrides beat the
timetable now.

**Owner overrides.** `plugins/openhl-schedules/schedules.toml` can replace or add per-character
rows (`[[override]] character = "ProfessorWeasley" weekday = "Mon" from = "0900" to = "1100"
location = "HOG_Class_Transfiguration" activity = "Office hours"`), disable crowds per location,
and shift bedtimes. Plugin properties: `plugin.openhl-schedules.bedtime`, `.wake`,
`.club_share`, `.free_time_spots`, ….

**Safety net.** `npc.native_scheduler = true` keeps today's `resolve` running for the release week
(A/B with no rebuild). If the plugin is absent or disabled, the core keeps everyone's last
assignment, so the castle doesn't empty.

**Parity test (offline, headless, local DB).** For every minute of a game week (7 × 1440) and every
character, the plugin's assignment must equal native `Population::resolve`. Run as a `cargo test`
in `plugin-host` that loads the built `.wasm` against the local game DB copy. Never on the live
server.

**Cost.** One call per game minute (every 2 real seconds at scale 0.5). Resolving ~450 characters
takes well under 1 ms. That is far below budget.

### 18.4 Sample: `openhl-pvp-rules` (safezones; Azkaban later)

PvP stays **unrestricted** (owner decision, 2026-10-06), and the plugin ships with **safezones
disabled**. It provides the tools to restrict PvP later. The owner's plan is sanctuaries in the
castle, Hogsmeade, the hamlets and ±30 m around every Floo flame, with Azkaban as the punishment.

- **Config / properties:**
  - `pvp.default = "allow"`;
  - `plugin.openhl-pvp-rules.safezones_enabled = false` (the default). `config.toml` carries two
    **commented** example sets: the owner's planned sanctuaries (castle `hw_*`/`hwi_*` regions,
    Hogsmeade `hm_*`, the hamlets, a 30 m sphere around each Floo flame) and the Hospital Wing +
    four common rooms as HL location volumes;
  - `.banner = true`;
  - `.combat_tag_secs = 15` (recorded only in v1; used by Azkaban/logging rules later).
- **Zones** are defined with `pvp=deny` and `show-banner`, so most protection costs **zero wasm
  calls** (§17.2 native fast path), and the client sees the HL zone banner "Safe zone" on enter.
- **Events:**
  - `entity.damage` (batched, `players_only`) for rules beyond zones, e.g. `/duel` consent: a
    duel lets two players fight inside a safezone (`uncancel` at HIGH);
  - `player.zone-enter` / `leave` → hint plates;
  - `entity.ko` (MONITOR) → combat tag and arena scoreboard (§13.8);
  - `player.quit` while tagged → logged for the future Azkaban rule.
- **Commands:** `/safezone add <id> <radius>` (at your feet), `/safezone hl <LocationID>`,
  `/safezone list|remove`, `/duel <player>`, `/pvp status`. Permission `pvp-rules.admin` for
  zones.
- **Storage:** safezones and duel stats in KV, kills in player data containers.
- **Later (same plugin):** Azkaban (a jail zone with `entry=deny` / `cast=deny`, sentence timers,
  transit teleport in and out), bounties, wanted levels, dungeon Contested rules (moved from
  `dungeon_world`). The transit half exists since 2026-10-21 (stream W): the server's
  built-in `openhl.jail` service (`call-service("openhl.jail", "send", {"player": id,
  "minutes": m})`, `release`, `status`; needs `player.teleport`; behind `jail.enabled`) takes a
  player into Azkaban and out again server-side (docs/design/dungeons.md "Azkaban as a jail").
  The policy part (when to jail, persisting sentences across logouts) stays the plugin's.

This is the "perfect first use case": it exercises zones, native flags, a batched gate,
cancellation and un-cancellation, priorities, commands, permissions, storage and UI.

---

## 19. Packaging, SDK, distribution

### 19.1 Folder layout (server side)

```
openhl-server/                       (the release bundle)
  openhl-server.exe
  server.toml                        (generated on first run, documented; [properties], [plugins.*])
  plugins/
    openhl-schedules/
      plugin.toml
      plugin.wasm                    (a WASI-p2 component)
      config.toml                    (written from declared defaults on first run)
      schedules.toml                 (plugin-specific data)
      lang/en.toml
      data/                          (the plugin's private files; preopened, quota)
      README.md  LICENSE
    openhl-pvp-rules/ …
    .cache/                          (compiled .cwasm, host-managed; safe to delete)
```

**`.ohlp` packages** (implemented: `plugin_host::package`). A package is one file,
`<id>-<version>.ohlp`: a zip of the plugin folder, with `plugin.toml` at its root plus the entry
wasm, `config.default.toml`, `lang/*`, `README.md` and `LICENSE*`. It never holds the owner's
`config.toml` or `data/`.
- **Install:** drop the file into `plugins/`.
- **Unpacking:** the server unpacks it once per content hash into
  `<state>/.packages/<id>-<hash>/` and loads it from there like a folder.
- **Safety:** paths must be relative (no `..`, drive letters or absolute paths), with at most 512
  files and 64 MiB unpacked. A folder and a package with the same id are a duplicate, and the
  folder wins.
- **Reload:** `/plugin reload` re-discovers both forms, so a replaced `.ohlp` takes effect.
- **Packing:** `openhl-server plugin pack <folder> [--out <dir>]`, or the template's
  `dist.ps1` / `dist.sh`.

### 19.2 API versioning (semver)

- The WIT package is versioned `openhl:plugin@MAJOR.MINOR.PATCH`. A manifest's `api = "0.1"`
  means "built against 0.1.x".
- **Pre-1.0 (now → after the release settles):** a minor bump may break. The host supports the
  **current and previous minor** (two bindgen'd worlds side by side, the older adapted to the
  newer), and refuses older ones with a clear message.
- **0.1 is frozen** (2026-10-07, after plugin-2 passed): `crates/plugin-api/wit/plugin.wit` at
  26 event kinds. Its types don't change again; new events wait for the 0.2 batch.
- **From 1.0:** additive changes only within a major. Additive means new interfaces and new
  functions; a new event kind arrives in a new interface (`events-v2`), because enum and variant
  cases are closed (a new case changes the type every guest imports). WIT records and variants are structural and can't gain fields, so a changed
  payload means a **new event kind or interface** (`entity-damage-v2`), with the old one still
  delivered. A new major is supported alongside the previous major for at least 6 months.
- An event kind is only delivered to a guest that subscribed to it.
- `plugin.wasm` must target WASI preview 2 (`wasm32-wasip2`). WASI p3/async support will be a
  future minor.

### 19.3 SDK: `openhl-plugin-sdk` (Rust first)

```toml
[dependencies]
openhl-plugin-sdk = "0.1"
```

```rust
use openhl_plugin_sdk::prelude::*;

#[derive(Config, Default)]               // → declared props under plugin.<id>.*, with docs
struct Cfg {
    /// Galleons a player gets for their first join of the day.
    #[prop(min = 0, max = 1000)]
    daily_gift: u32,
}

#[openhl_plugin]
struct Hello { cfg: Cfg }

impl Plugin for Hello {
    fn on_enable(&mut self, ctx: &mut Ctx) -> Result<()> {
        ctx.command("hello", "Say hello", |s, _args| Ok(format!("Hello, {}!", s.name())))?;
        Ok(())
    }
}

#[on(PlayerJoin, priority = Normal)]
fn welcome(p: &mut Hello, e: &mut PlayerJoin) -> Outcome {
    if e.first_join_today() {
        e.player.inventory().add_gold(p.cfg.daily_gift as i64, "daily gift").ok();
        ui::toast(Target::player(&e.player), text!("Welcome back, {}!", e.player.entity().name())).ok();
    }
    Outcome::Pass
}
```

What the SDK contains:

- `wit-bindgen` bindings, plus typed wrappers over the three delivery shapes (§7.3);
- `#[on(Event, priority, ignore_cancelled, filters…)]` and `#[openhl_plugin]` macros;
- `#[derive(Config)]` → schema declaration + serde;
- `text!`, typed UI builders, PDC helpers (`incr`, typed keys);
- service client helpers;
- an idempotency-key helper;
- `openhl-plugin-test`: a test harness that runs the built `.wasm` in an in-process mock host with
  a fake world, for `cargo test` without a server.

Building:

```
rustup target add wasm32-wasip2      (author's machine only; server owners need nothing)
cargo build --release --target wasm32-wasip2
→ target/wasm32-wasip2/release/<name>.wasm   (rustc emits a component directly)
```

`cargo openhl-plugin package` (an xtask in the template) assembles `dist/<id>/` from
`plugin.toml`, the wasm, `config.toml` defaults, `lang/` and README/LICENSE.

**Other languages** use the same WIT (`crates/plugin-api/wit`, also published as a tarball):

- **C/C++:** `wit-bindgen c` + wasi-sdk.
- **Go:** TinyGo `wasip2` + `wit-bindgen-go`.
- **C#:** `componentize-dotnet` (NativeAOT-LLVM).
- **JavaScript / TypeScript:** `jco componentize`. Works, but the components are large (~8 MB)
  and slower to start.
- **Python:** `componentize-py`. Same size caveat.
- **AssemblyScript:** no mature Component Model toolchain yet. Not supported in v1. It could work
  via a core-module adapter later if there is demand.

We ship one Rust template at release. Go and C# examples come after.

### 19.4 Example plugins (in `plugins/`, built in CI)

| Plugin | Shows |
|---|---|
| `hello-world` | lifecycle, a command, config, a toast |
| `openhl-schedules` | gamedb, async task, `world.minute`, NPC assignments, plugin data file |
| `openhl-pvp-rules` | zones + flags, batched damage gate, cancel/uncancel, priorities, KV, commands/permissions, banner/hint/beacon |
| `example-shop` | `object.interact` cancel, item-grid window, UI events + validation, audited gold/items |
| `example-scoreboard` | `entity.ko` MONITOR, PDC counters, patching a HUD hint |
| `example-greeter-npc` (post-release) | `spawn-npc` from an HL CharacterID, `npc.go-to`, custom vendor |

### 19.5 Template repo (`openhl-plugin-template`, cargo-generate)

Implemented (local, not published) as `templates/openhl-plugin-template/`:
- `cargo-generate.toml` with placeholders `plugin_name` and `sdk_path` (a path dependency until
  the SDK is on crates.io);
- a standalone `Cargo.toml` workspace with the size profile;
- `.cargo/config.toml` (wasm32-wasip2), `plugin.toml`, `config.default.toml` and `src/lib.rs`
  (a join toast plus a command);
- `dist.ps1` / `dist.sh` to build and package `dist/<id>-<version>.ohlp`;
- a CI workflow, `README.md` and `.gitignore`.

Not done yet: the test harness and `lang/`. The release export allowlist doesn't include
`templates/` yet.

```
openhl-plugin-template/
  Cargo.toml                # cdylib, openhl-plugin-sdk, [profile.release] opt-level="s", lto, strip
  .cargo/config.toml        # build.target = "wasm32-wasip2"
  plugin.toml               # manifest with placeholders
  src/lib.rs                # hello-world
  config.toml               # optional defaults (normally generated from #[derive(Config)])
  lang/en.toml
  tests/smoke.rs            # openhl-plugin-test harness
  xtask/                    # `cargo xtask package` → dist/<id>/
  .github/workflows/build.yml  # build + test + attach dist zip to releases
  README.md                 # how to build, install into plugins/, grant capabilities
  LICENSE                   # author's choice (template default: MIT OR Apache-2.0)
```

---

## 20. Open-source readiness

### 20.1 Licence and headers

- Root `LICENSE`: the full **GNU AGPL-3.0** text. **Decision for the owner:**
  `AGPL-3.0-or-later` (recommended: the FSF upgrade path, and the common choice) or
  `AGPL-3.0-only`.
- An SPDX header on every source file we wrote:
  `// SPDX-License-Identifier: AGPL-3.0-or-later` +
  `// Copyright (C) 2026 OpenHL contributors`.
  A small script (`tools/spdx.py`, run in the release script) adds missing headers and fails CI
  on files without one. Vendored files keep their own headers.
- **Exceptions with permissive licences** (the plugin boundary depends on them):
  - `crates/plugin-api` (the WIT) and `crates/plugin-sdk`: **MIT OR Apache-2.0**. They are
    compiled *into* plugins, so they must not impose AGPL on plugin authors.
  - `openhl-plugin-template`: MIT OR Apache-2.0, or 0BSD.
- `vendor/` (patched `wgpu-core`, `bevy_render`, `bevy_pbr`, `bevy_camera`, `bevy_light`,
  `bevy_post_process`, `oozextract`) keeps upstream MIT/Apache licence files and the "OpenHL
  patch" markers. Add `vendor/README.md` listing each patch.
- `THIRD_PARTY.md` (already present) stays and gains wasmtime / Cranelift (Apache-2.0 WITH
  LLVM-exception).
- **AGPL §13 note for server owners (README):** someone who runs a *modified* core must offer its
  source to their players. Running unmodified core with any plugins does not oblige them to publish
  those plugins (§20.2).

### 20.2 Plugin-boundary statement (goes in `LICENSE-PLUGINS.md` + README)

> OpenHL's server is licensed under the GNU AGPL-3.0. Plugins that interact with the server only
> through the `openhl:plugin` WebAssembly interface (the WIT package in `crates/plugin-api`,
> published under MIT OR Apache-2.0), and that run inside the server's WebAssembly sandbox, are
> **separate and independent works**, not derivative works of the server. Their authors may
> license them under any terms, including proprietary terms. The same applies to the Rust SDK
> (`openhl-plugin-sdk`, MIT OR Apache-2.0), which is compiled into plugins. This statement is an
> additional permission under AGPL-3.0 section 7 granted by the copyright holders of OpenHL. It does
> **not** cover modifications to the server itself, or code copied from it into a plugin, which
> remain under the AGPL-3.0.

Making this an explicit **section 7 additional permission** (like the GCC Runtime Library
Exception) is stronger than an interpretive FAQ. The owner should confirm it, and it needs a
CLA/DCO choice (§20.3) so future contributors' code carries the same permission.

### 20.3 Contributor guide outline (`CONTRIBUTING.md`)

1. What the project is; the **hard rules**:
   - never commit HL files or anything converted or extracted from them (the `.gitignore` list);
   - all content is read from the player's install at runtime;
   - no HL text strings (dialogue lines, item descriptions) or images in the repo.
2. Building: toolchain, `cargo build --release -p client -p server`, static CRT, the
   `wasm32-wasip2` target for plugins, `docs/BUILD-ENV.md`.
3. Repo map: crates, docs/design, docs/properties (generated: never hand-edit), plugins/.
4. Contribution sign-off: **DCO** (`Signed-off-by`), recommended for simplicity, **or a CLA** if
   the owner wants to keep relicensing / dual-licensing options open (owner decision; the §20.2
   permission works with either).
5. Code style: rustfmt, clippy, doc comments on every tunable (they become docs), module docs that
   name their design doc.
6. Tests: unit tests, headless bot runs locally, `props dump --check`, plugin parity tests.
   **Never test against a live server.**
7. Where gameplay changes go: as a plugin if it's a decision/rule; core only for mechanics (§18).
8. Writing plugins: link to the plugin author guide + template.
9. Security: `SECURITY.md` (private disclosure address), sandbox boundary (§16), no secrets in
   issues/logs.
10. Code of conduct (Contributor Covenant), and the trademark notice: not affiliated with or
    endorsed by Warner Bros. Games, Avalanche Software, or the Wizarding World. "Hogwarts Legacy"
    is used only to say which game install the software reads.

### 20.4 Pre-publication scan list (findings from 2026-10-06)

The repo is a git repo with **no commits yet** (`git log`: none; everything untracked). That is
the best case. The public history starts with one reviewed commit, made from an **allowlist
export** (copy `crates/ vendor/ assets/ docs/ lore?/ tools/release/ plugins/ Cargo.* .cargo/
.gitignore README.md THIRD_PARTY.md LICENSE*` to a clean dir), never `git add -A` on the working
tree.

| Category | What to check | Found today | Action |
|---|---|---|---|
| Owner paths | the owner's user name, `<drive>:\Users\<name>`, home-relative project paths | 14 files (docs, the `crates/hlassets/src/iostore.rs` test path, `tools/hlconv/obj/*`) | **Fixed 2026-10-06**: names → "the owner" / "Player", paths → `%LOCALAPPDATA%` / repo-relative, and the iostore test reads only `OPENHL_TEST_UTOC`. `obj/` is denylisted, and `tools/release/export_public.py` re-scans every export |
| Embedded build paths in binaries | `env!("CARGO_MANIFEST_DIR")` fallbacks, panic paths (`docs/release/RELEASE.md`) | Known | Public builds use `--remap-path-prefix` (needs the disk space RELEASE.md mentions) |
| Scratch and logs | untracked work files | `scratch/` (271 MB), `scratchpad/` (294 MB), `A3`, `inspect.rs`, `err.log`, **`crates/client/src/cap64.out`**, `tools/hlconv/bin/**/*.{out,err}` | Not in the export; add `scratch/`, `scratchpad/`, `*.out`, `*.err` to `.gitignore` |
| Secrets | keys, tokens, `.pem`, API keys, wallets, IPs, emails | Pattern scan: no PEM private keys, no `sk-or-`, no `AKIA…`, no EC2 IPs, no owner email. `shared::net::DEV_PRIVATE_KEY` is the **intentional** all-zero dev netcode key (document it as dev-only). TLS identity and HMAC keys are generated at runtime into the DB (`*.db` is ignored). | Run `gitleaks detect` / `trufflehog filesystem` on the **export** before the first push |
| HL assets | `.pak/.utoc/.ucas/.uasset/.bk2/.wem/.bnk/.sqlite/.glb/.ktx2/.dds/.png` from HL | `.gitignore` already blocks the binary formats; `assets/` holds only `.ron` tables | Release-script guard already fails on game-type files; reuse it on the export |
| HL-derived data (review, not auto-fail) | generated tables, dumps, extracted text | `assets/creatures_we.ron` ("GENERATED by `scenerig_probe`" from HL world events: kind names → animset names), `assets/animsets/*.ron` + `creatures.ron` (HL asset **paths** and clip names), `docs/catalog/*.md` (HL level lists), `docs/research/*` (HL table names, row counts, field names), HL numbers in code comments | Asset paths, names, row counts and numeric facts are references, not content; keep them (owner/legal sign-off). **Grep for any copied HL text** (dialogue, item descriptions, subtitles, UI strings) and remove it. Generated `.ron` that can be regenerated from the install could move to runtime generation later. |
| `lore/` | the HP lore guide (markdown/jsonl, `gen_markdown.py`) | 656 KB | It must be our own summary prose: check for verbatim book/game passages. If it can't be guaranteed, keep `lore/` private (it's a dev aid, not needed to build). |
| Agent/tooling references | testqueue, cargo-guard, memory, `.claude/` | Docs mention `%LOCALAPPDATA%\OpenHL\scratch\testqueue` and agent names; no `.claude/` in the repo | Fine as dev notes; strip agent-coordination chatter from docs where it reads oddly |
| Vendored code | licences present | `vendor/*` (MIT/Apache upstream), `tools/hlconv/vendor/` (ignored) | Keep licence files; list patches |
| Personal / commercial | Flash, Pokeworld, wallets, other projects | none found by name scan | Re-check on the export |

---

## 21. One-week plan (2026-10-07 → release ~2026-10-13)

Owners: **plugin agent** (this design) for host/SDK/registry/plugins; the **server agent (v5)** for
the `combat.rs` propose→gate→apply split and reviews in `crates/server`; the **UI agent (v2)** for
the client renderer of plugin UI and the chat box; **polish (v7)** for `population.rs` and `nav.rs`
review. All cargo goes through `cargo-guard.sh`, release builds only, max 2 compiling agents.

| Day | Plugin agent | Others |
|---|---|---|
| **Tue 10-07** | `crates/plugin-api` WIT v0.1 (release subset). `crates/plugin-host`: engine, loader, manifest, capabilities, lifecycle, epoch watchdog, StoreLimits, strikes, `/plugins`. Probe `wasmtime-wasi` under static CRT. `plugins/` workspace + SDK skeleton + `hello-world` builds for wasip2 and loads. | — |
| **Wed 10-08** | Property registry: `props-derive`, layers, `server.toml`, `/prop`, CLI flags → layer 2. Convert `NetStateTuning`, `npc_tuning`, combat consts, `SpellTable`, curfew/school/economy/floo/pvp/xp tunables. `props dump` + `--check`. Commit `docs/properties/`. | Server agent: review conversions in `crates/server`; start the combat split |
| **Thu 10-09** | Event bus (priorities, cancel/uncancel, ignore-cancelled, filters, single + batched notify/gates). Release event subset: player join/pre-login/ready/quit/region/zone/teleport, `world.minute` / `time-set`, `entity.damage` / `ko`, `player.respawn`, `object.interact`, `vendor.*`, `npc.*`, command. Zones service + native flags. Command/permission registry (console moved onto it). Scheduler. KV + data containers (store migration 8). | Server agent: lands propose→gate→apply in `combat.rs`, with the zone-flag fast path |
| **Fri 10-10** | NPC pilot: `gamedb` API, `npc.assign`, `openhl-schedules` plugin, core `apply_assignments`, `npc.native_scheduler` fallback, offline parity test (every minute of a week). `PropertySync` / `ZoneSync` / `PluginUi` protocol + server-side UI router with limits. | UI agent: client renderer for v1 primitives (toast, notify, hint, banner, beacon, confirm, item-grid), Esc/close rules, "server content" mark |
| **Sat 10-11** | `openhl-pvp-rules`: safezones, banners, hints, `/safezone`, `/duel`, KV, scoreboard. Budgets, `/plugin timings`, `perf` plugins bucket. Hot reload (`/plugin reload` + dev watcher). `example-shop`, `example-scoreboard`. | UI agent: chat box if capacity allows (otherwise post-release) |
| **Sun 10-12** | SDK polish, template repo, plugin author guide (`docs/plugins/`), regenerate property docs. Open-source prep: LICENSE, `LICENSE-PLUGINS.md`, SPDX script, `.gitignore` additions, path scrub, scan run on an export, CONTRIBUTING / SECURITY. Release script: bundle `plugins/` + default `server.toml`, run `props dump --check`. | Owner: licence decisions (§22) |
| **Mon 10-13** | Local headless soak (bots, safezone + schedules on; never the live server), fill measured numbers into §17.5, fix, release. | Tester: release pass |

**Cut lines if late** (in this order):

1. drop async tasks (§10);
2. SQL (keep KV and data containers);
3. the hot-reload file watcher (keep `/plugin reload`);
4. `confirm` / `item-grid` UI (keep toast, hint, banner, beacon);
5. `example-shop`.

**Not cuttable:** host, registry + docs, schedules pilot, pvp-rules.

**After the release:**

- the chat box (if not done);
- the migration steps of §18.2, one per week or so;
- UI `list` → `tabs` → `window` / `hud-anchor` → `progress` / `slider` / `toggle` / `tooltip` /
  nameplates;
- the custom spell registry (`u16` spell ids, protocol bump);
- tick-scheduled predicted properties;
- Go and C# examples;
- parallel notify dispatch;
- Azkaban;
- WASI p3 async;
- a `.ohlp` package format.

---

## 22. Owner sign-off and open questions

**Decisions needing sign-off**

1. **Runtime:** wasmtime 49 + Component Model + WIT, Cranelift JIT. Builds and runs under our
   static-CRT config; measured 40 ns per component call. The client doesn't link it.
2. **Core / plugin line:** mechanics stay native (netcode, physics/movement, persistence,
   transit, NPC/AI runtimes, combat mechanics, inventory ledger, collision-bound world state).
   **Decisions** (schedules, rules, rewards, prices, progression, punishments) become plugins. Mixed
   modules split (§18.1).
3. **Bukkit semantics:** priorities LOWEST…MONITOR, ignore-cancelled, cancellable/mutable events,
   ≈95 event kinds (§5.4). Hot events are delivered as **per-tick batches** with the same
   sequential semantics. **Predicted actions (movement, broom/mount) are observe-only and
   restricted through replicated zone flags**, not by cancelling.
4. **Consistency model:** handlers read a ≤1-frame snapshot plus live event fields; writes apply at
   fixed points in the same frame/tick.
5. **Capabilities:** each plugin lists capabilities; the owner grants them in `server.toml`;
   first-party plugins ship pre-granted. Only the public API; no first-party back doors.
6. **Storage:** plugin KV, data containers and SQL live **in the main server DB** (prefixed
   tables + SQLite authorizer), so backups cover them.
7. **Properties:** layers code < `server.toml` < plugins < `[properties.locked]` < console. CLI
   flags kept as shortcuts. `predicted` properties are **boot-locked in v1**. Docs generated and
   CI-checked.
8. **UI v1** = the HL widgets that are already bound (toast, notify, hint, zone banner, beacon,
   confirm, item-grid, one text input). Free windows/tabs/progress/sliders come after the release.
   Plugin UI is always closable, marked "server content", and can't touch system screens.
9. **Release scope:** host + SDK + registry/docs + `openhl-schedules` (pilot, with a native
   fallback for one release) + `openhl-pvp-rules`. The other systems migrate after the release in
   the §18.2 order.
10. **Licensing:**
    - AGPL-3.0-**or-later** vs **-only**;
    - WIT + SDK + template under **MIT OR Apache-2.0**;
    - the plugin boundary as an **AGPL §7 additional permission**;
    - **DCO vs CLA** for contributors.
11. **Default safezones:** Hospital Wing + four common rooms. Add the Great Hall? Hogsmeade shops?
12. **Pre-publication:** first public commit from an allowlist export. `lore/` stays private
    unless verified to be original prose. HL asset paths/names in `.ron` and docs are kept as
    references.

**Open questions**

- **Chat:** the transport is core (§9.3), but the release depends on the UI agent's capacity for a
  chat box. Without it, commands are console-only at launch.
- **Custom spells** need `Spell` → `u16` registry ids (a protocol change). Post-release, or squeeze
  it into the release's protocol bump?
- **Plugin-side text localisation:** ship only `en` in v1?
- **Project name / trademark:** "OpenHL" contains the game's initials; worth a check before
  publishing.
- **Async plugin instances** double a plugin's memory while running. Keep them, or replace them
  with host-provided bulk helpers (e.g. `gamedb` already being off the hot path)?

---

## 23. Phase 2 progress log

**2026-10-06 / 07 (plugin agent)**

- **Wire types.** `shared::plugin_ui` holds `PluginUi`, `UiEvent`, `ChatSend`, `ChatLine`,
  `ChatComplete`, `ChatCompletions` and `PropertySync`. **PROTOCOL_ID → `0x4f48_4c5f_4d33_0022`**,
  so clients and servers must be from the same build. UI v2 asked for these changes, all taken:
  - `plugin` on every message;
  - `Select` carries the cell id;
  - a closed `PatchOp` set;
  - `BeaconIcon`;
  - optional price and rarity on cells;
  - `Text = Lit | Loc`;
  - shared caps in `plugin_ui::limits`.
- **Property registry.**
  - `shared::props`:
    - `tunables!` declares `Tunable` statics; scalar reads are one atomic load;
    - the process-wide registry, plus layers (default < server.toml < plugins < console) and
      locked keys;
    - restart-only keys refuse runtime changes once the server has booted;
    - `render_docs`.
  - `server::props_cfg`:
    - `server.toml`, written with documented defaults on first run;
    - `/prop get|set|reset|list`;
    - `openhl-server props dump [--out] [--check]`;
    - `PropertySync` to clients: full on connect, changes after.
  - Groups so far: `npc.*` (npc_tuning plus the moved population constants, plus
    `npc.native_scheduler`), `netstate.*` (`NetStateTuning` follows the properties), `plugins.*`
    and `chat.*`.
  - **Deviation from §12.2:** a declarative `tunables!` macro instead of a `#[derive(Properties)]`
    proc-macro. It needs no extra proc-macro crate, and call sites change from `X` to `X.get()`.
- **Host.**
  - `crates/plugin-host`: wasmtime 49 + WASI p2 with no sockets and `/data` preopened; an epoch
    watchdog; StoreLimits; strikes; the `.cwasm` cache; manifests; load order. The manifest and
    order tests pass.
  - `crates/plugin-api/wit/plugin.wit` (v0.1). **Deviation:** entities are validated ids (combat
    `PlayerId`, HL `CharacterID`), not WIT resources. Resources come in 0.2.
  - `server::plugins`:
    - the snapshot, collect, dispatch and apply systems;
    - text chat transport (say / house / whisper / global, rate-limited);
    - player and console commands with tab completion;
    - permissions from `[permissions]`;
    - zones with banners;
    - timers;
    - KV and per-character data, persisted as `world_state` rows `plugin:<id>:kv:*` and
      `plugin:<id>:data:<char>:*`. **Deviation from §11.2:** no new tables until SQL lands.
    - services;
    - `/plugins`, `/plugin enable|disable|reload|info|timings`, and the `plugins.watch` hot
      reload.
- **Plugins** (separate `plugins/` workspace, `wasm32-wasip2`):
  - `openhl-plugin-sdk` (MIT OR Apache-2.0);
  - `hello-world`;
  - `openhl-schedules`: a port of `Population::load` + `resolve`, plus owner overrides. An offline
    parity test, `plugins::tests::schedules_plugin_parity` (ignored; needs the local game DB),
    checks every minute of a game week;
  - `openhl-pvp-rules`: sanctuaries **off by default**; the owner's plan and the Hospital Wing /
    common-rooms set ship as commented examples; `/pvp`, `/safezone`, a Floo-radius option.
- **NPC pilot hook.** `population::PluginAssignments` is consulted after `ScheduleOverrides`
  while `npc.native_scheduler = false`. It goes through the same `brain.go` path, so the room
  graph and stair fixes still apply. Population line endings stay CRLF; polish v7 approved the
  edits.
- **Open source.**
  - `LICENSE` (AGPL-3.0 text), `LICENSE-PLUGINS.md` (§7 permission), `CONTRIBUTING.md` (DCO),
    `SECURITY.md` (the owner fills in the contact address).
  - `tools/release/export_public.py`: an allowlist export plus a scan; `lore/` is denylisted.
  - The 14 owner-path files are fixed, and `.gitignore` is extended.
  - Author guide: `docs/plugins/README.md`.
- **Waiting on others.**
  - Server v5: the `combat::HitGate` split, ETA 10-07. Until then `entity-damage` / `entity-ko`
    never fire and `pvp=deny` zones aren't enforced. That's fine at release, because sanctuaries
    ship disabled.
  - UI v2: the client renderer for `PluginUi` and the chat box.

**2026-10-07 (plugin agent), continued**

- **The registry covers 284 properties in 24 namespaces** (`docs/properties/`, generated).
  - Mine: school (shared progression: KP, HP, exams, curfew hours, term), curfew, lessons,
    economy, floo, gathering, beasts, wildlife, dungeon, dungeons, collectibles, worldfx,
    spelldoors, utility, weather, clock, npc, netstate, plugins, chat, and combat's `max_health`,
    `max_mana`, `ko_secs` (Replicated) and `potion_buff_pct`.
  - v6's: the rest of combat (131 entries, including `combat.spell.<spell>.*` through
    `shared::spell_props`), persist, transit and bodies.
- **HitGate is wired.**
  - `plugins::hit_gate` sits in `combat::HitGate` in Update, FixedUpdate and FixedPostUpdate.
  - The native `pvp=deny` zone flag cancels player-vs-player hits.
  - `entity-damage` is cancellable, and its `amount` can be modified.
  - `combat::KnockedOut` becomes `entity-ko`.
- **Clients get properties.** `shared::plugin_ui::{register_shared_properties, receive_property_sync}`
  exist. UI v2 was asked to add the two lines to the client.
- **Release.** The release agent applied the plugin bundling and `props dump --check` to
  `tools/release/build-release.ps1`. `hello-world` is not shipped; it's an SDK sample.
- **plugin-1 (tester v15)** passed:
  - startup, the console commands, hot reload, the hello-world toast, and the scheduler handover
    (no NPC walk-off).

  Client rendering, sent to UI v2:
  - the zone banner never appeared;
  - the hint showed as a stuck subtitle line instead of HL's hint plate.

**2026-10-07 (plugin agent v2)**

- **Events wired** (WIT 0.1 gained the cases; first-party plugins rebuilt):
  - `player-pre-login` (C): `main::spawn_joins`, once the character is loaded and before the
    spawn, so `character-id` / `first-join` are real. The cancel reason is the kick text.
  - `player-teleport` (C, M `to`): an `On<Insert, TpHold>` observer (`plugins::gate_teleport`)
    gates every tagged hold the moment it's inserted, in any schedule, before a tick pins the
    body. transit.rs is untouched. A plain hold (the Floo / dungeon landing) is not re-gated.
  - `player-floo` (C, M `cost`): `floo::receive_requests`, after the server's own checks.
  - `object-interact` (C): `collectibles::object_use_requests` (Overland objects).
  - `vendor-open` (C), `vendor-buy` / `vendor-sell` (C, M `qty`, `unit-price`): `inventory`.
  - `player-command` (C, M `line`): before a player's `/command` is routed.
  - `npc-activity-change` (I): diffed from the population summaries in `collect` (no edit in
    population.rs). The first sighting of an NPC doesn't count as a change.
  - `server-started` (first frame) and `server-stopping` (on `AppExit`). After stopping, every
    plugin gets `on-disable("stop")`, and their last KV / data writes are saved before
    `persist::flush_on_exit` closes the store.
  - **API:** `PluginHost::{wants, notify, gate}` plus `plugins::gate(Option<&mut PluginHost>, ev)`.
    `Delivering` now carries the cancel `reason`. Mutations are clamped in `apply_mut`.
- **Properties.**
  - `enemy.*` (16, from enemies.rs, defaults identical). This includes `enemy.respawn_s`, which
    replaces `EnemiesConfig::respawn_secs`. `dungeon_respawn()` now caches only the env override,
    so the properties stay live.
  - School lists `school.hp_top3`, `school.curfew_hp` and `school.curfew_fine_per_year`
    (`list<f32>`; `shared::school::{hp_top3, ladder}` read them). Also `school.lesson_secs` and
    `school.detention_secs`.
  - `SchoolSettings::from_properties` plus `follow_properties`, so a `/prop set
    school.curfew_start` is live. **Fixes a bug:** `school.curfew_start` / `_end` used to be read
    before server.toml was applied, which silently ignored them.
  - **CLI flags → the server.toml layer** (`props_cfg::apply_flags`, applied after the file):
    `--curfew`, `--lesson-secs`, `--detention-secs`, `--save-interval`, `--backup-hour`,
    `--backup-keep` and `--enemy-respawn`.
  - **`table` property type** (`shared::props::Table<T>`):
    - the value is JSON text in `PropValue::Str`, so neither the WIT nor the wire changes;
    - in server.toml it's a real TOML table under its key (`flatten` hands the whole subtree to
      it);
    - the docs print the default as a JSON block;
    - every layer write is validated against the Rust type (`AnyProp::accepts`).
  - First use: `dungeon.loot` replaces dungeon_loot.json, followed live by
    `dungeon_world::follow_loot`. A legacy file that differs from the defaults is imported into
    the server.toml layer at startup, with a warning.
- **SDK sample** `plugins/sdk-examples`: the author guide's §5 examples, compiled. They cover
  the whitelist, a shop tax, free Floo, sealed chests and a property override. It isn't shipped
  (the release agent added it to `$samples`).

## 24. Handoff (plugin agent, 2026-10-07)

**State.**
- The tree is green: server tests 130 pass (1 ignored: the parity test, which passes when run
  locally), shared 72 + 7, `check -p client` clean. docs/properties is current (284).
- Plugins build with
  `cargo build --release --manifest-path plugins/Cargo.toml --target wasm32-wasip2`, through
  cargo-guard. Check the log for `Finished` yourself; a successful exit code isn't proof.
- Tester bundle: `%LOCALAPPDATA%\OpenHL\scratch\plugins\bin\p1`, with the server, 3 plugins and
  a test pvp config with the castle sanctuary.

**Owners.**
- server v6 (a700242c5a39b278a): combat.rs, shared::combat, spell_props, persist, transit.
- polish v7 (ad3a24456eb6e306a): population and nav. The plugin hunks are done and handed back.
- UI v2 (aa102db4d8749f0c5): `client::hlui::{plugin, chat}`.
- release agent (a31e4696e14f8b20a): `tools/release/build-release.ps1`.

**Tools** (agent scratchpad; copy them if needed):
- `to_props.py <crates> <module.rs> <prefix> [--skip ..] [--units ..]` converts scalar consts to
  `tunables!`. It doesn't handle consts with doc comments over a group (it leaves placeholders;
  fill them with `set_docs.py`), glob imports (run `glob_fix.py`), or `{NAME}` format captures
  (grep for them).
- After every conversion: register the group in `props_cfg::register_all`, run a guarded test,
  then `openhl-server props dump --out docs/properties`.

**Next, in priority order.**

1. **More event call sites** (§5.4), cheap ones first. Synchronous gates use
   `Option<ResMut<plugins::PluginHost>>` plus `plugins::deliver(&mut host, &mut [Delivering])`.
   - `vendor.buy/sell`: `inventory::handle_buy` / `handle_sell`. Needs WIT cases.
   - `object.interact`: `collectibles::object_use_requests`.
   - `player.pre-login`: `main::receive_hello`.
   - `npc.activity-change`: from `population::resolve`.
   - `player.teleport`: `transit::begin`.

   Each new kind needs a WIT case, plus `kind_of`, `event_player` and docs. **Note:** WIT
   variants are closed. Adding a case to `event` / `event-kind` changes the type the guest imports,
   so plugins built against 0.1 no longer instantiate. Until the release ships, add cases freely under
   0.1: no third-party plugin exists yet, and the first-party ones are rebuilt anyway. After the
   release, batch new events into one API bump (0.2). This corrects §19.2's "additive within a
   minor": from 1.0, new events must arrive as new interfaces, e.g. `events-v2` with its own
   `subscribe-v2` and `on-event-v2` export, not as new cases.
1b. ~~**Hits that bypass the gate**~~: done (gameplay v7, `combat::WorldHits`; see §17.2).
2. **Remaining constants.**
   - enemies.rs: ask polish v7 first.
   - school/xp.rs and house.rs: their numbers live in shared::school (done).
   - main.rs CLI flags → properties (`--curfew`, `--lesson-secs`, …) so the flag writes layer 2.
   - shared::school arrays (`HP_TOP3`, `CURFEW_HP`, `CURFEW_FINE_PER_YEAR`) as `list` properties
     (the call sites index them).
   - dungeon_loot.json → a table property.
3. **plugin-2 tester run** with client u17 or later. UI v2 has done both: the banner waits for the
   loading curtain (`Playable`), the hint uses HL's HintHUD plate, and PropertySync is wired in
   `client::net` (2026-10-07). The run should cover:
   - a sanctuary duel with two bots (pvp=deny cancels hits; the log shows no damage);
   - `/prop set combat.ko_secs 8` mid-game.
4. **Not started:** `services` beyond the host functions, SQL storage, an `.ohlp` package, and
   the Go/C# examples (post-release, §21).

## 25. Handoff (plugin agent v2, 2026-10-07)

**State.**
- The tree is green:
  - `check -p server --tests` and `check -p client` are clean, apart from other agents'
    warnings in worldevents.rs and combat.rs;
  - server tests: 136 pass, 1 ignored;
  - `shared --features net`: 61 + 7 pass;
  - the plugins build (5 crates, including `sdk-examples`);
  - `props dump --check` is up to date (306 properties in 25 namespaces).
- The WIT now has 26 event kinds. **Don't add cases until plugin-2 has run.** Any change to the
  WIT invalidates the p2 bundle (`%LOCALAPPDATA%\OpenHL\scratch\plugins\bin\p2`: a fresh server
  plus 3 plugins). Rebuild p2 after any WIT edit.
- Filed: `testqueue\requests\plugin-2.md`, run with p2's server and u17's client. It covers:
  - Run A: the banner and hint (ui-15 Run B);
  - Run B: a two-bot duel in the sanctuary, then `/plugin disable openhl-pvp-rules`, after which
    hits must appear;
  - Run C: `/prop set combat.ko_secs 8`, then `/ko`.

**Next.**
1. Read `results\plugin-2.md`. A failure in Run B or C is server-side (`plugins::hit_gate` /
   props). A failure in Run A belongs to UI v2.
2. **Freeze WIT 0.1** once plugin-2 passes:
   - the compatibility note is already in plugin.wit's header;
   - record the freeze in §19.2;
   - from then on, new events go into the 0.2 batch.
   Cheap candidates for 0.2: `player-respawn` (combat.rs, v6's file), `inventory-use`,
   `gather-harvest`, `school-curfew-caught`, `player-xp-gain`.
3. Author guide: `docs/plugins/README.md` §5 is written and compiled as `plugins/sdk-examples`.
   Still to add: a UI window example (item-grid shop) and a zone example.
4. Not converted yet:
   - `shared::gathering::FORAGE_RESPAWN_S` (`--harvest-respawn` is still a config field);
   - `--clock-scale` (the `/timescale` runtime command owns the scale);
   - `enemies::HL_SCALE` (a unit conversion, not a tunable).

**Addendum (plugin agent v2, later on 2026-10-07).**
- **plugin-2 passed (server side).** No bot-vs-bot hits happened inside the sanctuary; they
  appeared after `/plugin disable openhl-pvp-rules`. `combat.ko_secs` 8 gave an ~8 s respawn,
  then reset to 5. All three plugins loaded with 0 traps.

  Left for UI v2: the zone banner renders as the small bottom-left region label, not HL's large
  banner, and the hint is plain text at the bottom centre.
- **WIT 0.1 is frozen** (§19.2).
- `chat.global` (Replicated) moved to `shared::plugin_ui::chat_tuning`, so the client registers
  it and the `unknown property chat.global` warning at connect is gone. The registry now has 307
  properties; the docs are regenerated.
- **Plugin state out of the install folder.** `PluginsConfig::state` is `plugins/` next to the
  server.toml in use (`<OPENHL_HOME>/server/plugins` by default). It holds `<id>/config.toml`
  (seeded from the bundle's `config.default.toml`, or once from a legacy in-place
  `config.toml`), `<id>/data/` and `.cache/`. The bundle folder is only read
  (`manifest::Found::{dir, state_dir}`). A dev bundle run with `--config server.toml` in its own
  folder behaves as before.

## 26. WIT 0.2 event batch (design list; 0.1 is frozen and unchanged)

0.2 is a new package version, `openhl:plugin@0.2.0`. Following §19.2's pre-1.0 rule, the host
bindgens both the 0.1 and 0.2 worlds and adapts 0.1 guests: a 0.1 guest can't subscribe to a 0.2
kind, so it never gets one. Everything below is new `event-kind` / `event` / `event-mut` cases.
No 0.1 record changes. **C** = cancellable, **M** = mutable fields, **I** = informational
(batched), **(p)** = derived from predicted state, so observe only (§22.3).

**Items and economy**

| Event | Fields | Kind | Fires in |
|---|---|---|---|
| `inventory-pickup` | player, items **M** (id, qty), source (creature-loot / chest / harvest / plugin) | C M | `inventory::drain_enemy_loot`, `grant_chest_loot` |
| `inventory-use` | player, item, effect (potion / plant / food) | C | `inventory::handle_use` |
| `inventory-equip` / `inventory-unequip` | player, slot, item | C | `inventory::handle_equip` / `handle_unequip` |
| `inventory-change` | player, diffs (item, before, after), gold delta, reason | I | `persist` inventory audit (after commit) |
| `inventory-drop` | reserved: HL has no item dropping | — | — |
| `object-chest-open` | player, chest, kind (stash / cache / boss-cache), band, gold **M**, loot **M** | C M | `collectibles` chests, `dungeon_world::chests` |

**Crafting, brewing, planting, gathering**

| Event | Fields | Kind | Fires in |
|---|---|---|---|
| `craft-start` | player, station, recipe, inputs, outputs **M**, secs **M** | C M | `gathering::act` (brew / pot) |
| `craft-collect` | player, station, recipe, outputs **M** | C M | `gathering::act` (collect) |
| `gather-harvest` | player, node, item, qty **M**, regrow-secs **M** | C M | `gathering::act` / `spell_harvest` |
| `gather-capture` | player, beast, species, secs **M** | C M | `gathering::handle_requests` |
| `potion-effect` | player, potion, effect, secs **M** | C M | `gathering::apply_potions` |

**Combat beyond damage**

| Event | Fields | Kind | Fires in |
|---|---|---|---|
| `combat-cast` | caster, spell, aim, mana **M**, cooldown **M** | C M (batched) | `combat::receive_casts` |
| `combat-projectile-launch` | projectile, caster, spell, origin, dir, speed **M** | C M (batched) | `combat::step_projectiles` |
| `combat-projectile-hit` | projectile, caster, spell, hit (entity / point) | I | `combat::step_projectiles` |
| `combat-block` / `combat-perfect-dodge` / `combat-takedown` | actor, other, spell | I | combat `SpellFx` |
| `entity-heal` | entity, amount **M**, cause (potion / plugin / respawn) | C M | `inventory::handle_use`, `gathering::apply_potions` |
| `player-respawn` | player, at **M**, ko-secs **M** | C M | `combat::combat_tick` (wake). Today it shows up only as `player-teleport` with cause `respawn`. |
| `combat-pvp-result` | winner, loser, secs, damage, xp | I | `school::xp::pvp` |

**Movement and travel** (all observe only, because movement is predicted)

| Event | Fields | Kind | Fires in |
|---|---|---|---|
| `player-mount` / `player-dismount` | player, mount kind (broom / graphorn / hippogriff / ...) | I (p) | `main::log_mode_changes` |
| `player-broom-takeoff` / `player-broom-land` | player, pos | I (p) | derived from the mode changes |
| `player-mode-change` | player, from, to (walk / sprint / swim / glide / seated / ...) | I (p) | `main::log_mode_changes` |
| `player-dungeon-enter` / `player-dungeon-leave` | player, dungeon, marker | C | `dungeons::receive_requests` |
| `player-floo-discover` | player, point | C | `floo::discover` |

**Progression and school**

| Event | Fields | Kind | Fires in |
|---|---|---|---|
| `player-xp-gain` | player, amount **M**, source (pvm / pvp / plugin), creature | C M | `school::xp::award` |
| `player-level-change` | player, from, to | I | `school::xp::grant` / `settle` |
| `player-knowledge-gain` | player, subject, year, amount **M**, source | C M | `school::lessons` |
| `player-spell-learned` | player, spell, source | C | `school::lessons`, `/grantspell` |
| `school-house-points` | player, house, delta **M**, reason | C M | `school::commit` |
| `school-curfew-caught` | player, watcher, step **M** | C M | `school::curfew::apply_catch` |
| `school-lesson-start` / `school-lesson-end` | lesson, subject, room, students, scores | I | `school::lessons` |
| `school-bell` / `school-announcement` | kind, text **M** | C M | `school::bells` |

**NPCs and creatures**

| Event | Fields | Kind | Fires in |
|---|---|---|---|
| `npc-arrive` | npc, location, station | I | `population::steer` / `use_stations` (polish v7's file) |
| `npc-path-failed` | npc, goal, reason | I | `population::plan_paths` |
| `npc-embody` / `npc-disembody` | npc, pos | C (embody) / I | `population::embody` |
| `creature-spawn` | creature, enemy id, level **M** | C M | `enemies::spawn_enemy` |
| `creature-target` | creature, target **M**, reason (sight / hurt / alert) | C M (batched, 10 Hz) | `enemies::think` |
| `creature-defeat` | creature, killer, credited players, loot **M**, xp | M | `enemies` (`LootDrops`) |

**World**

| Event | Fields | Kind | Fires in |
|---|---|---|---|
| `world-weather-change` / `world-season-change` | already in 0.1 (I) | — | — |
| `world-weather-set` | from, to **M**, by (director / admin / plugin) | C M | `weather` director roll. 0.1's event only reports after the change. |
| `object-spell-react` | caster, spell, object, reaction | C | `worldfx::apply_world_hits`, `spelldoors`, `utility` |
| `object-door-change` | door, from, to, by | I | `doors::drive_doors`, dungeon gates |
| `object-puzzle-solved` | puzzle, world, players | I | `dungeon_world`, Merlin trials |

**Server**

| Event | Fields | Kind | Fires in |
|---|---|---|---|
| `server-console-command` | line **M** | C M | `main::console` (before routing) |
| `plugin-enabled` / `plugin-disabled` | id, version, reason | I | the plugin host |
| `player-kick` | player, reason **M**, by | C M | `/kick`, `host.kick` |

**Rules for the batch.**
- Batch these, and land the whole set in one bump.
- A batched kind (B) gets one guest call per tick with every event in it.
- Before 0.2 ships, every hot event needs a measured budget, as in §17.5.
- Write-back of a mutable field applies only where the server can honour it at the call site.
  Anything else stays informational.


**Handoff (plugin agent v2, end of 2026-10-07).**
- **Done since the addendum:**
  - The author guide §5 gained a shop window example and an arena zone example. Both compile in
    `plugins/sdk-examples` as `/shop` and the `arena` config option.
  - New page `docs/plugins/QUICKSTART.md`: from template to `/plugin reload`.
  - `--harvest-respawn` became `gathering.forage_respawn_s` (restart). `--clock-scale` became
    `clock.scale` (live). `/timescale` now writes the console layer, and `clock::follow_scale`
    applies the value.
  - §26 holds the WIT 0.2 event batch as a design list; the 0.1 wire is untouched.
  - CONTRIBUTING.md has a checklist for adding a property.
- **State:**
  - server tests: 143 pass, 1 ignored;
  - the plugins build;
  - `props dump --check` passes at 309;
  - the release agent is restaging.
- **Next:**
  1. Bring the client-side banner and hint to HL's widgets (UI v2).
  2. Implement 0.2 after the release, per §26: a second bindgen world in plugin-host, adapting
     0.1 guests.
  3. SQL storage, the `.ohlp` package format, and a cargo-generate template repo.

**Handoff (plugin agent v2, 2026-10-07, after the freeze).**
- **Done:**
  - `.ohlp` packages: `plugin_host::package` plus `openhl-server plugin pack`. It has 3 tests,
    covering path checks, a pack/unpack round trip and refused traversal.
  - The template layout (§19.5).
  - sdk-examples `/confirm`, for UI v3's Confirm window test. Bundle
    `scratch\plugins\bin\p3` = p2's server plus sdk-examples (granted).
- **Verified:** plugin-host tests pass (7) and server tests pass (153, 1 ignored). UI v3 confirmed
  that `/confirm` works and is running ui-18 with p3's plugins.
- **WIT 0.2: not started.** The repo isn't git, so there's no branch to work on: do it behind a
  cargo feature. Plan:
  1. Copy `plugin.wit` to `crates/plugin-api/wit-0.2/plugin.wit` as `openhl:plugin@0.2.0`, adding
     the §26 cases. Keep 0.1 byte-identical.
  2. In plugin-host, under feature `api-0-2` (off by default):
     - a second `bindgen!` module, `bindings_v2`, that `with:`-maps the unchanged `types` and
       `host` interfaces to the 0.1 bindings, so the host trait impls in `server::plugins::ctx`
       are shared and only `events` differs;
     - `Loaded` becomes an enum `Inst { V1(bindings::Plugin), V2(bindings_v2::Plugin) }`,
       picked by the manifest's `api`.
  3. The server's internal event becomes the 0.2 type. When delivering to a V1 guest, convert
     a 0.2 event to 0.1 with `TryFrom`; 0.2-only kinds are never delivered, because a V1 guest
     can't subscribe to them. Convert outcomes back the same way.
  4. Wire the §26 call sites in batches. Each is a `gate` / `notify` call like those in 0.1,
     plus an initialise-in-World test.
  5. Rebuild the SDK against 0.2 behind its own feature. First-party plugins stay on 0.1 until
     0.2 ships.
- **Fix (ui-18): player chat and `/commands` never reached plugins.** lightyear inserts a link's
  `MessageReceiver<M>` lazily, on the first `M` that link sends. `collect`'s link query required
  the `ChatSend`, `UiEvent` and `ChatComplete` receivers all at once, so it matched no ordinary
  client. Those receivers are now `Option` (test: `collect_matches_links_without_receivers`).
  **Rule:** never require a client-to-server `MessageReceiver` in a multi-message query.
  The fixed server bundle is `scratch\plugins\bin\p4`. Server tests pass 154; the docs were
  regenerated at 315 properties.
