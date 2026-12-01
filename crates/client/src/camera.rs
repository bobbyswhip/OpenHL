//! Third-person over-the-shoulder camera and on-foot input for `openhl play`.
//!
//! Input (bevy_enhanced_input, context [`OnFoot`] on the local player):
//! WASD move (relative to camera yaw), mouse look, wheel zoom, Shift sprint,
//! Ctrl/CapsLock walk toggle, Space jump. The result is written to the player's
//! `shared::PlayerInput` once per frame in `PreUpdate`, before the fixed-tick
//! movement runs.
//!
//! The cursor is held (locked and hidden) whenever gameplay is live, as HL does: in game, the
//! window focused, no screen up (`InputBlocked`), no loading screen (`Playable`). It is released
//! while any of those is false and taken back by itself when they hold again — closing the Field
//! Guide or a map, or clicking / alt-tabbing back into the window, never needs an extra click
//! (owner play-test 2026-10-12, RC22: "camera controls should recover on game focus"). Esc with
//! no screen up releases the look until the next click (`openhl play` without HL's screens; with
//! them Esc opens the Field Guide, whose hold releases the cursor anyway). See [`cursor_grab`].
//!
//! When [`InputSource::Scripted`] is set (autotest), nothing here writes
//! `PlayerInput`; the camera follows the scripted yaw instead.

use avian3d::prelude::*;
use bevy::{
    prelude::*,
    transform::TransformSystems,
    window::{CursorGrabMode, CursorOptions, PrimaryWindow},
};
use bevy_enhanced_input::prelude::*;
use shared::{
    PlayerInput,
    flight::MountKind,
    movement::{FLOAT_HEIGHT, JOG_SPEED},
};

/// Radians per mouse count.
const LOOK_SENSITIVITY: f32 = 0.0025;
/// Pitch limits (negative = camera above, looking down).
const PITCH_MIN: f32 = -1.25;
const PITCH_MAX: f32 = 0.85;
const DIST_MIN: f32 = 1.2;
const DIST_MAX: f32 = 8.0;
const DIST_DEFAULT: f32 = 4.0;
/// Starting camera pitch; M3b flies level when the camera is here.
const DEFAULT_PITCH: f32 = -0.32;
/// Orbit pivot above the body origin (roughly shoulder height: feet + ~1.55 m).
const PIVOT_HEIGHT: f32 = 1.55 - FLOAT_HEIGHT;
/// Over-the-shoulder offset to the right.
const SHOULDER: f32 = 0.45;
/// Spring-arm probe radius and gap kept from walls.
const PROBE_RADIUS: f32 = 0.2;
/// How fast the arm extends again after a pull-in, m/s.
const ARM_RELAX_SPEED: f32 = 4.0;

pub struct PlayCameraPlugin;

impl Plugin for PlayCameraPlugin {
    fn build(&self, app: &mut App) {
        if !app.is_plugin_added::<crate::bindings::BindingsPlugin>() {
            app.add_plugins(crate::bindings::BindingsPlugin);
        }
        app.add_plugins(EnhancedInputPlugin)
            .add_systems(PreUpdate, rebind_on_foot)
            .add_input_context::<OnFoot>()
            .init_resource::<InputSource>()
            .init_resource::<WalkToggle>()
            .init_resource::<CursorHold>()
            .add_systems(Startup, spawn_camera)
            .add_systems(
                PreUpdate,
                // No movement / look input under the loading screen (crate::loadscreen).
                (cursor_grab, read_input.run_if(Playable::now))
                    .chain()
                    .after(EnhancedInputSystems::Apply),
            )
            .add_systems(PostUpdate, follow.before(TransformSystems::Propagate))
            .init_resource::<BaseFov>()
            .add_systems(PostUpdate, boost_fov.after(follow).before(TransformSystems::Propagate));
    }
}

/// The play camera's un-boosted vertical FOV (rad), equal to the live FOV whenever the broom boost's
/// dolly zoom ([`boost_fov`]) isn't widening it. Texture streaming and tier LOD read it through
/// [`streaming_fov`]. `None` before the first frame.
#[derive(Resource, Default, Clone, Copy, Debug)]
pub struct BaseFov(pub Option<f32>);

/// HL `BP_DollyZoom_Broom_Boost.FieldOfView` 83° — a UE (horizontal) FOV.
pub const BOOST_FOV_H_DEG: f32 = 83.0;
/// Ease half-life of the boost FOV in and out (s; `BP_Lag_Broom_Boost_New` speed 12/s ≈ 0.06 s is
/// the positional lag — the zoom uses a gentler 0.25 s so it reads as a dolly, not a cut).
const BOOST_FOV_HALFLIFE: f32 = 0.25;

/// `OPENHL_BOOST_FOV=0`: no broom boost / turbo dolly zoom (before rc94).
pub fn boost_fov_on() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_BOOST_FOV").is_ok_and(|v| v == "0"))
}

/// While the zoom has the play camera off its base: the boosted live FOV and the base (f32 bits;
/// live 0 = no zoom in effect). Atomics so the streaming / LOD readers need no new system params.
static ZOOM_LIVE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static ZOOM_BASE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// The FOV texture streaming and LOD should size by, given a camera projection's `fov`: the play
/// camera's base FOV while the boost zoom has widened it, else `fov` itself (bit for bit — any other
/// camera, and the play camera whenever it isn't zoomed). So demand and LOD never see the zoom.
pub fn streaming_fov(fov: f32) -> f32 {
    use std::sync::atomic::Ordering::Relaxed;
    let live = ZOOM_LIVE.load(Relaxed);
    if live != 0 && f32::from_bits(live) == fov { f32::from_bits(ZOOM_BASE.load(Relaxed)) } else { fov }
}

fn set_zoom(live: f32, base: f32) {
    use std::sync::atomic::Ordering::Relaxed;
    if (live - base).abs() > 1e-6 {
        ZOOM_BASE.store(base.to_bits(), Relaxed);
        ZOOM_LIVE.store(live.to_bits(), Relaxed);
    } else {
        ZOOM_LIVE.store(0, Relaxed);
    }
}

/// The vertical FOV (rad) that shows horizontal `h_deg` at `aspect` (width / height).
pub fn vertical_fov(h_deg: f32, aspect: f32) -> f32 {
    2.0 * ((h_deg.to_radians() * 0.5).tan() / aspect.max(0.1)).atan()
}

/// Broom boost / turbo: widen the play camera to HL's 83° (horizontal) and ease back after.
fn boost_fov(
    time: Res<Time>,
    mut base: ResMut<BaseFov>,
    player: Option<Single<&shared::Locomotion, With<LocalPlayer>>>,
    mut cams: Query<&mut Projection, With<OrbitCam>>,
) {
    let Ok(mut proj) = cams.single_mut() else { return };
    let Projection::Perspective(pp) = &mut *proj else { return };
    // The base follows the projection whenever the zoom isn't holding it off (a settings or cine
    // change of FOV at rest becomes the new base).
    let b = match base.0 {
        Some(b) if ZOOM_LIVE.load(std::sync::atomic::Ordering::Relaxed) != 0 => b,
        _ => pp.fov,
    };
    base.0 = Some(b);
    let boosting = boost_fov_on()
        && player.is_some_and(|l| l.mode == shared::flight::MoveMode::Broom && matches!(l.gait, shared::flight::BroomGait::Boost | shared::flight::BroomGait::Turbo));
    let want = if boosting { vertical_fov(BOOST_FOV_H_DEG, pp.aspect_ratio).max(b) } else { b };
    let k = 1.0 - 0.5f32.powf(time.delta_secs() / BOOST_FOV_HALFLIFE);
    let mut next = pp.fov + (want - pp.fov) * k;
    // Snap the last sliver back to the base exactly (bit-identical streaming input at rest).
    if !boosting && (next - b).abs() < 1e-4 {
        next = b;
    }
    if next != pp.fov {
        pp.fov = next;
    }
    set_zoom(pp.fov, b);
}

/// Where the local player's `PlayerInput` comes from.
#[derive(Resource, Default, Clone, Copy, PartialEq, Eq, Debug)]
pub enum InputSource {
    #[default]
    Live,
    /// Something else (the autotest) writes `PlayerInput`; don't grab the cursor.
    Scripted,
}

/// Scripted input: extra camera yaw (rad) around the scripted facing, for side
/// and front views of the player (bot `orbit` step).
#[derive(Resource, Default)]
pub struct ScriptCamOffset(pub f32);

