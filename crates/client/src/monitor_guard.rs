//! Monitor hot-unplug survival (render-142 watch: a test window closed on "Monitor removed").
//!
//! **Root cause.** Bevy 0.19 links every window to the monitor it is on: bevy_winit inserts
//! `OnMonitor(monitor)` on the window entity, and the monitor side (`HasWindows`) is a
//! `linked_spawn` relationship target. When winit stops reporting a display (it sleeps, is
//! unplugged, or the driver re-enumerates it), bevy_winit's `create_monitors` despawns that
//! `Monitor` entity, and `linked_spawn` despawns the window with it. With no windows left,
//! `bevy_window` logs "No windows are open, exiting" and the game quits. The native window was
//! fine; Windows simply moves it to a remaining display.
//!
//! **Fix.** Windows never keep an `OnMonitor` link: it is removed the moment it is inserted, so a
//! monitor despawn has no windows to take with it. Nothing in OpenHL (or bevy_winit, beyond
//! re-inserting it) reads the link; fullscreen modes use `MonitorSelection::Current`, which asks
//! winit directly. The surface follows the OS: the move/resize reaches the renderer as a size
//! change (surface reconfigured next frame) or as `Outdated` (reconfigured in place); a `Lost`
//! surface is recreated by the vendored bevy_render patch (`OPENHL_SURFACE_LOST_RECREATE`).
//!
//! bevy_winit also only tags `PrimaryMonitor` on monitors it newly spawns, so losing the primary
//! display left none tagged. [`repick_primary`] tags a stand-in (the display at the desktop
//! origin, which is the OS primary on Windows) until winit reports a real one again.
//!
//! `OPENHL_MONITOR_LINK=1` restores stock behaviour (the window dies with its monitor).

use bevy::prelude::*;
use bevy::window::{Monitor, OnMonitor, PrimaryMonitor};

pub struct MonitorGuardPlugin;

/// `OPENHL_MONITOR_LINK=1`: keep Bevy's window-to-monitor link (stock; the game exits when the
/// window's monitor goes away).
fn stock() -> bool {
    std::env::var("OPENHL_MONITOR_LINK").is_ok_and(|v| v.trim() == "1")
}

impl Plugin for MonitorGuardPlugin {
    fn build(&self, app: &mut App) {
        if stock() {
            info!("monitor guard: OPENHL_MONITOR_LINK=1, windows close with their monitor (stock)");
            return;
        }
        app.add_observer(unlink_window).add_observer(log_monitor_gone).add_systems(First, repick_primary);
    }
}

/// Marks a monitor we tagged `PrimaryMonitor` ourselves (winit did not name one).
#[derive(Component)]
struct StandInPrimary;

/// Drops the window-to-monitor link as soon as bevy_winit makes it (see the module docs).
fn unlink_window(ev: On<Insert, OnMonitor>, windows: Query<(), With<Window>>, mut commands: Commands) {
    if windows.contains(ev.entity) {
        commands.entity(ev.entity).try_remove::<OnMonitor>();
    }
}

fn log_monitor_gone(ev: On<Remove, Monitor>, monitors: Query<&Monitor>, windows: Query<(), With<Window>>) {
    let name = monitors.get(ev.entity).ok().and_then(|m| m.name.clone()).unwrap_or_default();
    info!("monitor guard: display {name:?} ({}) went away; keeping {} window(s) open", ev.entity, windows.iter().count());
}

/// The stand-in primary from `(entity, desktop position)`: the display at the desktop origin
/// (the OS primary on Windows), else the left-most then top-most one.
pub fn choose_primary(monitors: &[(Entity, IVec2)]) -> Option<Entity> {
    monitors
        .iter()
        .find(|(_, p)| *p == IVec2::ZERO)
        .or_else(|| monitors.iter().min_by_key(|(_, p)| (p.x, p.y)))
        .map(|(e, _)| *e)
}

