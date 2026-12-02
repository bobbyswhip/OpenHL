//! Voice chat UI (docs/design/M9-voice-chat.md §9), in HL's own look (`ui_theme`): the **F1**
//! settings screen (input device, live mic meter with the voice-activation threshold, mode, PTT
//! key rebind, gain/volume, noise suppression, test mic, per-player mute), the HUD mic indicator,
//! the first-run hint, and the speaking bars over talking players' heads.

use std::sync::atomic::Ordering;

use bevy::prelude::*;
use shared::{
    combat::PlayerId,
    enemy::Creature,
    net::{Npc, PlayerName},
};

use super::{
    VoiceChat, VoicePrefs, VoiceUiState,
    capture::{MicSource, TxMode},
    key_label, key_name, talking_level,
};
use crate::{
    camera::{InputBlocked, OrbitCam},
    net::{NetStatus, RemoteView, avatar::RemoteAvatar},
    ui_theme::{self, FontRole, UiTheme},
};

pub struct VoiceUiPlugin {
    pub first_run: bool,
}

#[derive(Resource)]
struct FirstRun(bool);

impl Plugin for VoiceUiPlugin {
    fn build(&self, app: &mut App) {
        app.insert_resource(FirstRun(self.first_run))
            .add_systems(Startup, spawn_static)
            // The first-run hint waits for the loading screen (its 15 s would run out under it): the
            // standalone one (`Playable`) and the launcher's (`gameplay_active`: InGame only; it drew
            // over the launcher's loading screen, wincheck188).
            // `keys` (F1 toggles, `InputBlocked`) only in gameplay: under the launcher's menus an
            // F1 opened this screen over them and released the menus' input hold (RC21 play-test).
            .add_systems(Update, (keys.run_if(crate::launcher::gameplay_active), clicks, apply_prefs, rebuild, meter, hud, intro.run_if(crate::camera::Playable::now)).chain())
            .add_systems(PostUpdate, head_bars.after(bevy::transform::TransformSystems::Propagate));
    }
}

#[derive(Component)]
struct VoiceRoot;
#[derive(Component)]
struct VoiceBody;
#[derive(Component)]
struct MeterFill;
#[derive(Component)]
struct MeterMark;
#[derive(Component)]
struct HudMic;
#[derive(Component)]
struct IntroRoot;
#[derive(Component)]
struct HeadBars {
    avatar: Entity,
}
#[derive(Component)]
struct HeadBar(usize);

#[derive(Component, Clone, PartialEq, Debug)]
enum VoiceAct {
    Close,
    Device(Option<String>),
    Mode(TxMode),
    BindKey,
    Vad(f32),
    Gain(f32),
    Volume(f32),
    Denoise,
    TestMic,
    Mute(String, bool),
}

fn spawn_static(mut commands: Commands) {
    commands.spawn((
        VoiceRoot,
        Node {
            position_type: PositionType::Absolute,
            left: percent(18),
            right: percent(18),
            top: percent(8),
            bottom: percent(8),
            display: Display::None,
            flex_direction: FlexDirection::Column,
            ..default()
        },
        GlobalZIndex(520),
    ));
    commands.spawn((
        HudMic,
        Text::new(""),
        TextFont { font_size: 14.0.into(), ..default() },
        TextColor(Color::WHITE),
        TextShadow::default(),
        FontRole::Body,
        Node { position_type: PositionType::Absolute, right: px(14), bottom: px(8), ..default() },
    ));
}