/// Scripted input: camera arm length (m) and pitch (rad) overrides for screenshot framing (bot
/// `camarm <dist> <pitch°>` step; combat-feel test shots that frame both duelists from the side).
#[derive(Resource, Default)]
pub struct ScriptCamArm {
    pub dist: Option<f32>,
    pub pitch: Option<f32>,
}

/// M6: the body faces the camera until this real time (set by a cast).
#[derive(Resource, Default)]
pub struct AimHold(pub f32);

/// Walk toggle state (Ctrl / CapsLock flip it).
#[derive(Resource, Default)]
pub struct WalkToggle(pub bool);

/// The entity the camera follows and whose `PlayerInput` we write.
#[derive(Component)]
pub struct LocalPlayer;

/// Input context: on foot.
#[derive(Component)]
pub struct OnFoot;

#[derive(InputAction)]
#[action_output(Vec2)]
struct Move;
#[derive(InputAction)]
#[action_output(Vec2)]
struct Look;
#[derive(InputAction)]
#[action_output(Vec2)]
struct Zoom;
#[derive(InputAction)]
#[action_output(bool)]
struct Sprint;
#[derive(InputAction)]
#[action_output(bool)]
struct ToggleWalk;
#[derive(InputAction)]
#[action_output(bool)]
struct Jump;

/// Context + bindings to put on the local player entity (keys from `crate::bindings`; the right
/// Shift / Caps Lock stay as second keys while Sprint / Walk keep their defaults).
pub fn on_foot_controls() -> impl Bundle {
    use crate::bindings::Act;
    let b = crate::bindings::current();
    let alt = |a: Act, second: KeyCode| if b.key(a) == a.default_key() { second } else { b.key(a) };
    (
        OnFoot,
        actions!(OnFoot[
            (Action::<Move>::new(), Bindings::spawn(Cardinal::new(b.key(Act::Forward), b.key(Act::Left), b.key(Act::Back), b.key(Act::Right)))),
            (Action::<Look>::new(), bindings![Binding::mouse_motion()]),
            (Action::<Zoom>::new(), bindings![Binding::mouse_wheel()]),
            (Action::<Sprint>::new(), bindings![b.key(Act::Sprint), alt(Act::Sprint, KeyCode::ShiftRight)]),
            (Action::<ToggleWalk>::new(), bindings![b.key(Act::Walk), alt(Act::Walk, KeyCode::CapsLock)]),
            (Action::<Jump>::new(), bindings![b.key(Act::Jump)]),
        ]),
    )
}

/// F02: new key bindings re-bind the on-foot actions live.
fn rebind_on_foot(mut commands: Commands, b: Option<Res<crate::bindings::Bindings>>, q: Query<Entity, With<OnFoot>>) {
    let Some(b) = b else { return };
    if !b.is_changed() || b.is_added() {
        return;
    }
    for e in &q {
        if let Ok(mut ec) = commands.get_entity(e) {
            ec.despawn_related::<Actions<OnFoot>>();
        }
        commands.queue(move |w: &mut World| {
            if let Ok(mut ec) = w.get_entity_mut(e) {
                ec.insert(on_foot_controls());
            }
        });
    }
}

/// Orbit state; `yaw` is the camera yaw sent in `PlayerInput`.
#[derive(Component)]
pub struct OrbitCam {
    pub yaw: f32,
    pub pitch: f32,
    /// Wanted arm length (wheel).
    pub dist: f32,
    /// Arm length after collision pull-in, smoothed.
    pub arm: f32,
    /// The current (lift, arm multiplier, shoulder) framing, eased between modes.
    pub profile: Option<(f32, f32, f32)>,
    /// Flight (WP-FL6): the filtered pivot (HL's `LocationFilterHalflife` + look-ahead), the
    /// boost-lag stage behind it, and the boost lag's weight (eased in and out).
    pub fly_pivot: Option<Vec3>,
    pub boost_pivot: Vec3,
    pub boost_w: f32,
    /// On foot (polish camera-jitter pass): the filtered pivot, see [`foot_pivot`].
    pub foot_pivot: Option<Vec3>,
}

fn spawn_camera(mut commands: Commands) {
    commands.spawn((
        Camera3d::default(),
        OrbitCam {
            yaw: 0.0,
            pitch: DEFAULT_PITCH,
            dist: DIST_DEFAULT,
            arm: DIST_DEFAULT,
            profile: None,
            fly_pivot: None,
            boost_pivot: Vec3::ZERO,
            boost_w: 0.0,
            foot_pivot: None,
        },
        Transform::from_xyz(0.0, 2.0, 4.0),
    ));
}

/// Set by the player launcher (docs/design/launcher.md) while its menus, creator or loading
/// screen are up: the play camera then never grabs the cursor and writes no `PlayerInput`.
/// Absent (every other mode) = no effect.
#[derive(Resource, Default, Clone, Copy, PartialEq, Eq, Debug)]
pub struct InputBlocked(pub bool);

/// False while a loading screen holds the game (`crate::loadscreen`): no look / move input,
/// no cursor grab, bots and the first-run hints wait. Absent = no loading screen, no effect.
/// Separate from [`InputBlocked`], which the in-game panels toggle (closing one must never
/// release the loading screen's hold).
#[derive(Resource, Clone, Copy, PartialEq, Eq, Debug)]
pub struct Playable(pub bool);

impl Playable {
    /// Run condition / check: true unless a loading screen is holding the game.
    pub fn now(p: Option<Res<Playable>>) -> bool {
        p.is_none_or(|p| p.0)
    }
}

/// The cursor policy's memory ([`cursor_grab`]): why the look is released, the re-lock in
/// progress, and the last logged line.
#[derive(Resource, Default, Debug)]
pub struct CursorHold {
    /// Esc with no screen up released the look; the next click, a screen closing or the window
    /// regaining focus ends it.
    pub esc_released: bool,
    /// A lock is one frame away: the cursor was moved to the window centre this frame (a lock
    /// clips the OS cursor where it is; after a menu or an alt-tab that may be over another
    /// window, and the next click would land there and take the focus away again).
    centring: bool,
    prev_blocked: bool,
    prev_focused: bool,
    /// OS-side clip losses re-locked so far (Windows only; see [`os_clip_lost`]).
    pub relocks: u32,
    /// Clip losses within the last 2 s, when the last one was, and until when re-locking is
    /// suspended (3 losses in 2 s = something keeps clearing it; stop fighting for 5 s).
    relock_burst: u32,
    last_relock: f32,
    relock_paused_until: f32,
    /// A lock was requested last frame; if the cursor is still free this frame winit refused it.
    just_locked: bool,
    /// Consecutive refused locks (after 3 the retry backs off to once a second, with one WARN).
    fails: u32,
    frame: u32,
    last: Option<String>,
}