/// Keeps exactly one `PrimaryMonitor` while any monitor exists: tags a stand-in when the real one
/// went away, and drops the stand-in once winit tags a real one again (display reconnected).
fn repick_primary(monitors: Query<(Entity, &Monitor, Has<PrimaryMonitor>, Has<StandInPrimary>)>, mut commands: Commands) {
    let real = monitors.iter().filter(|(_, _, p, s)| *p && !*s).count();
    let stand_in: Vec<Entity> = monitors.iter().filter(|(_, _, _, s)| *s).map(|(e, ..)| e).collect();
    if real > 0 {
        for e in stand_in {
            info!("monitor guard: winit reports a primary display again; dropping stand-in {e}");
            commands.entity(e).try_remove::<(PrimaryMonitor, StandInPrimary)>();
        }
        return;
    }
    if !stand_in.is_empty() {
        return;
    }
    let all: Vec<(Entity, IVec2)> = monitors.iter().map(|(e, m, ..)| (e, m.physical_position)).collect();
    if let Some(e) = choose_primary(&all) {
        info!("monitor guard: no primary display reported; using {e} at {:?}", all.iter().find(|(x, _)| *x == e).map(|(_, p)| *p));
        commands.entity(e).insert((PrimaryMonitor, StandInPrimary));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::window::HasWindows;

    fn monitor(x: i32, y: i32) -> Monitor {
        Monitor {
            name: Some(format!("m{x}_{y}")),
            physical_width: 1920,
            physical_height: 1080,
            physical_position: IVec2::new(x, y),
            refresh_rate_millihertz: Some(60_000),
            scale_factor: 1.0,
            video_modes: vec![],
        }
    }

    fn app(guard: bool) -> App {
        let mut app = App::new();
        if guard {
            app.add_plugins(MonitorGuardPlugin);
        }
        app
    }

    /// The render-142 exit: despawning the window's monitor despawned the window (stock), and
    /// does not with the guard.
    #[test]
    fn window_survives_its_monitor_going_away() {
        for guard in [false, true] {
            let mut app = app(guard);
            let world = app.world_mut();
            let mon = world.spawn(monitor(0, 0)).id();
            let win = world.spawn(Window::default()).id();
            world.entity_mut(win).insert(OnMonitor(mon));
            world.flush();
            assert_eq!(world.get::<HasWindows>(mon).is_some(), !guard, "guard={guard}: link state");
            world.despawn(mon);
            world.flush();
            assert_eq!(world.get_entity(win).is_ok(), guard, "guard={guard}: window alive after monitor despawn");
        }
    }

    #[test]
    fn stand_in_primary_follows_monitors() {
        let mut app = app(true);
        let a = app.world_mut().spawn((monitor(0, 0), PrimaryMonitor)).id();
        let b = app.world_mut().spawn(monitor(1920, 0)).id();
        app.update();
        assert!(app.world().get::<StandInPrimary>(b).is_none());
        // The primary display goes away: the remaining one stands in.
        app.world_mut().despawn(a);
        app.update();
        assert!(app.world().get::<PrimaryMonitor>(b).is_some() && app.world().get::<StandInPrimary>(b).is_some());
        // It reconnects (winit spawns a fresh, tagged entity): the stand-in steps down.
        let a2 = app.world_mut().spawn((monitor(0, 0), PrimaryMonitor)).id();
        app.update();
        assert!(app.world().get::<PrimaryMonitor>(b).is_none() && app.world().get::<StandInPrimary>(b).is_none());
        assert!(app.world().get::<PrimaryMonitor>(a2).is_some());
    }

    #[test]
    fn choose_primary_prefers_the_origin() {
        let (a, b, c) = (Entity::from_raw_u32(1).unwrap(), Entity::from_raw_u32(2).unwrap(), Entity::from_raw_u32(3).unwrap());
        assert_eq!(choose_primary(&[(a, IVec2::new(1920, 0)), (b, IVec2::ZERO)]), Some(b));
        assert_eq!(choose_primary(&[(a, IVec2::new(1920, 0)), (c, IVec2::new(-1280, 200))]), Some(c));
        assert_eq!(choose_primary(&[]), None);
    }
}