/// F1 toggles the screen, Esc closes it; push-to-talk; the "press a key" rebind.
fn keys(
    keys: Res<ButtonInput<KeyCode>>,
    mut ui: ResMut<VoiceUiState>,
    mut prefs: ResMut<VoicePrefs>,
    vc: Res<VoiceChat>,
    mut root: Query<&mut Node, With<VoiceRoot>>,
    mut blocked: ResMut<InputBlocked>,
    hl_settings: Option<ResMut<crate::hlui::settings::HlSettingsUi>>,
) {
    if ui.capturing_key {
        if keys.just_pressed(KeyCode::Escape) {
            ui.capturing_key = false;
        } else if let Some(k) = keys.get_just_pressed().find_map(|k| key_name(*k)) {
            prefs.ptt_key = k.to_owned();
            ui.capturing_key = false;
            prefs.save();
        }
        return;
    }
    let was = ui.open;
    // With HL's screens on, F1 opens HL's settings on the voice chat page (HL's own rows,
    // `hlui::settings`); Shift+F1 keeps this screen (per-player mute, mic meter).
    let shift = keys.pressed(KeyCode::ShiftLeft) || keys.pressed(KeyCode::ShiftRight);
    if keys.just_pressed(KeyCode::F1)
        && !shift
        && !ui.open
        && crate::hlui::enabled()
        && let Some(mut hs) = hl_settings
    {
        hs.open = !hs.open;
        hs.page = crate::hlui::settings::VOICE_PAGE;
        blocked.0 = hs.open;
        ui.intro_until = Some(0.0);
    } else if keys.just_pressed(KeyCode::F1) {
        ui.open = !ui.open;
    } else if ui.open && keys.just_pressed(KeyCode::Escape) {
        ui.open = false;
    }
    if ui.open != was {
        if ui.open {
            ui.devices = super::capture::list_input_devices();
            ui.intro_until = Some(0.0); // opening the screen dismisses the hint
        } else {
            vc.capture.loopback.store(false, Ordering::Relaxed);
        }
        if let Ok(mut n) = root.single_mut() {
            n.display = if ui.open { Display::Flex } else { Display::None };
        }
        blocked.0 = ui.open;
    }
    vc.capture.ptt.store(keys.pressed(prefs.ptt()), Ordering::Relaxed);
}

fn clicks(buttons: Query<(&Interaction, &VoiceAct), Changed<Interaction>>, mut ui: ResMut<VoiceUiState>, mut prefs: ResMut<VoicePrefs>, vc: Res<VoiceChat>, mut root: Query<&mut Node, With<VoiceRoot>>, mut blocked: ResMut<InputBlocked>) {
    let mut changed = false;
    for (i, act) in &buttons {
        if *i != Interaction::Pressed {
            continue;
        }
        changed = true;
        match act {
            VoiceAct::Close => {
                ui.open = false;
                vc.capture.loopback.store(false, Ordering::Relaxed);
                if let Ok(mut n) = root.single_mut() {
                    n.display = Display::None;
                }
                blocked.0 = false;
                changed = false;
            }
            VoiceAct::Device(d) => prefs.device = d.clone(),
            VoiceAct::Mode(m) => prefs.mode = *m,
            VoiceAct::BindKey => {
                ui.capturing_key = true;
                changed = false;
            }
            VoiceAct::Vad(d) => prefs.vad_threshold_db = (prefs.vad_threshold_db + d).clamp(-70.0, -10.0),
            VoiceAct::Gain(d) => prefs.mic_gain = ((prefs.mic_gain * 10.0).round() / 10.0 + d).clamp(0.1, 4.0),
            VoiceAct::Volume(d) => prefs.volume_db = (prefs.volume_db + d).clamp(-30.0, 12.0),
            VoiceAct::Denoise => prefs.noise_suppression = !prefs.noise_suppression,
            VoiceAct::TestMic => {
                let on = !vc.capture.loopback.load(Ordering::Relaxed);
                vc.capture.loopback.store(on, Ordering::Relaxed);
                changed = false;
            }
            VoiceAct::Mute(name, mute) => {
                prefs.muted.retain(|m| !m.eq_ignore_ascii_case(name));
                if *mute {
                    prefs.muted.push(name.clone());
                }
            }
        }
    }
    if changed {
        prefs.save();
    }
}