/// Holds the cursor (locked, hidden) while gameplay is live and releases it otherwise, every
/// frame; the state is logged (`cursor: ...`) whenever it changes.
///
/// Live = [`InputSource::Live`], [`crate::launcher::gameplay_active`] (InGame; the launcher's
/// menus, creator and loading screen are mouse-driven), [`Playable`] (no loading screen), the
/// window focused (winfocus.rs: the game never takes focus by itself) and no screen holding
/// input ([`InputBlocked`]: Field Guide, map, gear, vendor, chat, voice, the Alohomora dial, ...).
/// The player never has to click to get the look back: closing a screen or coming back to the
/// window re-locks by itself, as in HL. Before RC22 only a click locked and any release stuck
/// until the next click (owner play-test 2026-10-12: "camera control breaks", "controls should
/// recover on game focus"); the owner's log showed every Esc-menu close and every focus regain
/// (16 in 14 minutes, 1280x720 windowed) leaving the cursor free.
///
/// Esc with no screen up releases the look until the next click (`openhl play` without HL's
/// screens); under HL's screens the same Esc opens the Field Guide, whose hold releases the cursor
/// anyway, and the Esc that closes it counts as "a screen closing", not as a release.
///
/// Locking is two frames: the cursor is moved to the window centre first, then locked there, so
/// it is inside our window when the player clicks. On Windows the OS clip rectangle a lock relies
/// on can be dropped behind our back (another window briefly in the foreground, a notification,
/// a UAC prompt): [`os_clip_lost`] detects that each frame and the lock is re-applied, logged.
///
/// Under the player launcher `InputBlocked` alone was not enough (RC21): an in-game screen's key
/// toggle running under the menus released it, the player's next click on a menu locked the OS
/// cursor to one pixel and hid it, and nothing on the window could be clicked again; hence
/// `gameplay_active`. Capture-mode test windows never see any of this: they are never focused.
#[allow(clippy::too_many_arguments)]
fn cursor_grab(
    source: Res<InputSource>,
    blocked: Option<Res<InputBlocked>>,
    mouse: Res<ButtonInput<MouseButton>>,
    keys: Res<ButtonInput<KeyCode>>,
    mut cursor: Single<&mut CursorOptions, With<PrimaryWindow>>,
    loading: Option<Res<Playable>>,
    mut window: Single<&mut Window, With<PrimaryWindow>>,
    front: Option<Res<State<crate::launcher::GameState>>>,
    mut hold: ResMut<CursorHold>,
    time: Res<Time<Real>>,
) {
    let now = time.elapsed_secs();
    let blocked_now = blocked.is_some_and(|b| b.0);
    let focused = window.focused;
    let playable = Playable::now(loading);
    let in_game = crate::launcher::gameplay_active(front);
    let live = *source == InputSource::Live;
    // Esc with no screen up: release until the next click. (With HL's screens Esc opens the Field
    // Guide, which holds `InputBlocked` from the next frame; closing it clears this below.)
    if keys.just_pressed(KeyCode::Escape) && !blocked_now && in_game && playable {
        hold.esc_released = true;
    }
    if mouse.just_pressed(MouseButton::Left) || (hold.prev_blocked && !blocked_now) || (!hold.prev_focused && focused) {
        hold.esc_released = false;
    }
    hold.prev_blocked = blocked_now;
    hold.prev_focused = focused;
    let (want, why) = if !live {
        (false, "scripted input")
    } else if !in_game {
        (false, "launcher menus / creator / loading")
    } else if !playable {
        (false, "loading screen")
    } else if !focused {
        (false, "window unfocused")
    } else if blocked_now {
        (false, "a screen holds input (InputBlocked)")
    } else if hold.esc_released {
        (false, "Esc (click to take the look back)")
    } else {
        (true, "gameplay live")
    };
    hold.frame = hold.frame.wrapping_add(1);
    let locked = cursor.grab_mode != CursorGrabMode::None;
    if hold.just_locked {
        // Bevy reverts a grab mode winit refused (`attempt_grab`), so a free cursor now means the
        // lock failed.
        hold.just_locked = false;
        if locked {
            hold.fails = 0;
        } else {
            hold.fails += 1;
            if hold.fails == 3 {
                warn!("cursor: the window refused the cursor lock 3 times in a row; retrying once a second (focused {focused}, grab {:?})", cursor.grab_mode);
            }
        }
    }
    if want {
        if !locked {
            if hold.centring {
                // Frame 2: lock it there.
                cursor.grab_mode = CursorGrabMode::Locked;
                cursor.visible = false;
                hold.centring = false;
                hold.just_locked = true;
            } else if hold.fails < 3 || hold.frame.is_multiple_of(60) {
                // Frame 1: cursor to the window centre (bevy applies it this frame). After three
                // refused locks only once a second.
                let centre = Vec2::new(window.width(), window.height()) * 0.5;
                window.set_cursor_position(Some(centre));
                hold.centring = true;
            }
        } else {
            hold.centring = false;
            if now >= hold.relock_paused_until && os_clip_lost() {
                // The OS dropped our clip: release this frame, re-centre and re-lock over the next
                // two. (Bevy only re-applies a grab mode that changed.) The cursor stays hidden.
                hold.relocks += 1;
                hold.relock_burst = if now - hold.last_relock < 2.0 { hold.relock_burst + 1 } else { 1 };
                hold.last_relock = now;
                if hold.relocks <= 5 || hold.relocks.is_multiple_of(50) {
                    warn!("cursor: the OS cursor clip was lost while the look was locked (another window took the foreground for a moment?); re-locking ({} so far)", hold.relocks);
                }
                if hold.relock_burst >= 3 {
                    warn!("cursor: the clip was lost 3 times in 2 s; something keeps clearing it, leaving the lock alone for 5 s");
                    hold.relock_paused_until = now + 5.0;
                    hold.relock_burst = 0;
                } else {
                    cursor.grab_mode = CursorGrabMode::None;
                }
            }
        }
    } else {
        hold.centring = false;
        if locked {
            cursor.grab_mode = CursorGrabMode::None;
            cursor.visible = true;
        }
    }
    let line = format!(
        "cursor: look {} ({why}) | grab {:?} visible {} | focused {focused} in-game {in_game} playable {playable} screen-hold {blocked_now} esc-released {}",
        if want { "held" } else { "released" },
        cursor.grab_mode,
        cursor.visible,
        hold.esc_released
    );
    if hold.last.as_deref() != Some(line.as_str()) {
        info!("{line}");
        hold.last = Some(line);
    }
}

/// Windows: our lock is a 1x1 `ClipCursor` rectangle (winit 0.30's `Locked`); the OS clears the
/// clip whenever the foreground changes, with no event to us, and the hidden cursor then wanders
/// out of a windowed game while mouse look still works — until the next click lands on another
/// window and takes the focus away. True when the active clip is larger than a few pixels.
/// (Not under `cargo test`: a test process has no window and reads the desktop rectangle.)
#[cfg(all(windows, not(test)))]
fn os_clip_lost() -> bool {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::UI::WindowsAndMessaging::GetClipCursor;
    let mut r = RECT::default();
    // SAFETY: `r` is a valid, writable RECT for the duration of the call.
    if unsafe { GetClipCursor(&mut r) } == 0 {
        return false;
    }
    (r.right - r.left) > 4 || (r.bottom - r.top) > 4
}

#[cfg(any(not(windows), test))]
fn os_clip_lost() -> bool {
    false
}

/// Actions -> camera orbit + the player's `PlayerInput`.
#[allow(clippy::too_many_arguments)]
fn read_input(
    source: Res<InputSource>,
    mut walk: ResMut<WalkToggle>,
    cursor: Single<&CursorOptions, With<PrimaryWindow>>,
    mv: Single<&Action<Move>>,
    look: Single<&Action<Look>>,
    zoom: Single<&Action<Zoom>>,
    sprint: Single<&Action<Sprint>>,
    toggle: Single<&ActionEvents, With<Action<ToggleWalk>>>,
    jump: Single<&Action<Jump>>,
    cam: Single<&mut OrbitCam>,
    mut players: Query<&mut PlayerInput, With<LocalPlayer>>,
    keys: Res<ButtonInput<KeyCode>>,
    aim: Option<Res<AimHold>>,
    // (Grouped: a bevy system takes at most 16 parameters.)
    (orbit, arm): (Option<Res<ScriptCamOffset>>, Option<Res<ScriptCamArm>>),
    time: Res<Time<Real>>,
    blocked: Option<Res<InputBlocked>>,
) {
    if blocked.is_some_and(|b| b.0) {
        // A screen opened mid-stride: the character stops, as in HL (it used to keep running on
        // the last input while the player was in the menu). Scripted input is the bot's own.
        if *source == InputSource::Live
            && let Ok(mut input) = players.single_mut()
            && let Some(neutral) = neutral_input(&input)
        {
            *input = neutral;
        }
        return;
    }
    let mut cam = cam.into_inner();
    let Ok(mut input) = players.single_mut() else { return };
    if *source == InputSource::Scripted {
        cam.yaw = input.yaw + orbit.map_or(0.0, |o| o.0);
        if let Some(arm) = arm.as_deref() {
            if let Some(d) = arm.dist {
                cam.dist = d;
            }
            if let Some(p) = arm.pitch {
                cam.pitch = p;
            }
        }
        return;
    }
    let grabbed = cursor.grab_mode != CursorGrabMode::None;
    if grabbed {
        let d = ***look;
        cam.yaw -= d.x * LOOK_SENSITIVITY;
        cam.pitch = (cam.pitch - d.y * LOOK_SENSITIVITY).clamp(PITCH_MIN, PITCH_MAX);
        cam.yaw = wrap_angle(cam.yaw);
    }
    let wheel = zoom.y;
    if wheel != 0.0 {
        cam.dist = (cam.dist * 0.88f32.powf(wheel)).clamp(DIST_MIN, DIST_MAX);
    }
    if toggle.contains(ActionEvents::START) {
        walk.0 = !walk.0;
    }
    let mounts = {
        use crate::bindings::{Act, key};
        (key(Act::MountHippogriff), key(Act::MountGraphorn), key(Act::MountThestral))
    };
    let next = PlayerInput {
        move_dir: (***mv).clamp_length_max(1.0),
        yaw: cam.yaw,
        sprint: ***sprint,
        walk: walk.0,
        jump: ***jump,
        seq: input.seq,
        // M6: Q holds Protego, Left Alt dodges (read directly; only in play while grabbed).
        protego: grabbed && keys.pressed(crate::bindings::key(crate::bindings::Act::Protego)),
        dodge: grabbed && keys.pressed(crate::bindings::key(crate::bindings::Act::Dodge)),
        // M3b broom: B mounts / dismounts, Space up (jump), C down, Shift boost
        // (sprint), R turbo; forward flies where the camera looks (level at the
        // default camera pitch).
        // (Presses are counted, not held: see `PlayerInput::broom_presses`.)
        broom_presses: input.broom_presses.wrapping_add(keys.just_pressed(crate::bindings::key(crate::bindings::Act::Broom)) as u8),
        descend: keys.pressed(crate::bindings::key(crate::bindings::Act::Descend)),
        turbo: keys.pressed(crate::bindings::key(crate::bindings::Act::Turbo)),
        // M3b: G summons / dismisses a mount (Space takes off, hippogriff/thestral only;
        // Space at a gallop is the graphorn's charge); G = hippogriff, N = graphorn
        // (ground-only), Y = thestral.
        mount_presses: input.mount_presses.wrapping_add(keys.any_just_pressed([mounts.0, mounts.1, mounts.2]) as u8),
        mount_kind: if keys.just_pressed(mounts.1) {
            MountKind::Graphorn
        } else if keys.just_pressed(mounts.2) {
            MountKind::Thestral
        } else if keys.just_pressed(mounts.0) {
            MountKind::Hippogriff
        } else {
            input.mount_kind
        },
        pitch: cam.pitch - DEFAULT_PITCH,
        aim: aim.is_some_and(|a| time.elapsed_secs() < a.0),
    };
    if *input != next {
        *input = PlayerInput {
            seq: input.seq.wrapping_add(1),
            ..next
        };
    }
}

