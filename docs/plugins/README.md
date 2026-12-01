# Writing OpenHL server plugins

Server owners customise OpenHL with plugins instead of forking the server. A plugin is a
WebAssembly component that the server loads from its `plugins/` folder. It runs sandboxed: no
network, no files outside its own `data/` folder, a time and memory budget, and a crash disables
only the plugin. The design is `docs/design/plugins.md`. This page is the hands-on guide.

## 1. Set up (once)

```
rustup target add wasm32-wasip2
```

Server owners need nothing: the server ships the runtime.

## 2. A plugin in five files

```
my-plugin/
  Cargo.toml          # crate-type = ["cdylib"], depends on openhl-plugin-sdk
  plugin.toml         # the manifest: id, version, api, capabilities, commands
  config.default.toml # optional: copied to config.toml on first run (the owner edits that)
  src/lib.rs
```

`src/lib.rs` (see `plugins/hello-world` for the complete version):

```rust
use openhl_plugin_sdk::prelude::*;

#[derive(Default)]
struct Hello;

impl Plugin for Hello {
    fn on_enable(&mut self) -> Result<(), String> {
        subscribe(EventKind::PlayerJoin, Priority::Normal, false, None);
        command("hello", "/hello", "Say hello", None)?;
        Ok(())
    }
    fn on_event(&mut self, ev: &Event, _cancelled: bool) -> Outcome {
        if let Event::PlayerJoin(j) = ev {
            let _ = host::toast(&Target::Player(j.player), &lit(format!("Welcome, {}!", j.name)));
        }
        Outcome::Pass
    }
    fn on_command(&mut self, _sender: Option<u64>, _name: &str, _args: &[String]) -> Result<String, String> {
        Ok("Hello!".into())
    }
}

export_plugin!(Hello);
```

`plugin.toml`:

```toml
[plugin]
id = "my-plugin"          # lower-case, digits, '-'
name = "My Plugin"
version = "0.1.0"
api = "0.1"               # the openhl:plugin API version
entry = "plugin.wasm"

[permissions]
capabilities = ["ui.send", "commands.register"]
```

## 3. Build and install

```
cargo build --release --target wasm32-wasip2
```

Copy `target/wasm32-wasip2/release/my_plugin.wasm` to `<server>/plugins/my-plugin/plugin.wasm`,
next to `plugin.toml`. Then grant its capabilities in `server.toml`:

```toml
[plugin.my-plugin]
enabled = true
grant = "all-requested"   # or a list: ["ui.send", "commands.register"]
```

On the server console:

- `/plugins` lists every plugin with its state and timings;
- `/plugin info my-plugin` shows one plugin's details;
- `/plugin reload my-plugin` reloads a new build without a restart;
- with the property `plugins.watch = true`, a changed `plugin.wasm` reloads automatically.

## 4. What you can do (API 0.1)

New here? Start with [QUICKSTART.md](QUICKSTART.md). The full list is in
`crates/plugin-api/wit/plugin.wit`.

- **Events.** Subscribe with a priority (`lowest` … `highest`, `monitor`), `ignore-cancelled`,
  and host-side filters (players only, zones, windows). Return an `Outcome`:
  - `pass`;
  - `cancel` (when the event is cancellable);
  - `uncancel`;
  - `modify`.

  The v0.1 events (C = cancellable, M = fields you can modify):

  | Event | Kind | When |
  |---|---|---|
  | `server-started` / `server-stopping` | | lifecycle |
  | `player-pre-login` | C (the reason is the kick text) | the character is loaded, before it spawns |
  | `player-join` / `player-quit` / `player-region-change` | | |
  | `player-zone-enter` / `player-zone-leave` | | 4 Hz, your zones and other plugins' |
  | `player-chat` | C, M text | a chat line (not a `/command`) |
  | `player-ui` | | your windows only |
  | `player-teleport` | C, M `to` | any long jump: `/tp`, respawn, curfew escort, `host.teleport` |
  | `player-floo` | C, M `cost` | a Floo trip that passed the server's own checks |
  | `object-interact` | C (the reason is shown) | the interact key on a world object in reach |
  | `vendor-open` | C (the reason is shown) | a shop window opens |
  | `vendor-buy` / `vendor-sell` | C, M `qty`, `unit-price` | one trade line |
  | `entity-damage` | C, M `amount` | every hit, before it lands |
  | `entity-ko` | | a body goes down |
  | `world-minute` / `world-time-set` / `world-weather-change` / `world-season-change` | | |
  | `npc-activity-change` | | an NPC's schedule slot changes |
  | `timer-fired` | | your timers only |