/// Settings → the running capture.
fn apply_prefs(prefs: Res<VoicePrefs>, vc: Res<VoiceChat>) {
    if !prefs.is_changed() {
        return;
    }
    let c = &vc.capture;
    c.set_mode(prefs.mode);
    c.set_vad_threshold_db(prefs.vad_threshold_db);
    c.set_gain(prefs.mic_gain);
    c.denoise.store(prefs.noise_suppression, Ordering::Relaxed);
    let want = MicSource::Device(prefs.device.clone());
    let cur = c.source.lock().unwrap().clone();
    if !cur.is_virtual() && cur != want {
        c.set_source(want);
    }
}

fn rebuild(
    mut commands: Commands,
    ui: Res<VoiceUiState>,
    prefs: Res<VoicePrefs>,
    vc: Res<VoiceChat>,
    theme: Res<UiTheme>,
    root: Query<Entity, With<VoiceRoot>>,
    old: Query<Entity, With<VoiceBody>>,
    players: Query<&PlayerName, (With<RemoteView>, With<PlayerId>, Without<Npc>, Without<Creature>)>,
    mut last: Local<String>,
) {
    let status = vc.capture.status.lock().unwrap().clone();
    let loopback = vc.capture.loopback.load(Ordering::Relaxed);
    let mut names: Vec<String> = players.iter().map(|p| p.0.clone()).collect();
    names.sort();
    let key = format!("{}|{prefs:?}|{:?}|{status:?}|{}|{loopback}|{names:?}", ui.open, ui.devices, ui.capturing_key);
    if !ui.open || !theme.settled() || key == *last {
        if !ui.open {
            last.clear();
        }
        return;
    }
    *last = key;
    let Ok(root) = root.single() else { return };
    for e in &old {
        commands.entity(e).despawn();
    }
    let body = commands.spawn((VoiceBody, Node { width: percent(100), height: percent(100), ..default() }, ChildOf(root))).id();
    let panel = ui_theme::spawn_panel(
        &mut commands,
        body,
        &theme,
        Node { flex_direction: FlexDirection::Column, width: percent(100), padding: UiRect::all(px(22)), row_gap: px(8), overflow: Overflow::clip_y(), ..default() },
    );
    let row = |commands: &mut Commands, parent: Entity| {
        commands.spawn((Node { flex_direction: FlexDirection::Row, flex_wrap: FlexWrap::Wrap, align_items: AlignItems::Center, column_gap: px(6), ..default() }, ChildOf(parent))).id()
    };
    let label = |commands: &mut Commands, parent: Entity, s: String, color: Color| {
        commands.spawn((theme.text(s, 15.0, color, FontRole::Body), Node { min_width: px(170), ..default() }, ChildOf(parent)));
    };

    let header = commands.spawn((Node { flex_direction: FlexDirection::Row, justify_content: JustifyContent::SpaceBetween, align_items: AlignItems::Center, ..default() }, ChildOf(panel))).id();
    commands.spawn((theme.text("Voice", 30.0, theme.gold, FontRole::Header), ChildOf(header)));
    ui_theme::spawn_button(&mut commands, header, &theme, "Close [Esc]", VoiceAct::Close, false, 15.0);
    ui_theme::spawn_divider(&mut commands, panel, &theme, "divider", 520.0);

    // Microphone status / error.
    match (&status.error, &status.device) {
        (Some(e), _) => {
            commands.spawn((theme.text(format!("Microphone: {e}"), 15.0, theme.error, FontRole::Body), ChildOf(panel)));
        }
        (None, Some(d)) => {
            commands.spawn((theme.text(format!("Microphone: {d}"), 15.0, theme.text, FontRole::Body), ChildOf(panel)));
        }
        (None, None) => {
            commands.spawn((theme.text("Microphone: opening…", 15.0, theme.dim, FontRole::Body), ChildOf(panel)));
        }
    }

    // Device.
    let r = row(&mut commands, panel);
    label(&mut commands, r, "Input device".into(), theme.gold);
    ui_theme::spawn_button(&mut commands, r, &theme, "System default", VoiceAct::Device(None), prefs.device.is_none(), 12.0);
    for d in &ui.devices {
        let short: String = d.chars().take(38).collect();
        ui_theme::spawn_button(&mut commands, r, &theme, &short, VoiceAct::Device(Some(d.clone())), prefs.device.as_deref() == Some(d.as_str()), 12.0);
    }
    if ui.devices.is_empty() {
        commands.spawn((theme.text("(no input devices found)", 13.0, theme.error, FontRole::Body), ChildOf(r)));
    }

    // Meter.
    let r = row(&mut commands, panel);
    label(&mut commands, r, "Mic level".into(), theme.gold);
    let bar = commands
        .spawn((Node { width: px(320), height: px(14), overflow: Overflow::clip(), ..default() }, BackgroundColor(Color::BLACK.with_alpha(0.6)), ChildOf(r)))
        .id();
    commands.spawn((MeterFill, Node { width: percent(0), height: percent(100), ..default() }, BackgroundColor(theme.gold), ChildOf(bar)));
    commands.spawn((MeterMark, Node { position_type: PositionType::Absolute, left: percent(50), width: px(2), height: percent(100), ..default() }, BackgroundColor(theme.error), ChildOf(bar)));
    let test = if loopback { "Stop test" } else { "Test mic (hear yourself)" };
    ui_theme::spawn_button(&mut commands, r, &theme, test, VoiceAct::TestMic, loopback, 12.0);

    // Mode.
    let r = row(&mut commands, panel);
    label(&mut commands, r, "Transmit".into(), theme.gold);
    for m in [TxMode::PushToTalk, TxMode::VoiceActivation, TxMode::Off] {
        ui_theme::spawn_button(&mut commands, r, &theme, m.label(), VoiceAct::Mode(m), prefs.mode == m, 12.0);
    }
    let r = row(&mut commands, panel);
    label(&mut commands, r, "Push-to-talk key".into(), theme.gold);
    let k = if ui.capturing_key { "Press a key… (Esc cancels)".to_owned() } else { key_label(&prefs.ptt_key) };
    ui_theme::spawn_button(&mut commands, r, &theme, &k, VoiceAct::BindKey, ui.capturing_key, 12.0);

    let stepper = |commands: &mut Commands, title: &str, value: String, down: VoiceAct, up: VoiceAct| {
        let r = row(commands, panel);
        label(commands, r, title.into(), theme.gold);
        ui_theme::spawn_button(commands, r, &theme, "-", down, false, 12.0);
        commands.spawn((theme.text(value, 15.0, theme.text, FontRole::Body), Node { min_width: px(90), justify_content: JustifyContent::Center, ..default() }, ChildOf(r)));
        ui_theme::spawn_button(commands, r, &theme, "+", up, false, 12.0);
    };
    stepper(&mut commands, "Activation threshold", format!("{:.0} dB", prefs.vad_threshold_db), VoiceAct::Vad(-2.0), VoiceAct::Vad(2.0));
    stepper(&mut commands, "Mic gain", format!("{:.1}x", prefs.mic_gain), VoiceAct::Gain(-0.1), VoiceAct::Gain(0.1));
    stepper(&mut commands, "Voice volume", format!("{:+.0} dB", prefs.volume_db), VoiceAct::Volume(-2.0), VoiceAct::Volume(2.0));
    let r = row(&mut commands, panel);
    label(&mut commands, r, "Noise suppression".into(), theme.gold);
    ui_theme::spawn_button(&mut commands, r, &theme, if prefs.noise_suppression { "On" } else { "Off" }, VoiceAct::Denoise, prefs.noise_suppression, 12.0);

    // Players nearby.
    ui_theme::spawn_divider(&mut commands, panel, &theme, "divider", 520.0);
    commands.spawn((theme.text("Players nearby", 18.0, theme.gold, FontRole::Header), ChildOf(panel)));
    if names.is_empty() {
        commands.spawn((theme.text("(nobody in earshot)", 13.0, theme.dim, FontRole::Body), ChildOf(panel)));
    }
    for n in names {
        let r = row(&mut commands, panel);
        let muted = prefs.is_muted(&n);
        label(&mut commands, r, n.clone(), if muted { theme.dim } else { theme.text });
        ui_theme::spawn_button(&mut commands, r, &theme, if muted { "Unmute" } else { "Mute" }, VoiceAct::Mute(n, !muted), muted, 12.0);
    }
    commands.spawn((
        theme.text("Voice goes only to players near you, through the game server. Nothing is recorded.", 12.0, theme.dim, FontRole::BodyItalic),
        ChildOf(panel),
    ));
}