/// The input with every held movement / action released (yaw, walk toggle, press counters and
/// aim kept), as the next `seq`; `None` when nothing is held.
fn neutral_input(input: &PlayerInput) -> Option<PlayerInput> {
    let held = input.move_dir != Vec2::ZERO || input.sprint || input.jump || input.protego || input.dodge || input.descend || input.turbo;
    held.then(|| PlayerInput {
        move_dir: Vec2::ZERO,
        sprint: false,
        jump: false,
        protego: false,
        dodge: false,
        descend: false,
        turbo: false,
        seq: input.seq.wrapping_add(1),
        ..input.clone()
    })
}

/// Extra world-space offset of the orbit pivot (M3: the local player's decaying
/// network-correction offset, so the camera glides instead of jumping).
#[derive(Component, Default)]
pub struct PivotOffset(pub Vec3);

/// Orbit the camera around this feet position instead of the player (a transition's curtain is
/// down and the body may still be at the departure point: the camera — and with it the texture
/// streamer's demand and the tiers' LOD / cell reach — already looks at the destination).
#[derive(Resource, Default, Clone, Copy)]
pub struct PivotOverride(pub Option<Vec3>);

type PlayerBody<'a> = (Entity, &'a Transform, Option<&'a PivotOffset>, Option<&'a shared::flight::Flight>, Option<&'a shared::Locomotion>);

/// Places the camera behind the player's shoulder, pulled in by a sphere cast
/// so it never ends up inside geometry. (M3 orders its visual correction before this.)
#[allow(clippy::too_many_arguments)]
pub(crate) fn follow(
    time: Res<Time>,
    real: Res<Time<Real>>,
    spatial: SpatialQuery,
    player: Single<PlayerBody, (With<LocalPlayer>, Without<OrbitCam>)>,
    cam: Single<(&mut OrbitCam, &mut Transform)>,
    over: Option<Res<PivotOverride>>,
    sensors: Query<Entity, With<Sensor>>,
    mut jitter: Local<JitterAcc>,
    mut frames: Local<CamFrameAcc>,
) {
    let (player, body, extra, flight, loco) = *player;
    let over = over.and_then(|o| o.0);
    let body = &Transform { translation: over.map_or(body.translation, |p| p + Vec3::Y * shared::movement::FLOAT_HEIGHT), ..*body };
    let extra = if over.is_some() { None } else { extra };
    let (mut orbit, mut tf) = cam.into_inner();
    let rot = Quat::from_euler(EulerRot::YXZ, orbit.yaw, orbit.pitch, 0.0);
    // M3b: mounted / flying, frame the creature or broom (higher pivot, longer arm, centred)
    // rather than the rider's own shoulder. The arm lengths are HL's own: the camera distance at
    // level pitch of each mode's `DA_PitchToTransformCurves_*` (`CameraLocationCurve` X; decoded
    // with `openhl assets props`): broom flight 475 cm, hippogriff ground 540 / gallop 435 /
    // flight 665, graphorn 632 / gallop 538 / charge 389 (thestral uses the hippogriff's), over
    // our 4 m default distance. The lifts (pivot above the shoulder) were tuned live on each
    // creature's bulk (backlog item 8: the graphorn is about twice the hippogriff's). A boosting
    // broom pulls the camera 1 m in (`BP_AddCameraSpaceTranslation_Broom_Boost_New`, +100 cm).
    // Mode changes ease over ~0.35 s instead of jumping.
    let want = camera_profile(flight, loco.map_or(0.0, |l| l.ground_speed));
    let k = 1.0 - 0.5f32.powf(time.delta_secs() / 0.35);
    let cur = orbit.profile.get_or_insert(want);
    *cur = Vec3::from(*cur).lerp(Vec3::from(want), k).into();
    let (lift, arm, shoulder) = *cur;
    let raw = body.translation + Vec3::Y * (PIVOT_HEIGHT + lift);
    let flying = over.is_none() && flight.is_some_and(|f| matches!(f.mode, shared::flight::MoveMode::Broom | shared::flight::MoveMode::MountFly));
    let boosting = flight.is_some_and(|f| matches!(f.gait, shared::flight::BroomGait::Boost | shared::flight::BroomGait::Turbo));
    let filtered = flight_pivot(&mut orbit, raw, loco.map_or(Vec3::ZERO, |l| l.velocity), flying, boosting, time.delta_secs());
    // On foot: the same kind of location filter, short (see `foot_pivot`). Off while flying, under a
    // pivot override (transition curtain); `OPENHL_CAM_FOOT_FILTER=0` turns it off.
    let filtered = if flying || over.is_some() { orbit.foot_pivot = None; filtered } else { foot_pivot(&mut orbit, raw, real.delta_secs()) };
    // The network-correction offset stays outside the filter (it already decays smoothly).
    let pivot = filtered + extra.map_or(Vec3::ZERO, |o| o.0);
    let offset = rot * Vec3::new(shoulder, 0.0, orbit.dist * arm);
    let len = offset.length();
    let dir = Dir3::new(offset).unwrap_or(Dir3::Z);
    // Sensors (water swim volumes, trigger boxes) are not walls: a sphere cast starting inside one
    // "hit" at distance 0 and collapsed the arm into the head while swimming (worldfeat-4).
    let filter = SpatialQueryFilter::from_excluded_entities(std::iter::once(player).chain(sensors.iter())).with_mask(avian3d::prelude::LayerMask(!crate::net::creature_proxy::PROXY_LAYER) & crate::world::colliders::WITHOUT_BLOCKERS);
    let hit = spatial.cast_shape(
        &Collider::sphere(PROBE_RADIUS),
        pivot,
        Quat::IDENTITY,
        dir,
        &ShapeCastConfig::from_max_distance(len),
        &filter,
    );
    // `OPENHL_CAM_NO_COLLIDE=1` (scripted screenshot runs): keep the full arm through walls.
    static NO_COLLIDE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let no_collide = *NO_COLLIDE.get_or_init(|| std::env::var("OPENHL_CAM_NO_COLLIDE").is_ok_and(|v| v == "1"));
    let allowed = if no_collide { len } else { hit.map_or(len, |h| h.distance.max(0.05)) };
    // Snap in immediately (never clip), ease back out.
    orbit.arm = if allowed < orbit.arm {
        allowed
    } else {
        (orbit.arm + ARM_RELAX_SPEED * time.delta_secs()).min(allowed)
    };
    *tf = Transform {
        translation: pivot + dir * orbit.arm,
        rotation: rot,
        ..default()
    };
    // `OPENHL_CAM_FRAMELOG=1` (polish camera-jitter pass): the camera's pose against the frame time.
    if cam_frame_log() {
        let rel = rot.inverse() * (body.translation + extra.map_or(Vec3::ZERO, |o| o.0) - tf.translation);
        frames.push(CamFrame { real_dt: real.delta_secs(), virt_dt: time.delta_secs(), yaw: orbit.yaw, pivot, rel, arm: orbit.arm });
    }
    // `OPENHL_JITTER_LOG=1` (WP-FL6 test): how unevenly the rider moves on screen while flying.
    if jitter_log() {
        // In camera space: what moves on screen. (World space counted the orbit itself: a scripted
        // bot's instant yaw change swung the arm and read as a 20+ m/s spike, render-11.)
        let rel = rot.inverse() * (body.translation + extra.map_or(Vec3::ZERO, |o| o.0) - tf.translation);
        let flying = flight.is_some_and(|f| matches!(f.mode, shared::flight::MoveMode::Broom | shared::flight::MoveMode::MountFly));
        jitter.push(flying.then_some(rel), time.delta_secs(), loco.map_or(0.0, |l| l.velocity.length()), "camera-relative rider", "m/s");
    }
}

