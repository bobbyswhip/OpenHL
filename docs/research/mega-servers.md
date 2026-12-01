# Mega-Server Architecture: Research & Recommendation

Status: research synthesis, Oct 2026. Sourced from five parallel research passes (case studies, zone/economy patterns, Rust netcode ecosystem fit, AWS cost plan). Every claim below is either cited (with confidence noted) or explicitly labeled **[ASSUMPTION]** / **[INFERENCE]**. Full per-topic citations live in the five source notes this was built from (not checked into the repo — ask if you need the raw files).

---

## 1. Case studies: how other MMOs fake "unlimited"

No shipped game simulates unbounded concurrent players in one physics space. Every one of the eight studied partitions space or population and hides the seams.

| Game | Partition unit | Routing | Hard numbers | Status |
|---|---|---|---|---|
| **WoW** | Realm (coarse) + sharding/layering/phasing overlays | Score-based (party/realm/timezone) at zone entry | No primary-sourced concurrency numbers exist at all — notable gap | Live, no public engineering retrospective |
| **EVE Online** | Node = 1 OS process per solar system, single-threaded Stackless Python, hard 1-core ceiling | Zero-cost — purely topological (your node = your system) | Battle of B-R5RB (2014): 2,670 peak pilots/system, 21 real hours compressed to ~2 sim hours (10% TiDi); ~60k CCU single-shard cluster-wide (2010) | Live; CCP's partnership with Hadean (10,412 combatants, TiDi-free, 2019 tech demo) implies they view TiDi as a workaround, not an endpoint |
| **Guild Wars 2** | Map-copy (dynamic, population-driven since the 2014 megaserver rewrite) | Weighted score: party/guild/language/home-world, computed at map entry | +41% same-language pairing, +225% avg map population post-megaserver (ArenaNet's own numbers) | Live; WvW deliberately kept on old world-identity partition — a precedent for "don't apply the new system everywhere" |
| **New World** | 7-cell spatial grid of EC2 hubs (C5.9xlarge) behind 4 entry-point instances (C5.2xlarge) | Hub-to-hub state handoff as player crosses grid boundary, no loading screen | 2,500 CCU / 7,000 AI per world @ 30Hz; 800k DynamoDB writes/30s | AWS's own case study (primary, Apr 2022) — but launch-day 400k+ queues are press-only, no official postmortem ties it to the architecture |
| **SpatialOS/Improbable** | Component-level dynamic worker allocation, deterministic sim | N/A (platform, not a game) | No CCU figures for any shipped title | All 3 shipped games dead by 2019 (cost/population, not tech failure); exited gaming by 2023. **Correction**: no Epic EULA dispute found — the real one (Jan 2019) was with Unity |
| **Star Citizen** | Entity Graph/iCache + authority transfer between server nodes (CIG's own terms) | Zone-to-zone, static today | Static meshing (Alpha 4.0, Dec 2024) raised per-shard cap ~100→500-700 | Dynamic meshing still unshipped through 2026; CIG's own 2022 target slipped ~2 years — a caution against over-promising |
| **Albion Online** | ~600 single-threaded 1km² clusters | Explicit client reconnect/loading screen on crossing | No public CCU-per-cluster figure | Strongest primary source (lead architect's 2016 talk) of the five, but pre-launch — no later update found |
| **Ashes of Creation** | Variable-size "dynamic gridding" workers (500m–5000m) | N/A | 8–10k/50k CCU **targets** (not demonstrated) | Weakest sourcing — all figures trace to the CEO's own interviews via fan wiki; still Alpha |

**Pattern across all of them**: nobody builds for "infinite" as a goal. Each system exists to solve one named failure mode — WoW: dead zones / launch crowding; EVE: fleet-fight lag; GW2: overflow queues. "Feels unlimited" is the emergent player perception, not the engineering target. Useful for how we frame this internally: build for OpenHL's specific failure modes (empty zones, launch-day courtyard crowding, group cohesion), not for "scale" as an abstract goal.

**Negative finding worth keeping**: WoW's answer to "who owns the canonical world boss across layers" is to *not* have one — each layer runs its own independent timer. Nobody has solved true cross-shard canonical shared state at the population-layering level; they've all designed around needing it.

---

## 2. Partitioning recommendation for OpenHL

OpenHL's four named spaces (castle, town, overland, dungeons) don't all want the same pattern — and the case studies back that up:

- **Dungeons → instance servers.** Spin up per party, tear down on exit. This is the simplest, most battle-tested pattern in the industry (every themepark MMO dungeon finder). No debate here.
- **Overland → fixed zone/region servers, EVE-style.** A large outdoor area partitions naturally by geography; EVE stayed single-process-per-solar-system because population per region is naturally sparse. One process owns one geographic chunk; players "jump" at natural chokepoints (loading screens, floo points, cart rides) the same way EVE players jump stargates.
- **Castle/town → zone server *with layering held in reserve*.** Layering (WoW/GW2) is explicitly a population-overflow tool, not a baseline architecture — both companies only introduced it to fix crowding, never shipped it as day-one default everywhere. A real Blizzard engineer's own words: "a layer is actually just sharding with a lot of sticky tape" — i.e., layering is not a different architecture, it's a zone-server plus an entry-time router plus client-side invisibility rules. **[INFERENCE]** This means we can ship static zone ownership for castle/town now and bolt on layering later without a rewrite, if and only if a specific hub gets crowded.

**Routing.** EVE's model (routing = pure topology, free) only works because the world graph has sparse, well-defined transition points — which matches OpenHL's zone structure (castle/town/overland/dungeon connected by loading-screen-style transitions). Recommendation: **one worker/process per zone, route a connecting client to whichever process currently owns the zone they're entering.** No weighted-score matchmaking needed at our scale (that's a GW2/WoW answer to *population* crowding across *parallel copies* of the same zone — we don't have parallel copies, we have one process per zone).

**Handoff.** This is the one place where the Rust-ecosystem research directly constrains the design: **[CONFIRMED, not assumption]** neither lightyear nor bevy_replicon supports multi-process authority transfer or live entity migration between server processes — both are single-authoritative-server-process libraries. The real-world precedent (Bevygap, a shipped lightyear+Edgegap project) confirms the only pattern that exists in this ecosystem today: an external matchmaker assigns a client to exactly one server process, and a zone change is a **disconnect-and-reconnect**, not a live migration. Concretely:

1. Client approaches a zone boundary.
2. A lightweight gateway/matchmaker service (Quinn/QUIC termination + a thin Rust/Tokio router, i.e., the Bevygap shape) looks up or spins up the process owning the destination zone.
3. Server A flushes final character/inventory state to Postgres and marks it checked-in.
4. Client reconnects (fresh lightyear session) to server B, which checks the state back out.
5. QUIC connection migration can smooth the network-layer part of this (same Connection ID surviving a path change) but does **not** solve the application-level handoff — that's still our own checkout/checkin logic.

**[INFERENCE, not sourced anywhere]** A "pre-connect" refinement — server A predicts an imminent crossing from position+velocity and proactively requests a session token for zone B so the client's second connection establishes in the background before the visible crossing — is a plausible design synthesized from two separately-confirmed pieces (pre-issued zone tokens + QUIC migration), not something any shipped MMO is documented doing exactly this way. Worth prototyping, not worth over-architecting around up front.

**Dupe-prevention discipline (directly reusable, high confidence).** Hypixel's own postmortem on "The Pit" gold-standard dupe gives the generalizable rule: a dupe happens the instant an item/currency can exist in **two places of record simultaneously** (their case: server memory vs. DB, because persistence was event-triggered, not transactional). The fix generalizes directly to our zone handoff: a character or item must be in exactly one of two states at any instant — (a) checked out and live-authoritative on exactly one zone process, with its DB row locked/marked "do not trust," or (b) checked in and authoritative in Postgres with no process holding a live copy. Zone A must flush-and-mark-checked-in **before** zone B is permitted to check out — never the reverse, never both-at-once.

---

## 3. Unified economy design

**Single relational DB as source of truth (EVE's model, not New World's).** EVE's own stated rationale (CCP, "Infinite Space"): a single Postgres-equivalent DB with stored procedures, no triggers, no foreign keys, mixed isolation levels, is a deliberate *simplicity* win over sharding the database — "no need to replicate data between databases, nor move characters and belongings between sharded databases." This is the directly applicable precedent for OpenHL's economy goal (New World's DynamoDB-for-raw-write-throughput model is a better fit for position/movement sync, which we're already solving via lightyear, not for economic correctness).

**[INFERENCE]** Concretely: graduate from SQLite to Postgres as the one source of truth for characters/inventory/currency. Zone servers are stateless with respect to that data — fetch on checkout, write-through on every mutating action, never persist independently. This is the natural reading of the EVE precedent, not something a primary source states verbatim for a Rust stack.

**Atomicity within a server, not just across the handoff boundary.** New World's own 2021 incidents are the cautionary tale here (press-sourced, not an Amazon postmortem, but well corroborated): a town-upgrade dupe existed because the gold debit and its effect were two separate writes, not one atomic transaction — starting the upgrade then disconnecting let the debit apply without the effect ever completing, repeatably. Rule: every currency/item mutation is one atomic Postgres transaction wrapping both the balance change and its effect, full stop.

**Audit trail.** EVE's wallet journal (ESI API) pairs every transfer as two linked journal entries (debit + credit) sharing a transaction ID, with a documented gotcha: naive dedup on transaction ID alone is insufficient because both parties share it — dedup needs transaction ID *plus* party. **[INFERENCE]** A single `ledger_entries` table with an idempotency key, written inside the same transaction as the balance mutation, gives us both the audit trail and dupe-rejection (reject if the idempotency key already exists) for free.

**Auction house / cross-zone trading as its own service, decoupled from zone tick loops.** EVE's market is the best-documented precedent *at the API-exposure level* (CREST/ESI — bulk, paginated, cache-TTL-aligned reads; CCP's own fix for a request-storm was replacing many fine-grained per-item queries with one bulk "all orders in region" endpoint). **Caveat, flagged honestly**: CCP's *internal* matching-engine implementation is not publicly documented — only the external read API is. Treat "EVE's market is gold-standard documented" as true only at the API layer. Recommendation: implement the auction house as its own Postgres-backed service (e.g., `market_orders` keyed by region/item), read-heavy traffic served via bulk paginated queries with a short cache TTL, zone servers never hold auction state themselves — just call in to list/fulfill.

**Cross-zone delivery (mail, async events) → NATS/JetStream.** Bevygap (the closest real analog to our stack) independently converged on NATS as its internal bus — moderately strong corroboration, though not an economy-specific case study. **[INFERENCE]** Threshold for when to add a broker vs. direct DB writes: use direct Postgres transactions for anything strongly consistent and local to one write (a zone server debiting one character for one purchase, EVE's model); add NATS specifically where "which process needs to know about this" is dynamic/session-dependent (player X mails player Y, who's on a different zone server right now) or where the producer shouldn't block on the consumer being online. JetStream specifically (not Core NATS) for anything economy-related, since its durable streams + dedup support the idempotency discipline above; Core NATS pub/sub is fine for low-stakes fan-out like "a world event occurred."

**Caching.** Read-through + write-through Redis/Valkey in front of Postgres for character/inventory hot reads (populate on login-checkout, invalidate on handoff-checkin). **Explicitly avoid write-behind** (cache-first, async-flush) for currency/inventory — it reintroduces exactly the Hypixel two-places-of-truth failure mode.

---

## 4. Rust/lightyear fit

**Gateway: yes, build one, keep it thin.** Confirmed from both libraries' own docs: neither lightyear nor bevy_replicon has any multi-server concept — both are explicitly single-authoritative-process designs. The established community pattern (Bevygap) is Quinn (QUIC, connection migration enabled) terminating client connections, in front of N independent lightyear zone-server processes, with a small custom Rust/Tokio matchmaker plus NATS as the internal bus deciding routing — not an off-the-shelf gateway crate (Quilkin exists but is Agones/Kubernetes-oriented and likely overkill before we're on Kubernetes).

**AOI / interest management.** No Rust-native AOI crate exists beyond lightyear's own `Room` primitive. The actionable, zero-new-dependency upgrade: make rooms finer-grained and give each player membership in their current cell's room *and* immediate neighbor rooms (a grid/neighbor-overlap pattern, conceptually between Source engine's precomputed PVS and SpatialOS's dynamic QBI) — this is "build it on existing primitives," not "adopt a library."

**Bandwidth is very likely the first real ceiling, not CPU/physics.** **[CONFIRMED finding, high confidence]** our own measured ~7–9 KB/s per client @ 30Hz is already the same order of magnitude as Overwatch's heavily hand-optimized ~12.6 KB/s/player (10-player arena shooter, far more aggressive compression than our current room-filtering-only approach). Avian3d's BVH broad-phase (10x improvement at 40,000 static colliders) and sleeping islands suggest our ~6,000-static-body courtyard is comfortably inside avian3d's documented envelope for *static* geometry — but no benchmark exists for many *dynamic* bodies (players/NPCs), which is a real gap.

**Bandwidth-reduction levers, in order of expected payoff (Gaffer on Games, cited hard numbers):**
1. Tiered/neighbor-ring rooms using lightyear's **already-documented, already-available** priority-based bandwidth capping + snapshot interpolation — zero new engineering, confirmed present today.
2. Quantization: quaternion 128→29 bits ("smallest three" technique), position 96→50 bits — implementable in our own component definitions before lightyear serializes via postcard, no upstream dependency.
3. Update-rate LOD for distant entities: 60→10Hz cuts bandwidth ~5.8x with Hermite interpolation to hide it.
4. Delta-vs-acknowledged-baseline compression — Gaffer's single biggest lever (~18x on top of quantization) — **but explicitly not confirmed present in lightyear's docs.** This is the most consequential open question in the whole netcode research pass: if lightyear doesn't have it, building it is a materially larger lift than 1–3 above, and should be the last thing we reach for, not the first.

**Database layer.** sqlx vs tokio-postgres has a real, documented, *unresolved* controversy: one GitHub issue (sqlx#2436) reports a 70–150x performance gap in one workload, closed "not planned" without a clear root cause; a separate forum benchmark shows only ~2x. **[FLAG — do not trust either number blind]** this needs to be benchmarked against OpenHL's own actual query patterns once the Postgres `Repo` implementation exists, not decided from general benchmarks. Recommendation: prototype with sqlx first for the compile-time-checked-query DX win (our `Repo` trait already abstracts this), drop to tokio-postgres+deadpool only if we reproduce a measurable regression like #2436.

**No public CCU-per-process benchmark exists anywhere** for Bevy or lightyear specifically. Every capacity number anyone could give you right now is an assumption, not a citation.

---

## 5. AWS staged cost plan

All figures us-east-1, compiled Oct 2026, mostly from third-party pricing aggregators (Vantage.sh, economize.cloud) cross-checked against AWS's own static pages where those rendered. **[Flagged where noted]** figures that are genuinely uncertain.

### Stage 0 — Launch, ~$200/month budget
- 1–2 zone-server processes on Graviton (c7g.large, **$0.073/hr ≈ $53/mo** each; or m7g.large at **$0.0816/hr ≈ $60/mo** if more RAM-bound) — Graviton is ~14–23% cheaper than x86 equivalents at identical vCPU/RAM, with no sourced ARM/Rust toolchain gotchas found (itself a minor gap — nobody's written that post yet).
- Self-hosted Postgres on a small shared/idle instance rather than RDS at this stage — **[INFERENCE]** materially cheaper than even db.t4g.micro RDS ($21.90/mo) once you count otherwise-idle compute, at the cost of hand-rolled backups. Acceptable trade for a 1–3 person pre-revenue team for a short period.
- Skip NLB/Global Accelerator entirely — hand clients a direct zone-server IP:port. At this scale the $16–18/mo fixed LB fee is a worse use of a $200 budget than just not having it. Reserve a cheap HTTP endpoint for the auth/matchmaker API only.
- Egress: at our measured 7–9 KB/s/client @ 30Hz, cost is **$1.63–2.10 per average-CCU-month** (worked arithmetic, cross-checked against two independent vendor case studies landing in the same range — Gameye ~$1.51/CCU-mo, Kinematic Soup ~$3.16/MACCU-mo for a less-optimized profile). For a launch-scale handful of concurrent players this is single-digit dollars.
- **Net**: 1–2 zone servers + a shared DB box + minimal egress comfortably fits inside $200/month with room for the matchmaker/gateway process.

### Stage 1 — ~1,000 CCU
- Move to RDS (db.r7g.large, **$0.36/hr ≈ $263/mo** single-AZ; Multi-AZ is exactly 2x) once real player data (accounts, purchases, progression) exists — **[INFERENCE]** the switch trigger is operational-risk, not a hard CCU number, but 1,000 CCU is realistically where DB babysitting starts competing with the same 1–3 people's time needed elsewhere.
- Egress at 1,000 average CCU: **~$1,630–2,100/month** at the $0.09/GB tier (the single largest line item at this stage, confirmed by the Gameye 1,000-CCU case study landing at ~$1,507/mo for a comparable profile).
- Zone-server fleet scales out geographically (still single-region) — several c7g.large/xlarge instances. Spot instances are **not** appropriate here for any process holding live zone state (2-minute reclaim notice); reserve Spot only for interruptible/recreatable workloads like instanced dungeon servers.
- Consider a 1-year Compute Savings Plan (27–36% off on-demand) once the baseline fleet size is predictable.
- **[ASSUMPTION — no public benchmark exists]** players-per-zone-server at this stage must come from our own load testing, not a borrowed number.

### Stage 2 — ~10,000 CCU
- This is the stage where an Auto Scaling Group + a real matchmaker/router becomes worth the engineering investment — both the AWS cost research and the netcode research converge on this inflection point independently.
- NLB ($0.0225/hr + per-NLCU) or Global Accelerator (if the playerbase is now meaningfully multi-region — $0.025/hr fixed + DT-Premium per-GB, AWS's own GameTech blog claims "as much as 60%" latency/jitter improvement, no CCU threshold stated in their own material) becomes justified — **[INFERENCE]** this is reasoning from the pricing structure and AWS's stated use cases, not a sourced AWS recommendation with a number attached.
- Egress scales roughly linearly: **~$16,300–21,000/month** at 10,000 average CCU (same $1.63–2.10/CCU-month rate, with a slight discount as aggregate volume crosses into the $0.085/GB second tier).
- GameLift Anywhere becomes worth evaluating here — **not** standard managed GameLift (that's for Unity/Unreal-certified SDKs), but Anywhere specifically, since it charges only $0.0012/session + $0.000011/connection-minute on top of compute we're already running ourselves, with no EC2 markup. **[Flagged gap]** no case study of a non-Unity/Unreal custom-engine team using Anywhere was found — the value-add here is the managed session-placement/fleet-health control plane, not cost savings, and is an engineering-time tradeoff against building our own orchestrator.

### Stage 3 — 100k+ CCU
- Multi-region becomes a hard latency requirement, not just a nice-to-have, at this scale per the task's own framing — this is the point Global Accelerator / custom routing and a real multi-region matchmaker stop being optional.
- Egress: **~$160,000–210,000/month** at the raw per-CCU rate, dropping somewhat as volume crosses further into the $0.07/GB and $0.05/GB tiers (150+ TB/month) — at this point egress optimization (the bandwidth-reduction levers in §4) stops being a nice-to-have and becomes the dominant cost lever, the same way it was for Kinematic Soup's 6x-compression case study (~$1,580/mo → ~$263/mo for the same load).
- RDS Multi-AZ, read replicas, and Compute/EC2 Instance Savings Plans (3-year terms reach 55–72% off on-demand) all become worth the commitment once load is this predictable.
- **[ASSUMPTION]** Every players-per-server-process number in this entire cost plan compounds the Stage 1 assumption — there is no publicly documented Bevy/lightyear CCU-per-core figure at any scale. The actual ceiling and actual per-stage server count must come from our own instrumentation, not from this document.

---

## 6. Risks

- **No public capacity benchmark exists for our exact stack (Bevy + lightyear + avian3d) at any scale.** Every CCU-per-server number anywhere in this report is directly or indirectly an assumption. This is the single largest planning risk — we are extrapolating from Overwatch, EVE, and VALORANT, none of which run our engine.
- **Delta compression — the single biggest bandwidth lever (~18x) — is not confirmed to exist in lightyear.** If it doesn't, closing that gap ourselves is a materially bigger lift than the other three levers combined, and bandwidth (not CPU) is already our most likely first ceiling.
- **sqlx vs tokio-postgres has a real, unresolved 70–150x-vs-2x discrepancy in the wild.** Betting the economy service's DB layer on the wrong one without benchmarking our own query shapes first could be a silent, large performance trap.
- **Dynamic, elastic server meshing (CIG's full vision) is a multi-year, large-team-scale goal** — Star Citizen's own 2021 target for static meshing alone slipped ~2 years with a well-funded studio. We should not aim for anything beyond static-partition-with-handoff (closer to New World/Albion) at our team size.
- **Cross-shard/cross-process consistency for NPC schedules and proximity voice chat has essentially zero public precedent** — every shipped game studied sidesteps this rather than solving it generally (WoW's independent per-layer boss timers being the clearest example). We should expect to be doing original engineering here, not adapting a known pattern.
- **Dupe-class bugs are the most concretely dangerous failure mode in this whole design**, not a theoretical one — both Hypixel's and New World's real incidents came from exactly the "two places of record" and "non-atomic debit+effect" failure modes our own handoff and economy design must defend against by construction.
- **AWS egress is the cost line that scales hardest and least forgivingly** — it goes from single digits at launch to ~$160–210k/month at 100k CCU on the current unoptimized bandwidth profile, before any of the compression levers in §4 are applied. Underinvesting in bandwidth reduction early compounds expensively later.
- Several figures in the cost research have source conflicts or low confidence that should be re-verified before being used in a real budget: db.t4g.small's exact hourly rate (two sources disagree), the GameLift-vs-EC2 ~27% markup (single secondhand data point, primary source blocked the fetch), and all Graviton/ARM-for-Rust-games claims (no technical source found either confirming or denying toolchain issues).

---

## 7. Minimum first step to build now

**[INFERENCE — this is our call, not sourced from any case study]** Given everything above, the smallest concrete thing that de-risks the most unknowns at once:

**Stand up two lightyear zone-server processes (not one) behind a minimal hand-rolled gateway, and force a real disconnect/reconnect handoff between them, backed by the checkout/checkin discipline in §2–3 against our existing SQLite `Repo`.**

This is deliberately smaller than "build the matchmaker" or "migrate to Postgres" — it's the single piece of plumbing that every later stage depends on and that nothing in our current single-process setup has ever exercised:

1. A trivial gateway: on connect, look up (hardcode, for now) which of the two processes owns the player's current zone, hand back that IP:port.
2. Implement the explicit checkout/checkin sequence from §2 through the existing `Repo` trait — zone A flush-and-mark-checked-in, then and only then zone B checks out — even against SQLite, even with just one test character.
3. Instrument the handoff: measure actual reconnect latency, and measure our actual bandwidth split between transform data (where quantization helps) and event/RPC data (where it doesn't) — this closes the single biggest measurement gap flagged in the netcode research (we don't know this breakdown for our own traffic yet).
4. Only after that works end-to-end: decide whether Postgres, NATS, and a real matchmaker are needed next, informed by what #3 actually shows rather than by the numbers in this report.

Everything else in this document — the AWS cost stages, the economy service, the AOI tiering — is sequenced *after* this, because none of it can be validated against our own stack until this one seam (one process handing a live character to another) actually exists and has been measured once.

---

*Sources: five parallel research passes (case studies pt.1 — WoW/EVE/GW2; case studies pt.2 — New World/SpatialOS/Star Citizen/Albion/Ashes of Creation; Rust netcode ecosystem & capacity; zone partitioning & economy patterns; AWS cost plan), each with full inline citations and per-claim confidence/gap flags in the original notes.*