/// Live mic meter (no rebuild): level 0..1 over −60..0 dBFS, threshold marker.
fn meter(vc: Res<VoiceChat>, prefs: Res<VoicePrefs>, ui: Res<VoiceUiState>, mut fill: Query<&mut Node, (With<MeterFill>, Without<MeterMark>)>, mut mark: Query<&mut Node, (With<MeterMark>, Without<MeterFill>)>) {
    if !ui.open {
        return;
    }
    let pct = |db: f32| ((db + 60.0) / 60.0).clamp(0.0, 1.0) * 100.0;
    for mut n in &mut fill {
        n.width = percent(pct(vc.capture.level_db()));
    }
    for mut n in &mut mark {
        n.left = percent(pct(prefs.vad_threshold_db));
    }
}

/// Bottom-right mic indicator (online only).
fn hud(vc: Res<VoiceChat>, prefs: Res<VoicePrefs>, status: Option<Res<NetStatus>>, ui: Res<VoiceUiState>, theme: Res<UiTheme>, mut q: Query<(&mut Text, &mut TextColor, &mut TextFont), With<HudMic>>) {
    let Ok((mut text, mut color, mut font)) = q.single_mut() else { return };
    let online = status.as_ref().is_some_and(|s| s.joined_as.is_some());
    let c = &vc.capture;
    let err = c.status.lock().unwrap().error.clone();
    let key = key_label(&prefs.ptt_key);
    let (s, col) = if !online && !ui.open {
        (String::new(), theme.text)
    } else if let Some(e) = err {
        (format!("Voice: {e}  (F1)"), theme.error)
    } else if c.transmitting.load(Ordering::Relaxed) {
        let bars = (super::openness(c.level_db()) * 5.0).round() as usize;
        (format!("Talking {}", "|".repeat(bars.max(1))), theme.gold)
    } else {
        match c.mode() {
            TxMode::Off => ("Voice: mic off  (F1)".to_owned(), theme.dim),
            TxMode::PushToTalk => (format!("Voice: hold {key} to talk  (F1)"), theme.dim),
            TxMode::VoiceActivation => ("Voice: voice activation  (F1)".to_owned(), theme.dim),
            TxMode::Open => ("Voice: open mic".to_owned(), theme.dim),
        }
    };
    if text.0 != s {
        text.0 = s;
    }
    if color.0 != col {
        color.0 = col;
    }
    let f = theme.font(FontRole::Body);
    if font.font != f {
        font.font = f;
    }
}