/// `OPENHL_CAM_FRAMELOG=1`: every 5 s, `camframe:` lines: the frame-time spread, the camera's yaw
/// rate per frame (mean, spread and frame-to-frame change over the frames it turned), how unevenly
/// the orbit pivot and the player on screen move (second difference over the frame time), arm
/// pull-ins, and virtual-vs-real frame time.
pub(crate) fn cam_frame_log() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_CAM_FRAMELOG").is_ok_and(|v| v != "0"))
}

/// One frame of the follow camera, for [`CamFrameAcc`].
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct CamFrame {
    pub real_dt: f32,
    pub virt_dt: f32,
    pub yaw: f32,
    pub pivot: Vec3,
    /// The player body in camera space.
    pub rel: Vec3,
    pub arm: f32,
}

/// Running sums for `camframe:` (see [`cam_frame_log`]).
#[derive(Default)]
pub(crate) struct CamFrameAcc {
    prev: Option<CamFrame>,
    prev_pivot_rate: Option<Vec3>,
    prev_rel_rate: Option<Vec3>,
    n: u32,
    dt_sum: f64,
    dt_sq: f64,
    dt_max: f32,
    /// Turning frames (yaw rate over 2 deg/s, or the frame after one), and the sums of the rate (deg/s) and its square.
    turn_n: u32,
    rate_sum: f64,
    rate_sq: f64,
    /// Frame-to-frame change of the yaw rate (deg/s), squared, over consecutive turning frames.
    rate_step_sq: f64,
    rate_step_n: u32,
    prev_rate: Option<f32>,
    pivot_jerk_sq: f64,
    pivot_jerk_y_sq: f64,
    rel_jerk_sq: f64,
    jerk_n: u32,
    pull_ins: u32,
    virt_ratio_sum: f64,
    virt_ratio_sq: f64,
    elapsed: f32,
}

/// What one 5 s window of [`CamFrameAcc`] measured.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct CamFrameReport {
    pub frames: u32,
    pub dt_mean_ms: f32,
    pub dt_sd_ms: f32,
    pub dt_max_ms: f32,
    pub turn_frames: u32,
    pub rate_mean: f32,
    pub rate_sd: f32,
    /// RMS frame-to-frame change of the yaw rate (deg/s): 0 for a perfectly even pan.
    pub rate_step_rms: f32,
    pub pivot_jerk_rms: f32,
    /// ... of which the vertical part.
    pub pivot_jerk_y_rms: f32,
    pub rel_jerk_rms: f32,
    pub pull_ins: u32,
    pub virt_ratio_mean: f32,
    pub virt_ratio_sd: f32,
}

fn spread(sum: f64, sq: f64, n: u32) -> f32 {
    if n == 0 {
        return 0.0;
    }
    let m = sum / n as f64;
    (sq / n as f64 - m * m).max(0.0).sqrt() as f32
}

impl CamFrameAcc {
    /// Adds a frame; returns the window's report every 5 s of real time.
    pub(crate) fn add(&mut self, f: CamFrame) -> Option<CamFrameReport> {
        if f.real_dt <= 0.0 {
            return None;
        }
        if let Some(p) = self.prev {
            let dt = f.real_dt;
            self.n += 1;
            self.dt_sum += dt as f64;
            self.dt_sq += (dt as f64) * (dt as f64);
            self.dt_max = self.dt_max.max(dt);
            let rate = wrap_angle(f.yaw - p.yaw).to_degrees() / dt;
            // A turning frame (or the one right after: a pan that stalls for a frame counts).
            if rate.abs() > 2.0 || self.prev_rate.is_some_and(|r| r.abs() > 2.0) {
                self.turn_n += 1;
                self.rate_sum += rate as f64;
                self.rate_sq += (rate as f64) * (rate as f64);
                if let Some(r) = self.prev_rate {
                    self.rate_step_sq += ((rate - r) as f64).powi(2);
                    self.rate_step_n += 1;
                }
            }
            self.prev_rate = Some(rate);
            let pivot_rate = (f.pivot - p.pivot) / dt;
            let rel_rate = (f.rel - p.rel) / dt;
            // A teleport / respawn is not jitter.
            if pivot_rate.length() < 60.0 {
                if let (Some(a), Some(b)) = (self.prev_pivot_rate, self.prev_rel_rate) {
                    self.pivot_jerk_sq += (pivot_rate - a).length_squared() as f64;
                    self.pivot_jerk_y_sq += ((pivot_rate.y - a.y) as f64).powi(2);
                    self.rel_jerk_sq += (rel_rate - b).length_squared() as f64;
                    self.jerk_n += 1;
                }
                self.prev_pivot_rate = Some(pivot_rate);
                self.prev_rel_rate = Some(rel_rate);
            } else {
                self.prev_pivot_rate = None;
                self.prev_rel_rate = None;
            }
            if f.arm < p.arm - 0.01 {
                self.pull_ins += 1;
            }
            let ratio = (f.virt_dt / dt) as f64;
            self.virt_ratio_sum += ratio;
            self.virt_ratio_sq += ratio * ratio;
        }
        self.prev = Some(f);
        self.elapsed += f.real_dt;
        if self.elapsed < 5.0 || self.n == 0 {
            return None;
        }
        let n = self.n;
        let rms = |sq: f64, n: u32| if n > 0 { (sq / n as f64).sqrt() as f32 } else { 0.0 };
        let r = CamFrameReport {
            frames: n,
            dt_mean_ms: (self.dt_sum / n as f64 * 1000.0) as f32,
            dt_sd_ms: spread(self.dt_sum, self.dt_sq, n) * 1000.0,
            dt_max_ms: self.dt_max * 1000.0,
            turn_frames: self.turn_n,
            rate_mean: if self.turn_n > 0 { (self.rate_sum / self.turn_n as f64) as f32 } else { 0.0 },
            rate_sd: spread(self.rate_sum, self.rate_sq, self.turn_n),
            rate_step_rms: rms(self.rate_step_sq, self.rate_step_n),
            pivot_jerk_rms: rms(self.pivot_jerk_sq, self.jerk_n),
            pivot_jerk_y_rms: rms(self.pivot_jerk_y_sq, self.jerk_n),
            rel_jerk_rms: rms(self.rel_jerk_sq, self.jerk_n),
            pull_ins: self.pull_ins,
            virt_ratio_mean: (self.virt_ratio_sum / n as f64) as f32,
            virt_ratio_sd: spread(self.virt_ratio_sum, self.virt_ratio_sq, n),
        };
        *self = CamFrameAcc { prev: self.prev, prev_pivot_rate: self.prev_pivot_rate, prev_rel_rate: self.prev_rel_rate, prev_rate: self.prev_rate, ..default() };
        Some(r)
    }

