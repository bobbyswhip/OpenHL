//! NPC life tunables (population scheduling, steering, conversation groups and grid navigation)
//! in one documented place: the `npc.*` properties (docs/properties/npc.md, generated; overridable
//! from `server.toml`, plugins and `/prop set`; docs/design/plugins.md §12). New tunables for
//! `population.rs` / `nav.rs` go here, not inline. Read them with `.get()` (an atomic load for
//! scalars: fine per body per tick).
//!
//! Units: metres, radians and search expansions. Values come from HL's own numbers where one
//! exists; otherwise from the headless W01/W02 runs recorded in docs/design/polish-ledger.md.

shared::tunables! {
    prefix = "npc";

    // --- Steering: when a body counts as having reached a path waypoint ---

    /// Flat distance at which a mid-path waypoint is reached.
    #[prop(unit = "m", min = 0.05, max = 5.0)]
    pub static WAYPOINT_REACH: f32 = 0.7;
    /// ... the path's last waypoint.
    #[prop(unit = "m", min = 0.05, max = 5.0)]
    pub static WAYPOINT_REACH_LAST: f32 = 0.5;
    /// ... a waypoint whose next leg is a stair flight. Tight so a switchback landing isn't cut
    /// and the body doesn't start up the wrong flight (polish ledger v7: 24 stalls to 3).
    #[prop(unit = "m", min = 0.05, max = 5.0)]
    pub static WAYPOINT_REACH_STAIRS: f32 = 0.3;
    /// A next leg rising or dropping more than this counts as a stair flight.
    #[prop(unit = "m", min = 0.05, max = 5.0)]
    pub static STAIR_LEG_RISE: f32 = 0.5;
    /// A waypoint more than this above or below the feet is on another storey: not reached.
    #[prop(unit = "m", min = 0.1, max = 10.0)]
    pub static WAYPOINT_SAME_STOREY: f32 = 1.2;
    /// Stall diagnostics: how far ahead the body's capsule is swept toward its waypoint.
    #[prop(unit = "m", min = 0.05, max = 5.0)]
    pub static STALL_PROBE: f32 = 0.4;

    // --- Conversation groups (W02) ---

    /// Bodies within this of each other form one standing conversation (also: an NPC with
    /// company this close talks instead of looking around).
    #[prop(unit = "m", min = 0.5, max = 10.0)]
    pub static TALK_GROUP: f32 = 2.5;
    /// A joiner stands this far from the person it joins.
    #[prop(unit = "m", min = 0.3, max = 5.0)]
    pub static JOIN_DISTANCE: f32 = 1.1;
    /// ... and at least this far from anyone else already there.
    #[prop(unit = "m", min = 0.1, max = 5.0)]
    pub static JOIN_CLEARANCE: f32 = 0.9;
    /// Turns around the partner tried for the joiner's spot, in order (from its arrival side).
    #[prop(unit = "deg")]
    pub static JOIN_ANGLES_DEG: Vec<f32> = vec![0.0, 60.0, -60.0, 120.0, -120.0];
    /// A talker whose group's middle is closer than this keeps its facing.
    #[prop(unit = "m", min = 0.0, max = 5.0)]
    pub static TALK_FACE_MIN: f32 = 0.15;
    /// A talker re-faces only when the circle's direction moved by more than this; hysteresis
    /// against twitching as members come and go.
    #[prop(unit = "rad", min = 0.0, max = 3.2)]
    pub static TALK_FACE_HYSTERESIS: f32 = 0.2;

    // --- Walking together (W02) ---

    /// Friends (one clique) walking to the same place within this of each other walk as a
    /// group: everyone walks (no jogging off alone) and whoever gets ahead waits.
    #[prop(unit = "m", min = 0.0, max = 30.0)]
    pub static WALK_GROUP_RANGE: f32 = 8.0;
    /// A group member this much nearer the goal than the furthest-behind friend waits for them.
    #[prop(unit = "m", min = 0.2, max = 10.0)]
    pub static WALK_GROUP_LEAD: f32 = 1.5;
    /// Friends walking together walk side by side this far apart (a pair ±half of it), aiming off
    /// the path to either side between waypoints and closing up near each waypoint (doorways,
    /// stair feet) so nobody misses one (docs/design/living-npcs.md).
    #[prop(unit = "m", min = 0.0, max = 3.0)]
    pub static WALK_GROUP_SPACING: f32 = 0.6;
    /// ... the side offset is dropped this close to a waypoint.
    #[prop(unit = "m", min = 0.2, max = 10.0)]
    pub static WALK_GROUP_CLOSE_UP_M: f32 = 1.6;

    // --- Grid navigation (nav.rs) ---

    /// A search whose best node is this close to the goal ...
    #[prop(unit = "m", min = 0.1, max = 20.0)]
    pub static NAV_NEAR_GOAL: f32 = 1.5;
    /// ... and hasn't improved for this many expansions stops early (an indoor goal just past a
    /// doorway used to burn the whole budget).
    #[prop(unit = "expansions", min = 10.0, max = 100000.0)]
    pub static NAV_NEAR_STALL: usize = 2_000;

    // --- Population (population.rs) ---

    /// Bodies appear this close to a player (and go back to virtual beyond `npc.disembody_m`).
    #[prop(unit = "m", min = 5.0, max = 500.0)]
    pub static EMBODY_M: f32 = 45.0;
    /// Embodied characters dissolve back to virtual beyond this from every player.
    #[prop(unit = "m", min = 5.0, max = 500.0)]
    pub static DISEMBODY_M: f32 = 60.0;
    /// Straight-line speed of the virtual (unseen) walk; a walk slowed by corners...
    #[prop(unit = "m/s", min = 0.1, max = 20.0)]
    pub static VIRTUAL_SPEED: f32 = 1.2;
    /// ...but nobody unseen takes longer than this (real s) to get where the schedule wants them
    /// (HL warps unseen characters the same way).
    #[prop(unit = "s", min = 1.0, max = 3600.0)]
    pub static VIRTUAL_MAX_SECS: f32 = 45.0;
    /// Students are in bed (absent) before this game time (HHMM).
    #[prop(unit = "hhmm", min = 0.0, max = 2359.0)]
    pub static WAKE: u16 = 700;
    /// ...and after this game time (HHMM).
    #[prop(unit = "hhmm", min = 0.0, max = 2359.0)]
    pub static BEDTIME: u16 = 2130;
    /// A crowd row (HL `SeatFillerSchedule`) fills when a player is within its `FillDistance`,
    /// clamped to at least this...
    #[prop(unit = "m", min = 1.0, max = 500.0)]
    pub static FILL_MIN_M: f32 = 18.0;
    /// ...and at most this.
    #[prop(unit = "m", min = 1.0, max = 500.0)]
    pub static FILL_MAX_M: f32 = 45.0;
    /// A crowd row a player has in plain view fills from this far instead (past the 40 m a client
    /// draws NPCs to), and is emptied past 1.25 x this: HL's own 20 m put a crowd down, and took it
    /// away again at 25 m, in front of the player. Rows behind walls keep their `FillDistance`.
    #[prop(unit = "m", min = 1.0, max = 500.0)]
    pub static FILL_SEEN_M: f32 = 48.0;
    /// A filled crowd row nobody is near or looking at any more is kept this long before it is
    /// emptied (a player pacing around a corner does not respawn it each time).
    #[prop(unit = "s", min = 0.0, max = 600.0)]
    pub static CROWD_LINGER_SECS: f32 = 20.0;
    /// A crowd member that should go (hours over, row lingered out) stays while a player within
    /// this has it in plain view.
    #[prop(unit = "m", min = 0.0, max = 500.0)]
    pub static WATCHED_M: f32 = 45.0;
    /// Speed of drifting ghosts.
    #[prop(unit = "m/s", min = 0.0, max = 20.0)]
    pub static GHOST_SPEED: f32 = 0.7;
    /// Share of a free-time crowd row's standing members who stroll: they hold a station for a
    /// while, then walk to another free station of their place (HL's seat fillers hop stations,
    /// so a village street has people on the move). 0 = every crowd member stays put.
    #[prop(min = 0.0, max = 1.0)]
    pub static CROWD_STROLL_SHARE: f32 = 0.5;
    /// A strolling crowd member's walking speed.
    #[prop(unit = "m/s", min = 0.1, max = 5.0)]
    pub static CROWD_STROLL_SPEED: f32 = 1.35;
    /// How long a stroller stays at a station before moving on (shortest; each member adds up
    /// to the same again, from its id).
    #[prop(unit = "s", min = 1.0, max = 3600.0)]
    pub static CROWD_STROLL_DWELL_SECS: f32 = 10.0;
    /// Stations a stroller walks to: at least this far...
    #[prop(unit = "m", min = 0.5, max = 200.0)]
    pub static CROWD_STROLL_MIN_M: f32 = 4.0;
    /// ...and at most this far (straight, checked clear and on the ground).
    #[prop(unit = "m", min = 1.0, max = 200.0)]
    pub static CROWD_STROLL_MAX_M: f32 = 28.0;
    /// Share of strollers' walks taken with a companion (the nearest crowd member standing
    /// within `npc.crowd_pair_reach`): the two walk side by side to the new place and stand there talking, facing
    /// each other (docs/design/living-npcs.md). 0 = everyone strolls alone.
    #[prop(min = 0.0, max = 1.0)]
    pub static CROWD_PAIR_SHARE: f32 = 0.6;
    /// How far apart a strolling pair walks and then stands.
    #[prop(unit = "m", min = 0.4, max = 3.0)]
    pub static CROWD_PAIR_GAP: f32 = 1.0;
    /// A companion is only taken along from within this of the stroller.
    #[prop(unit = "m", min = 0.5, max = 10.0)]
    pub static CROWD_PAIR_REACH: f32 = 4.0;
    /// A crowd row whose place's station markers haven't loaded yet waits this long for them before
    /// filling without (its members would otherwise stand in circles at a table they never sit at).
    #[prop(unit = "s", min = 0.0, max = 300.0)]
    pub static CROWD_STATION_WAIT_SECS: f32 = 20.0;
    // --- Students' day (docs/design/npc-schedules.md "Free time from HL's student places") ---

    /// A student's free-time place (HL's student seat-filler rows) is held this long before the
    /// friends move on; each clique starts its blocks at its own offset, so someone is always on the
    /// move and nobody migrates in a wave on the hour.
    #[prop(unit = "min", min = 15.0, max = 1440.0)]
    pub static FREE_BLOCK_MINS: u16 = 120;
    /// Students go to bed up to this long before `npc.bedtime` (per clique), and arrive in their
    /// common room over the same spread before it; they get up up to this long after `npc.wake`.
    #[prop(unit = "min", min = 0.0, max = 180.0)]
    pub static BED_STAGGER_MINS: u16 = 45;
    /// Share of Year 3+ cliques that spend a free block in Hogsmeade at weekends (HL's student
    /// places there: `HM_BroomShopping`, `HM_Zonkos`, ...), 10:00-17:00. 0 = nobody goes.
    #[prop(min = 0.0, max = 1.0)]
    pub static VILLAGE_SHARE: f32 = 0.2;

    // --- Weather and reactions ---

    /// Rain (0-1, `weather.rain`) at or above this sends students' free time indoors (outdoor places
    /// leave the pool) and thins outdoor crowds. HL's light rain blends toward 0.35, a storm to 1.
    /// 1.01 = nobody reacts to rain.
    #[prop(min = 0.0, max = 1.01)]
    pub static RAIN_SHELTER: f32 = 0.2;
    /// At full rain an outdoor seat-filler row keeps `1 - rain_thin` of HL's count (indoor rows in
    /// Hogsmeade gain half of that share); strollers walk up to this much faster.
    #[prop(min = 0.0, max = 1.0)]
    pub static RAIN_THIN: f32 = 0.6;
    /// Standing NPCs this close to a spell's impact (or inside a cone spell) clear the area.
    #[prop(unit = "m", min = 0.0, max = 20.0)]
    pub static SPELL_CLEAR_M: f32 = 4.0;
    /// ... stepping back to this far from it, facing it ...
    #[prop(unit = "m", min = 0.5, max = 20.0)]
    pub static SPELL_STEP_M: f32 = 5.5;
    /// ... for this long before going back to what they were doing.
    #[prop(unit = "s", min = 0.5, max = 120.0)]
    pub static SPELL_REACT_SECS: f32 = 7.0;
    /// Round 2 (protocol 0033): a startled NPC first holds still this long under one of HL's
    /// `DragonFight_React_*` reaction clips (their first beat: the start, the cower) before it
    /// steps back. `OPENHL_NPC_REACT_CLIPS=0` skips the clip and steps back at once (round 1).
    #[prop(unit = "s", min = 0.0, max = 10.0)]
    pub static SPELL_FLINCH_SECS: f32 = 1.6;

    // --- The Grand Staircase's flying stairs (rc94, `crate::npc_stairs`) ---

    /// An NPC (not a ghost) whose feet come this close to a flight's walkable parts builds it, as
    /// HL's trigger does for any pawn; walkers wait this far out for it to stand. Spawn and idle
    /// spots keep `stair_lead_m + 0.3` away from every flight, so standing NPCs never hold one.
    #[prop(unit = "m", min = 0.3, max = 6.0)]
    pub static STAIR_LEAD_M: f32 = 1.5;
    /// ... and holds it built while within this (an NPC on a flight always is).
    #[prop(unit = "m", min = 0.3, max = 8.0)]
    pub static STAIR_HOLD_M: f32 = 2.5;
    /// A walker waiting at a flight that has not stood up after this long re-plans.
    #[prop(unit = "s", min = 0.5, max = 60.0)]
    pub static STAIR_WAIT_SECS: f32 = 6.0;
    /// Strolling crowd members in the Grand Staircase whose straight walk is refused search the
    /// walkable grid for a path (up a flight to another landing): grid expansions per frame for all
    /// of them together (the named NPCs' own budget is separate). 0 = straight walks only (rc93).
    #[prop(min = 0.0, max = 20000.0)]
    pub static CROWD_PATH_BUDGET: u32 = 600;
    /// ... and at most this many expansions for one stroll (beyond: that station is given up).
    #[prop(min = 100.0, max = 80000.0)]
    pub static CROWD_PATH_MAX: u32 = 12000;

    /// The built-in timetable scheduler decides where every character goes. Set to `false` to let
    /// a scheduling plugin (`openhl-schedules`) drive them through NPC assignments; characters
    /// without an assignment then keep their last place.
    #[prop()]
    pub static NATIVE_SCHEDULER: bool = true;
}