/// First run: a themed hint once in game, for 15 s or until F1.
fn intro(
    mut commands: Commands,
    time: Res<Time<Real>>,
    first: Res<FirstRun>,
    mut ui: ResMut<VoiceUiState>,
    mut prefs: ResMut<VoicePrefs>,
    status: Option<Res<NetStatus>>,
    theme: Res<UiTheme>,
    existing: Query<Entity, With<IntroRoot>>,
    game: Option<Res<State<crate::launcher::GameState>>>,
) {
    if !first.0 || prefs.seen_intro || !theme.settled() {
        return;
    }
    // Only in the game: never over the launcher's loading screen or menus (one left up when the
    // player leaves goes, and shows again in the next game).
    if !crate::launcher::gameplay_active(game) {
        if let Ok(e) = existing.single() {
            commands.entity(e).despawn();
            ui.intro_until = None;
        }
        return;
    }
    let online = status.as_ref().is_some_and(|s| s.joined_as.is_some());
    let now = time.elapsed_secs();
    match (ui.intro_until, existing.single()) {
        (None, Err(_)) if online => {
            let root = commands.spawn((IntroRoot, Node { position_type: PositionType::Absolute, top: px(70), left: percent(30), right: percent(30), ..default() }, GlobalZIndex(510))).id();
            let panel = ui_theme::spawn_panel(&mut commands, root, &theme, Node { flex_direction: FlexDirection::Column, padding: UiRect::all(px(14)), row_gap: px(4), width: percent(100), align_items: AlignItems::Center, ..default() });
            commands.spawn((theme.text("Voice chat", 22.0, theme.gold, FontRole::Header), ChildOf(panel)));
            commands.spawn((theme.text(format!("Hold {} to talk to players near you.", key_label(&prefs.ptt_key)), 16.0, theme.text, FontRole::Body), ChildOf(panel)));
            commands.spawn((theme.text("F1: microphone, voice activation, volumes, mute.", 14.0, theme.dim, FontRole::Body), ChildOf(panel)));
            ui.intro_until = Some(now + 15.0);
            info!("voice: first-run hint shown");
        }
        (Some(until), Ok(e)) if now >= until => {
            commands.entity(e).despawn();
            prefs.seen_intro = true;
            prefs.save();
        }
        (Some(until), Err(_)) if now >= until && until > 0.0 => {
            prefs.seen_intro = true;
            prefs.save();
        }
        _ => {}
    }
}