    fn push(&mut self, f: CamFrame) {
        if let Some(r) = self.add(f) {
            info!(
                "camframe: {} frames, dt {:.1} ms sd {:.1} max {:.1} | yaw rate {:.1} deg/s sd {:.2} step rms {:.2} ({} turning frames) | pivot jerk rms {:.3} m/s (vertical {:.3}), player-on-screen jerk rms {:.3} m/s | arm pull-ins {} | virtual/real time {:.3} sd {:.3}",
                r.frames, r.dt_mean_ms, r.dt_sd_ms, r.dt_max_ms, r.rate_mean, r.rate_sd, r.rate_step_rms, r.turn_frames, r.pivot_jerk_rms, r.pivot_jerk_y_rms, r.rel_jerk_rms, r.pull_ins, r.virt_ratio_mean, r.virt_ratio_sd
            );
        }
    }
}

/// `OPENHL_JITTER_LOG=1`: every 5 s while flying, the RMS frame-to-frame change of a quantity's
/// rate (its second difference / dt): ~0 for a smooth glide, large when it steps per tick.
pub(crate) fn jitter_log() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_JITTER_LOG").is_ok_and(|v| v != "0"))
}

#[derive(Default)]
pub(crate) struct JitterAcc {
    prev: Option<Vec3>,
    prev_rate: Option<Vec3>,
    sum_sq: f32,
    speed_sum: f32,
    n: u32,
    elapsed: f32,
}

impl JitterAcc {
    /// `x`: this frame's value (None = not measuring; resets the differences).
    pub(crate) fn push(&mut self, x: Option<Vec3>, dt: f32, speed: f32, what: &str, unit: &str) {
        let Some(x) = x.filter(|_| dt > 0.0) else {
            self.prev = None;
            self.prev_rate = None;
            return;
        };
        if let Some(p) = self.prev {
            let rate = (x - p) / dt;
            if let Some(r) = self.prev_rate {
                self.sum_sq += (rate - r).length_squared();
                self.speed_sum += speed;
                self.n += 1;
            }
            self.prev_rate = Some(rate);
        }
        self.prev = Some(x);
        self.elapsed += dt;
        if self.elapsed >= 5.0 {
            if self.n > 0 {
                let n = self.n as f32;
                info!("jitter: {what}: rate change rms {:.3} {unit} per frame over {} frames (mean speed {:.1} m/s)", (self.sum_sq / n).sqrt(), self.n, self.speed_sum / n);
            }
            self.sum_sq = 0.0;
            self.speed_sum = 0.0;
            self.n = 0;
            self.elapsed = 0.0;
        }
    }
}

/// HL's broom camera (`DA_NewBroomFlightCamera_StackSettings`, docs/research/flight-rendering.md
/// §1.4 / J5): the pivot follows the body through a location filter with half-life
/// [`FLY_FILTER_HALFLIFE_S`] (`BP_LookAhead_HippogriffFlight.LocationFilterHalflife` 0.1 s) aimed at
/// a look-ahead point ([`FLY_LOOKAHEAD_S`] of velocity: exactly the filter's lag, so at a steady
/// speed the camera sits where the rigid arm did, and only the tick-level residue — attitude
/// steps, corrections, ground-buffer bobbing — is smoothed away). While boosting,
/// `BP_Lag_Broom_Boost_New`'s lag (speed 12/s) lets the camera fall behind by up to
/// [`BOOST_LAG_MAX_M`]. Not flying: the raw pivot (and the filter restarts from it next take-off).
fn flight_pivot(orbit: &mut OrbitCam, raw: Vec3, vel: Vec3, flying: bool, boosting: bool, dt: f32) -> Vec3 {
    if !flying || flight_cam_filter_off() || dt <= 0.0 {
        orbit.fly_pivot = None;
        orbit.boost_w = 0.0;
        return raw;
    }
    // The filter's exact steady-state lag at this frame time (dt·a / (1 − a); → half-life / ln 2
    // as dt → 0), so the look-ahead cancels it at any frame rate.
    let a = 0.5f32.powf(dt / FLY_FILTER_HALFLIFE_S);
    let lookahead = (dt * a / (1.0 - a)).min(FLY_LOOKAHEAD_S * 2.0);
    let target = raw + vel * lookahead;
    let filt = match orbit.fly_pivot {
        // Teleports / respawns: start over.
        Some(f) if f.distance(target) < 15.0 => target + (f - target) * a,
        _ => {
            orbit.boost_pivot = target;
            target
        }
    };
    orbit.fly_pivot = Some(filt);
    orbit.boost_pivot += (filt - orbit.boost_pivot) * (1.0 - (-BOOST_LAG_SPEED * dt).exp());
    let want_w = if boosting { 1.0 } else { 0.0 };
    orbit.boost_w += (want_w - orbit.boost_w) * (1.0 - (-3.0 * dt).exp());
    filt + (orbit.boost_pivot - filt).clamp_length_max(BOOST_LAG_MAX_M) * orbit.boost_w
}

/// `LocationFilterHalflife` (s).
const FLY_FILTER_HALFLIFE_S: f32 = 0.1;

/// On-foot pivot height filter half-life (s) (polish camera-jitter pass).
const FOOT_FILTER_HALFLIFE_Y_S: f32 = 0.07;
/// The on-foot filtered pivot never trails the body by more than this (m): a fall or a jump
/// keeps the player in frame.
const FOOT_FILTER_MAX_LAG_M: f32 = 0.3;

/// `OPENHL_CAM_FOOT_FILTER` (default on).
fn foot_filter_on() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_CAM_FOOT_FILTER").is_ok_and(|v| v == "0"))
}

/// On foot, the camera followed the body rigidly, so every vertical step of the body's rendered
/// motion moved the whole view: the tnua float spring's settle on each tick, ground steps, the
/// heightfield's bumps under a jog (camframe, RC55b grounds: the orbit pivot's frame-to-frame
/// vertical velocity change reached 0.9 m/s per frame jogging over grass, ~0 standing). The pivot's
/// height now follows through a short exponential filter (HL's cameras filter their location the
/// same way, `LocationFilterHalflife`; see `flight_pivot`), never more than
/// [`FOOT_FILTER_MAX_LAG_M`] off; the horizontal follow stays rigid (a horizontal filter with a
/// velocity look-ahead measured worse: the look-ahead carried the 60 Hz velocity steps).
/// Frame-rate independent; teleports start over.
fn foot_pivot(orbit: &mut OrbitCam, raw: Vec3, dt: f32) -> Vec3 {
    if !foot_filter_on() || dt <= 0.0 {
        orbit.foot_pivot = None;
        return raw;
    }
    let ay = 0.5f32.powf(dt / FOOT_FILTER_HALFLIFE_Y_S);
    let out = match orbit.foot_pivot {
        Some(f) if f.distance(raw) < 5.0 => {
            let y = raw.y + (f.y - raw.y) * ay;
            Vec3::new(raw.x, raw.y + (y - raw.y).clamp(-FOOT_FILTER_MAX_LAG_M, FOOT_FILTER_MAX_LAG_M), raw.z)
        }
        _ => raw,
    };
    orbit.foot_pivot = Some(out);
    out
}
/// The filter's continuous-time steady-state lag (half-life / ln 2).
const FLY_LOOKAHEAD_S: f32 = FLY_FILTER_HALFLIFE_S / std::f32::consts::LN_2;
/// `BP_Lag_Broom_Boost_New` lag speed (1/s).
const BOOST_LAG_SPEED: f32 = 12.0;
/// The boost lag's reach (m; HL clamps each axis at 10 m, far more than its lag ever reaches at
/// the broom's 20-28 m/s; ours keeps the rider well inside the frame).
const BOOST_LAG_MAX_M: f32 = 1.0;

/// `OPENHL_FLIGHT_CAM_RIGID=1`: A/B only, the old rigid flight camera.
fn flight_cam_filter_off() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_FLIGHT_CAM_RIGID").is_ok_and(|v| v != "0"))
}