- **Players.** Read name, position, region, health, house and gold. You can also:
  - teleport (through the server's travel pipeline);
  - kick;
  - change gold and items (audited);
  - check permissions.
- **NPCs.** `npcs()`, and `assign-npcs` to tell named characters where to be (see
  `plugins/openhl-schedules`).
- **Zones.** `define-zone` with a sphere, box or region-glob shape, plus flags. The server
  enforces `pvp=deny` natively. A `banner` zone shows HL's zone banner on entry.
- **UI.** Rendered with HL's own widgets:
  - toast;
  - hint plate;
  - zone banner;
  - beacons;
  - confirm dialog;
  - item-grid windows with patches.
- **Commands.** `register-command`, with optional permission nodes (declare them in
  `plugin.toml`).
- **Storage.** A per-plugin key/value store and per-character data. Both are persisted in the
  server DB.
- **Config.** `config::<T>()` deserialises your `config.toml`.
- **Properties.** Read any server property and override the ones you were granted
  (`properties.write:<glob>`). The list is in `docs/properties/`.
- **Game data.** `gamedb-query`: read-only SQL over the player's own game data.
- **Services.** Call other plugins (`provide-service` / `call-service`).

## 5. Examples

`plugins/sdk-examples` is all of this section as one plugin that builds with the others: the
rules below, `/shop` and the arena zone. Each one is off until it's set in the plugin's
`config.toml`.

**Subscribe only to what you use.** An event no plugin subscribes to costs the server nothing.
`ignore_cancelled = true` skips events an earlier handler already cancelled.

```rust
fn on_enable(&mut self) -> Result<(), String> {
    if !self.cfg.whitelist.is_empty() {
        subscribe(EventKind::PlayerPreLogin, Priority::Normal, false, None);
    }
    if self.cfg.vendor_tax_pct > 0 {
        subscribe(EventKind::VendorBuy, Priority::Normal, true, None);
    }
    Ok(())
}
```

**Cancel: refuse a join** (`player-pre-login`; the reason is the kick text).

```rust
Event::PlayerPreLogin(p) if !self.cfg.whitelist.iter().any(|n| n.eq_ignore_ascii_case(&p.name)) => {
    Outcome::Cancel(Some("This server is whitelisted.".into()))
}
```

**Modify: tax the shops** (`vendor-buy`; `qty` and `unit-price` can change, and the server
charges the result).

```rust
use openhl_plugin_sdk::events::VendorTradeMut;

Event::VendorBuy(t) => {
    let taxed = t.unit_price + t.unit_price * self.cfg.vendor_tax_pct / 100;
    Outcome::Modify(EventMut::VendorBuy(VendorTradeMut { qty: None, unit_price: Some(taxed) }))
}
```

**Free Floo trips** (`player-floo`; the powder cost).

```rust
Event::PlayerFloo(_) => Outcome::Modify(EventMut::PlayerFloo(FlooMut { cost: Some(0) })),
```

**Seal the chests** (`object-interact`; the reason is shown to the player).

```rust
Event::ObjectInteract(i) if i.family == "chest" => Outcome::Cancel(Some("The chests are sealed on this server.".into())),
```

**Override a property.** Ask for the capability in `plugin.toml`:

```toml
[permissions]
capabilities = ["properties.write:combat.ko_secs"]
```

then set it. The plugin layer sits above `server.toml` and below the console, and it's dropped
when the plugin is disabled.

```rust
host::set_property("combat.ko_secs", &PropValue::F(8.0)).map_err(|e| format!("{e:?}"))?;
```

**A shop window** (`ui.send`, `economy.gold`, `inventory.give`). The client draws an item grid
in HL's vendor frame. Selecting a cell sends `player-ui` with `select` and the cell id. Only the
plugin that opened the window sees its events.

```rust
let w = host::Window {
    id: "examples-shop".into(),
    title: lit("Example Shop"),
    frame: host::Frame::Vendor,
    body: Some(lit("Select an item to buy it.")),
    cells: vec![host::ItemCell { id: "Edurus".into(), item: "Edurus".into(), count: 1, price: Some(20), enabled: true }],
    columns: 4,
    text_input: None,
};
host::open_window(player, &w).map_err(|e| format!("{e:?}"))?;

// on_enable: subscribe(EventKind::PlayerUi, Priority::Normal, false, None);
Event::PlayerUi(u) if u.window == "examples-shop" && u.action == UiActionKind::Select => {
    if host::add_gold(u.player, -20, "shop").is_ok() {
        let _ = host::give_item(u.player, &u.value, 1, "shop");
    }
    Outcome::Pass
}
```

**A zone** (`zones.define`). This is a duelling arena: PvP is allowed inside it even within a
sanctuary, because a higher `priority` wins where zones overlap. With `banner = true`, entering
it shows HL's zone banner. The filter means the plugin is only called for this zone.

```rust
host::define_zone(&host::Zone {
    id: "examples-arena".into(),
    name: "Duelling Arena".into(),
    shape: host::Shape::Sphere((Vec3 { x: 12.0, y: 0.0, z: -40.0 }, 20.0)),
    priority: 10,
    flags: vec![("pvp".into(), "allow".into())],
    banner: true,
})
.map_err(|e| format!("{e:?}"))?;
let only_arena = Filter { players_only: true, zones: vec!["examples-arena".into()], windows: vec![] };
subscribe(EventKind::PlayerZoneEnter, Priority::Monitor, false, Some(only_arena));
```

The server enforces zone flags natively (`pvp=deny` / `allow`), so a hit costs no plugin call.
Other shapes are a box (two corners) and `region("hm_*")`, a glob over world region keys.

**Order.** Handlers run from `lowest` to `highest`, then `monitor`. A `monitor` handler sees the
final state and its outcome is ignored, so use it for logging and scoreboards. A later
handler can `uncancel`.

## 6. Rules of the sandbox

- **Calls.** Every call has a deadline (`plugins.call_deadline_ms`, default 5 ms). Three traps in
  a minute disable the plugin. Long work goes in `on-load`.
- **Reads and writes.** Reads come from a snapshot of the current frame. Writes (UI, teleports,
  items) apply at the end of the frame.
- **No escape hatches.** No sockets, no environment, and no files outside `/data` (your plugin's
  `data/` folder).
- **Players can always close your UI.** Plugin UI is marked as server content and can never cover
  the system screens.

## 7. Other languages

Any language with a WebAssembly Component Model toolchain works against the same WIT:

| Language | Toolchain |
|---|---|
| C/C++ | `wit-bindgen c` + wasi-sdk |
| Go | TinyGo + `wit-bindgen-go` |
| C# | `componentize-dotnet` |
| JavaScript | `jco componentize` (large components) |
| Python | `componentize-py` (large components) |

## 8. Licence

Your plugin can use any licence. Plugins that only use this API are separate works
(`LICENSE-PLUGINS.md`). The SDK and the WIT are MIT OR Apache-2.0.