/// Three small gold bars above a talking player's name tag, following their voice level.
fn head_bars(
    mut commands: Commands,
    vc: Res<VoiceChat>,
    theme: Res<UiTheme>,
    cam: Query<(&Camera, &GlobalTransform), With<OrbitCam>>,
    avatars: Query<(Entity, &RemoteAvatar, &GlobalTransform)>,
    ids: Query<&PlayerId, (Without<Npc>, Without<Creature>)>,
    mut tags: Query<(Entity, &HeadBars, &mut Node, &mut Visibility, &Children)>,
    mut bars: Query<(&HeadBar, &mut Node), Without<HeadBars>>,
    time: Res<Time<Real>>,
) {
    let cam = cam.single().ok();
    // New avatars get a (hidden) bar group; gone avatars lose theirs.
    for (av, ra, _) in &avatars {
        if ids.get(ra.data).is_ok() && !tags.iter().any(|t| t.1.avatar == av) {
            let root = commands
                .spawn((HeadBars { avatar: av }, Node { position_type: PositionType::Absolute, column_gap: px(2), align_items: AlignItems::FlexEnd, height: px(14), ..default() }, Visibility::Hidden))
                .id();
            for i in 0..3 {
                commands.spawn((HeadBar(i), Node { width: px(4), height: px(4), ..default() }, BackgroundColor(theme.gold), ChildOf(root)));
            }
        }
    }
    let t = time.elapsed_secs();
    for (e, hb, mut node, mut vis, children) in &mut tags {
        let Ok((_, ra, tf)) = avatars.get(hb.avatar) else {
            commands.entity(e).despawn();
            continue;
        };
        let level = ids.get(ra.data).ok().and_then(|id| talking_level(&vc, id.0));
        let mut shown = false;
        if let (Some(level), Some((camera, cam_tf))) = (level, cam) {
            let head = tf.translation() + Vec3::Y * 1.05;
            if head.distance(cam_tf.translation()) < 40.0
                && let Ok(p) = camera.world_to_viewport(cam_tf, head)
            {
                node.left = px(p.x - 8.0);
                node.top = px(p.y - 38.0);
                shown = true;
                for c in children.iter() {
                    if let Ok((b, mut bn)) = bars.get_mut(c) {
                        // Each bar wobbles a little around the level so it reads as "speaking".
                        let w = 0.6 + 0.4 * (t * 9.0 + b.0 as f32 * 2.1).sin().abs();
                        bn.height = px(3.0 + 11.0 * (level * w).max(0.15));
                    }
                }
            }
        }
        let want = if shown { Visibility::Inherited } else { Visibility::Hidden };
        if *vis != want {
            *vis = want;
        }
    }
}