/// (lift above the shoulder pivot, arm multiplier on the orbit distance, shoulder offset) for the
/// local player's movement mode (see `follow`).
fn camera_profile(flight: Option<&shared::flight::Flight>, ground_speed: f32) -> (f32, f32, f32) {
    use shared::flight::{BroomGait, MovePhase, MoveMode};
    let Some(f) = flight else { return (0.0, 1.0, SHOULDER) };
    let hl = |cm: f32| cm / 100.0 / DIST_DEFAULT;
    // Past the trot (HL switches to the `*Gallop` curves at the gallop gait).
    let galloping = ground_speed > f.mount_kind.ground_gaits().1 + 1.0;
    match f.mode {
        MoveMode::Broom => {
            let boost = if matches!(f.gait, BroomGait::Boost | BroomGait::Turbo) { 1.0 / DIST_DEFAULT } else { 0.0 };
            (0.3, hl(475.0) - boost, 0.0)
        }
        MoveMode::MountFly => (1.0, hl(665.0), 0.0),
        MoveMode::MountGround => match f.mount_kind {
            MountKind::Graphorn if f.phase == MovePhase::Charge => (1.8, hl(389.0), 0.0),
            MountKind::Graphorn => (1.8, if galloping { hl(538.0) } else { hl(632.0) }, 0.0),
            _ => (1.0, if galloping { hl(435.0) } else { hl(540.0) }, 0.0),
        },
        _ => (0.0, 1.0, SHOULDER),
    }
}

fn wrap_angle(a: f32) -> f32 {
    (a + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI
}

/// Short HUD line for the current gait.
pub fn gait_name(input: &PlayerInput, speed: f32) -> &'static str {
    if speed < 0.2 {
        "idle"
    } else if input.sprint {
        "sprint"
    } else if input.walk {
        "walk"
    } else if speed <= JOG_SPEED + 0.1 {
        "jog"
    } else {
        "fast"
    }
}

#[cfg(test)]
mod tests {
    use std::f32::consts::FRAC_PI_2;

    use super::*;

    /// HL's boost FOV is horizontal (UE): 83° at 16:9 is ~52.9° vertical, wider than Bevy's 45° default.
    #[test]
    fn boost_fov_is_hl_horizontal_83() {
        let v = vertical_fov(BOOST_FOV_H_DEG, 16.0 / 9.0).to_degrees();
        assert!((v - 52.9).abs() < 0.2, "{v}");
        assert!((vertical_fov(90.0, 1.0).to_degrees() - 90.0).abs() < 1e-3);
    }

    /// Streaming / LOD demand is identical with the boost zoom on or off at the same pose: the FOV
    /// they size by ([`streaming_fov`]) is bit-identical (so texstream's focal `h/2 / tan(fov/2)` and
    /// the tier LOD term `1 / tan(fov/2)` are too), and any other camera's FOV passes through.
    #[test]
    fn streaming_sees_the_base_fov_while_boosting() {
        let base = std::f32::consts::FRAC_PI_4;
        let boosted = vertical_fov(BOOST_FOV_H_DEG, 16.0 / 9.0);
        set_zoom(base, base);
        let off = streaming_fov(base);
        set_zoom(boosted, base);
        let on = streaming_fov(boosted);
        assert_eq!(on.to_bits(), off.to_bits(), "boost on {on} vs off {off}");
        let focal = |f: f32| 1080.0 * 0.5 / (f * 0.5).tan();
        let lod = |f: f32| 1.0 / (f * 0.5).tan();
        assert_eq!(focal(on).to_bits(), focal(off).to_bits());
        assert_eq!(lod(on).to_bits(), lod(off).to_bits());
        // Another camera (the minimap's 0.9 rad) is never substituted.
        assert_eq!(streaming_fov(0.9), 0.9);
        set_zoom(base, base);
        assert_eq!(streaming_fov(boosted), boosted, "no zoom in effect: everything passes through");
    }

