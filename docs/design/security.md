# Client security: trust boundaries

Players join servers run by strangers from a public list. A hostile game server, another player,
the server list or a web link must never be able to harm the client. These are the boundaries and
the rules that hold at each. Keep them when you add a feature.

## Who is untrusted

| Source | What it sends | Where it enters |
|---|---|---|
| A game server (HTTPS account API) | health, banner, character lists, errors, tokens | `shared::account::AccountClient` |
| A game server (game protocol) | replicated components, messages, plugin UI, chat | `crates/client/src/net`, `hlui` |
| Another player (relayed) | chat, voice frames, names, letters | the same, via the server |
| The community list / directory | names, addresses, countries | `launcher/directory.rs` |
| A web page | `openhl://` links | `launcher/link.rs` |

The official realms list (HTTPS, CA-checked) and the local install are trusted.

## Rules

1. **Names never become paths.** A character name must pass `shared::account::valid_character_name`
   exactly (2 to 24 letters, digits, space, `'`, `-`, `_`; no device names). The only way to a
   character file is `appearance::character_path(&CharName)`, and `CharName::parse` is the only
   constructor. Names from a server, a settings file or the characters folder that fail are hidden
   with one log line, never repaired. Paths given on a developer command line go through
   `appearance::load_character_arg` only. Server-sent world keys are sanitised
   (`hlassets::export::sanitize`) before any path, and no cache folder is created for a key that
   names no HL world.
2. **Server text is cleaned when it arrives.** `shared::untrusted::display_text` (one line) and
   `display_block` (paragraphs) drop control, bidi and invisible characters, collapse whitespace
   and cap the length; `display_list` also caps the count. They run where the data is decoded:
   `ServerInfo::clean` (name, description, tags ≤ 16, rules ≤ 32, plugins ≤ 64), error messages,
   tokens' account names, player lists, summaries, chat lines and completions, plugin UI text and
   plugin names (beacons ≤ 16 per plugin, 64 in all), notices and kicks, `PlayerName`, NPC lines,
   trade partners and letters. Network text in a log line goes through `untrusted::log_text`
   (escaped) or is already cleaned.
3. **Floats are checked when they arrive.** A NaN passes every `<`/`>` check and panics physics
   sorts. Replicated physics and state components (`Position`, `Rotation`, velocities, `Flight`,
   `Vitals`, `Projectile`, `Transit`) implement `untrusted::Sanitize` and are fixed by
   `net::sanitize_replicated` the frame they arrive, before prediction reads them; messages
   (`TimeSync`, `WeatherState`, plugin beacons) are sanitised in their receive systems;
   `PropDecl::check` refuses non-finite values, and a server-scope property is never set from the
   network. Index tables with `.get()`, never `[server_value]`.
4. **Images are decoded with limits.** Server image bytes never reach `Image::from_buffer` (it
   decodes without limits). `safe_png` accepts PNG only, checks the byte cap, reads the header and
   refuses oversized dimensions before allocating, refuses APNG, decodes with a memory limit into
   RGBA8 and builds the Bevy image itself. Banners: 700 KB, 2048 px per side, 2 Mpx.
5. **Voice frames are validated.** `shared::voice::valid_frame` accepts only what our encoder
   makes: 2 to 400 bytes, a TOC byte for 20 ms SILK or hybrid mono, one frame. The server checks
   before relaying, every client before decoding. A client keeps decoders only for replicated
   players (32 at most), and a decode error silences that speaker for 10 s with a fresh decoder.
6. **One server key.** `net::account::server_key` (lowercase host, no trailing dot, explicit
   port, IPv4 in dotted-decimal form) is how pins, remembered sessions, known servers, favourites
   and directory matches compare servers. A pin is found under any spelling, so a token or
   password is never sent under first-use trust while a pin exists. An older pin file is re-keyed
   on load; on a conflict the first pin wins and the other certificate reads as "Certificate
   changed".
7. **Credentials stay with their server.** The sign-in form for a community server is titled by
   its address, not its host-chosen name. A new target clears the typed password, recovery fields
   and any pending sign-in; the username offered is the one remembered for that server (for a
   realm, the realms' one), never another server's.
8. **Secrets on disk are sealed.** Remembered refresh tokens are written through `net::protect`
   (DPAPI, current user, on Windows). A file that can't be opened is dropped, never a crash.
9. **Responses are bounded.** Pinned requests and directory requests (`public_request`) stop at
   1 MiB.

## Not covered yet

Manifest signing for updates (`release::PUBLIC_KEY`) is an owner decision. Server-supplied models,
textures and sounds must follow the content-pack rules (`crates/packs`) before they are accepted.