    /// Startup-conflict rule: `boost_fov` initialises in a World.
    #[test]
    fn boost_fov_initialises() {
        use bevy::ecs::system::RunSystemOnce;
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).init_resource::<BaseFov>();
        app.update();
        app.world_mut().run_system_once(boost_fov).expect("boost_fov params valid");
    }

    /// The flight filter at a steady speed sits on the rigid pivot (look-ahead cancels its lag),
    /// smooths a one-tick step, and restarts after a teleport.
    #[test]
    fn flight_filter_steady_and_smooth() {
        let mut o = OrbitCam { yaw: 0.0, pitch: 0.0, dist: 4.0, arm: 4.0, profile: None, fly_pivot: None, boost_pivot: Vec3::ZERO, boost_w: 0.0, foot_pivot: None };
        let v = Vec3::new(0.0, 0.0, -20.0);
        let dt = 1.0 / 60.0;
        let mut p = Vec3::ZERO;
        let mut out = Vec3::ZERO;
        for _ in 0..240 {
            p += v * dt;
            out = flight_pivot(&mut o, p, v, true, false, dt);
        }
        assert!(out.distance(p) < 0.05, "steady-state offset {}", out.distance(p));
        // A 0.2 m sideways step (a correction / an attitude step) is spread over frames.
        let stepped = p + Vec3::X * 0.2;
        let first = flight_pivot(&mut o, stepped + v * dt, v, true, false, dt);
        assert!((first.x) < 0.1, "step shown at once: {}", first.x);
        // Boosting: the camera falls back, at most BOOST_LAG_MAX_M.
        let mut p2 = stepped;
        let mut lag = 0.0;
        for _ in 0..240 {
            p2 += v * 1.4 * dt;
            let c = flight_pivot(&mut o, p2, v * 1.4, true, true, dt);
            lag = c.z - p2.z;
        }
        assert!(lag > 0.5 && lag <= BOOST_LAG_MAX_M + 0.05, "boost lag {lag}");
        // Teleport: no glide across the map.
        let far = p2 + Vec3::X * 500.0;
        assert!(flight_pivot(&mut o, far, Vec3::ZERO, true, false, dt).distance(far) < 1e-3);
        // On foot: the raw pivot.
        assert_eq!(flight_pivot(&mut o, Vec3::ONE, v, false, false, dt), Vec3::ONE);
    }

    /// `camframe:` sums: an even pan reads ~0 rate change, a pan that steps every other frame
    /// (yaw advanced on alternate frames) reads large; frame time spread and pull-ins counted.
    #[test]
    fn cam_frame_acc_even_and_stepped_pans() {
        let run = |stepped: bool| {
            let mut acc = CamFrameAcc::default();
            let mut yaw = 0.0f32;
            let mut out = None;
            for i in 0..400 {
                let dt = 1.0 / 60.0;
                yaw += if stepped { if i % 2 == 0 { 2.0 } else { 0.0 } } else { 1.0 } * 60f32.to_radians() * dt;
                let f = CamFrame { real_dt: dt, virt_dt: dt, yaw: wrap_angle(yaw), pivot: Vec3::new(i as f32 * 0.05, 0.0, 0.0), rel: Vec3::ZERO, arm: if i == 100 { 3.0 } else { 4.0 } };
                if let Some(r) = acc.add(f) {
                    out = Some(r);
                }
            }
            out.expect("a 5 s report")
        };
        let even = run(false);
        assert!((even.rate_mean - 60.0).abs() < 0.5 && even.rate_step_rms < 0.5, "{even:?}");
        assert!(even.pivot_jerk_rms < 1e-3 && even.dt_sd_ms < 0.01 && (even.virt_ratio_mean - 1.0).abs() < 1e-4, "{even:?}");
        assert_eq!(even.pull_ins, 1);
        let stepped = run(true);
        assert!(stepped.rate_step_rms > 100.0, "{stepped:?}");
    }

    /// The on-foot filter: the horizontal follow stays exact, a steady walk on the level sits on
    /// the rigid pivot, a 5 cm vertical step (a float-spring settle) moves the camera less than it
    /// on that frame, a big drop stays within the cap, a teleport starts over.
    #[test]
    fn foot_filter_smooths_height_only() {
        let mut o = OrbitCam { yaw: 0.0, pitch: 0.0, dist: 4.0, arm: 4.0, profile: None, fly_pivot: None, boost_pivot: Vec3::ZERO, boost_w: 0.0, foot_pivot: None };
        let dt = 1.0 / 30.0;
        let v = Vec3::new(4.0, 0.0, 0.0);
        let mut p = Vec3::ZERO;
        let mut out = Vec3::ZERO;
        for _ in 0..60 {
            p += v * dt;
            out = foot_pivot(&mut o, p, dt);
        }
        assert!(out.distance(p) < 1e-4, "steady walk: {out} vs {p}");
        let next = p + v * dt + Vec3::Y * 0.05;
        let stepped = foot_pivot(&mut o, next, dt);
        assert!(stepped.y > 0.0 && stepped.y < 0.03 && stepped.x == next.x && stepped.z == next.z, "{stepped}");
        let low = next + Vec3::new(0.0, -2.0, 0.0);
        let d = foot_pivot(&mut o, low, dt);
        assert!((d.y - low.y) <= FOOT_FILTER_MAX_LAG_M + 1e-4 && d.x == low.x);
        let far = Vec3::new(100.0, 0.0, 0.0);
        assert_eq!(foot_pivot(&mut o, far, dt), far);
    }

    #[test]
    fn wrap() {
        assert!((wrap_angle(3.0 * FRAC_PI_2) + FRAC_PI_2).abs() < 1e-5);
        assert!((wrap_angle(0.5) - 0.5).abs() < 1e-6);
    }

    /// A world for `cursor_grab`: the launcher's state, a focused primary window, nothing held.
    fn cursor_world(state: crate::launcher::GameState) -> World {
        let mut w = World::new();
        w.init_resource::<InputSource>();
        w.insert_resource(InputBlocked(false));
        w.init_resource::<ButtonInput<MouseButton>>();
        w.init_resource::<ButtonInput<KeyCode>>();
        w.init_resource::<CursorHold>();
        w.init_resource::<Time<Real>>();
        w.insert_resource(State::new(state));
        w.spawn((Window { focused: true, ..default() }, PrimaryWindow, CursorOptions::default()));
        w
    }

    /// One frame of `cursor_grab`, then the frame's key / mouse edges are over.
    fn frame(w: &mut World) {
        use bevy::ecs::system::RunSystemOnce;
        w.run_system_once(cursor_grab).expect("cursor_grab runs");
        w.resource_mut::<ButtonInput<MouseButton>>().clear();
        w.resource_mut::<ButtonInput<KeyCode>>().clear();
    }

    fn grab(w: &mut World) -> (CursorGrabMode, bool) {
        let c = w.query_filtered::<&CursorOptions, With<PrimaryWindow>>().single(w).unwrap();
        (c.grab_mode, c.visible)
    }

    fn set_focus(w: &mut World, focused: bool) {
        w.query_filtered::<&mut Window, With<PrimaryWindow>>().single_mut(w).unwrap().focused = focused;
    }

    const LOCKED: (CursorGrabMode, bool) = (CursorGrabMode::Locked, false);
    const FREE: (CursorGrabMode, bool) = (CursorGrabMode::None, true);

    /// RC21 owner play-test: nothing grabs or hides the cursor under the launcher's menus,
    /// creator or loading screen, whatever `InputBlocked` says (an in-game key toggle had
    /// released it). In game the look is held without any click (RC22): the cursor is centred
    /// on the first frame and locked on the second.
    #[test]
    fn cursor_grab_only_in_game_under_the_launcher() {
        for state in [crate::launcher::GameState::Launcher, crate::launcher::GameState::Creator, crate::launcher::GameState::Loading] {
            let mut w = cursor_world(state);
            w.resource_mut::<ButtonInput<MouseButton>>().press(MouseButton::Left);
            for _ in 0..3 {
                frame(&mut w);
                assert_eq!(grab(&mut w), FREE, "{state:?}: no grab, cursor shown");
            }
        }
        let mut w = cursor_world(crate::launcher::GameState::InGame);
        frame(&mut w);
        assert_eq!(grab(&mut w).0, CursorGrabMode::None, "frame 1 centres the cursor");
        assert!(w.query_filtered::<&Window, With<PrimaryWindow>>().single(&w).unwrap().cursor_position().is_some(), "the cursor was moved into the window");
        frame(&mut w);
        assert_eq!(grab(&mut w), LOCKED, "frame 2 locks, no click needed");
        // A scripted (bot / autotest) client never locks.
        let mut w = cursor_world(crate::launcher::GameState::InGame);
        w.insert_resource(InputSource::Scripted);
        for _ in 0..3 {
            frame(&mut w);
            assert_eq!(grab(&mut w), FREE);
        }
    }

    /// RC22 owner play-test: closing the Esc menu (any `InputBlocked` screen) or coming back to
    /// the window gives the look back by itself; a loading screen releases it like a menu.
    #[test]
    fn look_recovers_after_a_screen_closes_and_on_focus_regain() {
        let mut w = cursor_world(crate::launcher::GameState::InGame);
        frame(&mut w);
        frame(&mut w);
        assert_eq!(grab(&mut w), LOCKED);
        // A screen opens: released at once.
        w.insert_resource(InputBlocked(true));
        frame(&mut w);
        assert_eq!(grab(&mut w), FREE, "a screen releases the cursor");
        frame(&mut w);
        assert_eq!(grab(&mut w), FREE);
        // It closes: locked again within two frames, no click.
        w.insert_resource(InputBlocked(false));
        frame(&mut w);
        frame(&mut w);
        assert_eq!(grab(&mut w), LOCKED, "closing the screen re-locks");
        // Focus lost (alt-tab, a click outside the window): released; regained: locked again.
        set_focus(&mut w, false);
        frame(&mut w);
        assert_eq!(grab(&mut w), FREE, "an unfocused window never holds the cursor");
        set_focus(&mut w, true);
        frame(&mut w);
        frame(&mut w);
        assert_eq!(grab(&mut w), LOCKED, "focus regained re-locks");
        // The loading screen's hold.
        w.insert_resource(Playable(false));
        frame(&mut w);
        assert_eq!(grab(&mut w), FREE);
        w.insert_resource(Playable(true));
        frame(&mut w);
        frame(&mut w);
        assert_eq!(grab(&mut w), LOCKED);
    }

    /// Esc with no screen up frees the look until the next click (`openhl play` without HL's
    /// screens); the Esc that opens the Field Guide is followed by its hold, and the Esc that
    /// closes it counts as the screen closing, so the look comes back without a click.
    #[test]
    fn esc_releases_the_look_until_a_click_or_a_screen_closes() {
        let mut w = cursor_world(crate::launcher::GameState::InGame);
        frame(&mut w);
        frame(&mut w);
        assert_eq!(grab(&mut w), LOCKED);
        w.resource_mut::<ButtonInput<KeyCode>>().press(KeyCode::Escape);
        frame(&mut w);
        assert_eq!(grab(&mut w), FREE, "Esc frees the look");
        for _ in 0..5 {
            frame(&mut w);
            assert_eq!(grab(&mut w), FREE, "and it stays free");
        }
        assert!(w.resource::<CursorHold>().esc_released);
        w.resource_mut::<ButtonInput<MouseButton>>().press(MouseButton::Left);
        frame(&mut w);
        frame(&mut w);
        assert_eq!(grab(&mut w), LOCKED, "a click takes it back");
        // Esc opens the Field Guide (its toggle runs later in the frame and holds input), Esc
        // closes it: the look comes back by itself.
        w.resource_mut::<ButtonInput<KeyCode>>().press(KeyCode::Escape);
        frame(&mut w);
        w.insert_resource(InputBlocked(true));
        frame(&mut w);
        assert_eq!(grab(&mut w), FREE);
        w.resource_mut::<ButtonInput<KeyCode>>().press(KeyCode::Escape);
        frame(&mut w);
        w.insert_resource(InputBlocked(false));
        frame(&mut w);
        frame(&mut w);
        assert_eq!(grab(&mut w), LOCKED, "the screen closing clears the Esc release");
        assert!(!w.resource::<CursorHold>().esc_released);
    }

    /// A screen opening mid-stride stops the character (HL stops it too); yaw, the walk toggle and
    /// the press counters are kept, and a neutral input is left alone.
    #[test]
    fn blocked_input_releases_held_movement() {
        let held = PlayerInput { move_dir: Vec2::new(0.0, 1.0), sprint: true, jump: true, yaw: 1.2, walk: true, seq: 7, broom_presses: 3, ..default() };
        let n = neutral_input(&held).expect("something was held");
        assert_eq!(n.move_dir, Vec2::ZERO);
        assert!(!n.sprint && !n.jump && !n.protego && !n.dodge);
        assert_eq!((n.yaw, n.walk, n.seq, n.broom_presses), (1.2, true, 8, 3));
        assert!(neutral_input(&n).is_none(), "already neutral: no new seq");
    }
}
