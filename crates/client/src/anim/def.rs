//! `assets/animsets/<type>.ron`: the per-creature-type animation table.
//!
//! The file holds names and paths only (never game data): which skeleton the
//! set is for, where the converted clips live, which clip plays in which state,
//! and when to switch states. See `assets/animsets/biped.ron` for a commented
//! example.

use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use serde::Deserialize;

/// One animation set (one creature type).
#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub struct AnimSetDef {
    /// Skeleton asset path the clips were converted against (checked against
    /// each clip's sidecar `skeleton`; clips retarget by joint name only within
    /// one skeleton family).
    pub skeleton: String,
    /// Bone carrying root motion (`Reference` on the biped, `root` on the hippogriff).
    pub root_bone: String,
    /// Directory holding the clip glbs. `${VAR}` is expanded from the
    /// environment; a relative path is relative to the .ron file.
    pub clip_dir: String,
    /// Optional bones used by the viewer's foot-slide check (debug only).
    #[serde(default)]
    pub foot_bones: Vec<String>,
    /// M4c voices: facial-rig bones (baked into the same skeleton, not a separate head skeleton on the
    /// biped). When non-empty, every state clip's graph node is masked off this group (mask group 0) so
    /// body animation never touches the face, leaving it exclusively for the voice module's additive
    /// lip-sync layer (`crates/client/src/voice`). Empty = no face rig (e.g. non-humanoid sets).
    #[serde(default)]
    pub face_bones: Vec<String>,
    /// M6: the bone whose subtree (itself included, face excluded) is the upper
    /// body for `Upper` overlays (mask group 1; everything else is group 2).
    #[serde(default)]
    pub upper_body_root: Option<String>,
    /// M6: clips played over the state machine on request (casts, Protego, hit
    /// reactions, knock-out): see [`OverlayDef`] and `anim::AnimOverlay`.
    #[serde(default)]
    pub overlays: Vec<OverlayDef>,
    pub clips: Vec<ClipDef>,
    /// State the machine starts in.
    pub initial: String,
    pub states: Vec<StateDef>,
    /// Checked in order each frame against the current state; first match wins.
    #[serde(default)]
    pub transitions: Vec<TransitionDef>,
}

#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub struct ClipDef {
    /// Logical name used by states.
    pub name: String,
    /// glb path relative to `clip_dir` (its first animation is used).
    pub file: String,
    #[serde(default)]
    pub looping: bool,
    #[serde(default)]
    pub root_motion: RootMotion,
    /// Speed (m/s) the clip's feet travel at when played at rate 1. `None` =
    /// measured from the root bone's horizontal displacement / duration at load
    /// (before stripping). Only used by synced 1D blends.
    #[serde(default)]
    pub ref_speed: Option<f32>,
    /// Added to the shared normalized phase (0..1) of a synced blend, to line up
    /// foot contacts between clips that don't start on the same foot.
    #[serde(default)]
    pub phase_offset: f32,
}

/// M6: a clip layered over the locomotion state machine.
#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub struct OverlayDef {
    pub name: String,
    pub clip: String,
    /// `Upper`: only the upper body (legs keep walking); `Full`: everything but the face.
    #[serde(default)]
    pub body: OverlayBody,
    #[serde(default = "one")]
    pub speed: f32,
    /// Fade in / out seconds.
    #[serde(default = "tenth")]
    pub blend_in: f32,
    #[serde(default = "fifth")]
    pub blend_out: f32,
    /// Start this far into the clip / stop at this time (seconds; `None` = clip end).
    #[serde(default)]
    pub start: f32,
    #[serde(default)]
    pub end: Option<f32>,
    /// Overlay to continue with when this one ends (e.g. a fall into a lying hold).
    #[serde(default)]
    pub then: Option<String>,
}

#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OverlayBody {
    #[default]
    Upper,
    Full,
}

fn tenth() -> f32 {
    0.1
}
fn fifth() -> f32 {
    0.2
}

/// What to do with the root bone's translation track at load.
#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RootMotion {
    /// Leave the clip untouched.
    Keep,
    /// Pin X/Z to the first key, keep Y (the controller moves the body).
    #[default]
    Strip,
    /// Pin X/Y/Z to the first key.
    StripAll,
    /// Drop the root's translation track: the root stays at its reference pose, which is UE's
    /// `RootMotionRootLock::RefPose` for a root-motion clip. `Hu_Broom_FlyNoStirrups_Turbo_Fwd` holds
    /// `Reference` at a constant (0, 17.4, -17.2) cm that HL never shows. Kept, it lifted the
    /// turbo rider 17 cm off the shaft.
    Lock,
}

#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub struct StateDef {
    pub name: String,
    pub motion: Motion,
    /// Playback rate multiplier for the state's clips (on top of rate sync).
    #[serde(default = "one")]
    pub speed: f32,
}

fn one() -> f32 {
    1.0
}
fn yes() -> bool {
    true
}

#[derive(Deserialize, Debug, Clone)]
pub enum Motion {
    /// A single clip; loops or holds its last frame per the clip's `looping`.
    Clip(String),
    /// 1D blend over an input. `points` are (clip, input value where that clip
    /// has full weight), sorted ascending by value.
    Blend1D {
        param: Param,
        points: Vec<(String, f32)>,
        /// Share one normalized phase between clips that have a reference speed
        /// and set its rate from the input so the feet don't slide.
        #[serde(default = "yes")]
        sync: bool,
        /// Clamp for the synced playback rate (relative to each clip's own speed).
        #[serde(default)]
        min_rate: Option<f32>,
        #[serde(default)]
        max_rate: Option<f32>,
    },
}

#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Param {
    GroundSpeed,
    VerticalSpeed,
    /// M3b: full speed (m/s), e.g. broom flight.
    Speed,
}

#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub struct TransitionDef {
    /// Source states; `"*"` = any state other than `to`.
    pub from: Vec<String>,
    pub to: String,
    /// All must hold.
    pub when: Vec<Cond>,
    /// Crossfade seconds.
    #[serde(default)]
    pub blend: f32,
}

#[derive(Deserialize, Debug, Clone, Copy, PartialEq)]
pub enum Cond {
    Grounded,
    Airborne,
    /// `Locomotion::vertical_speed` (m/s, +up).
    VerticalSpeedAbove(f32),
    VerticalSpeedBelow(f32),
    GroundSpeedAbove(f32),
    GroundSpeedBelow(f32),
    /// The current state's (single) clip reached its end. Never true for blends.
    ClipFinished,
    /// Seconds left in the current state's (single, non-looping) clip.
    TimeRemainingBelow(f32),
    /// Seconds spent in the current state.
    StateTimeAbove(f32),
    /// M3b: flying a broom (`Locomotion::mode`). While on a broom only
    /// transitions that name `OnBroom` are considered, so ground rules
    /// (jump, fall, land) never fire mid-flight.
    OnBroom,
    /// M3b: on foot (not on a broom or a mount). Also true once a swim ends (`mode`
    /// goes back to `Ground`), so the existing on-foot exit transitions cover swimming.
    OnFoot,
    /// M3b: swimming (`Locomotion::mode` is `Swim`, set by the server, not a button).
    /// While swimming only transitions naming `Swimming` are considered.
    Swimming,
    /// M3b: riding a mount (ground or air). While mounted only transitions
    /// naming `Mounted` or `MountFlying` are considered.
    Mounted,
    /// M3b: the mount is flying.
    MountFlying,
    /// M3b: mounted on this particular kind (hippogriff / graphorn / thestral), so each
    /// kind's own rider states only fire for that kind (`Mounted` alone is kind-agnostic).
    MountIs(shared::flight::MountKind),
    /// M4a: sitting in a real seat (NPCs only). While seated only transitions
    /// naming `Seated` or `Standing` are considered, so ground rules (jump,
    /// fall, land) never fire mid-sit.
    Seated,
    /// M4a: not sitting.
    Standing,
    /// Traversal polish: the movement phase playing (`Locomotion::phase`: mount, dismount,
    /// broom touchdown, hard landing, graphorn charge).
    PhaseIs(shared::flight::MovePhase),
    /// Wading amount (`Locomotion::wading`, 0..1).
    WadingAbove(f32),
    WadingBelow(f32),
    /// Speed (m/s, downwards) of the last touchdown: the fastest fall of the airtime that just
    /// ended (tracked per character by the machine itself, so remote players get it too).
    LandImpactAbove(f32),
    LandImpactBelow(f32),
}

/// A definition plus where it came from.
#[derive(Debug, Clone)]
pub struct LoadedDef {
    pub name: String,
    pub file: PathBuf,
    pub clip_dir: PathBuf,
    pub def: AnimSetDef,
}

/// Where `<name>.ron` is looked for, in order.
pub fn search_dirs() -> Vec<PathBuf> {
    let mut v = vec![];
    if let Some(d) = std::env::var_os("OPENHL_ANIMSETS") {
        v.push(PathBuf::from(d));
    }
    v.push(PathBuf::from("assets").join("animsets"));
    if let Some(d) = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)) {
        v.push(d.join("assets").join("animsets"));
    }
    // Dev fallback: the repo this binary was built from.
    v.push(Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..").join("assets").join("animsets"));
    v
}

/// Loads a set by name (`biped`) or by path to a `.ron` file.
pub fn load(name_or_path: &str) -> anyhow::Result<LoadedDef> {
    let direct = Path::new(name_or_path);
    let file = if direct.extension().is_some_and(|e| e == "ron") {
        if !direct.is_file() {
            bail!("animset file not found: {}", direct.display());
        }
        direct.to_path_buf()
    } else {
        let dirs = search_dirs();
        dirs.iter()
            .map(|d| d.join(format!("{name_or_path}.ron")))
            .find(|p| p.is_file())
            .with_context(|| format!("animset '{name_or_path}' not found in {dirs:?}"))?
    };
    let file = std::path::absolute(&file)?;
    let text = std::fs::read_to_string(&file).with_context(|| format!("reading {}", file.display()))?;
    let def: AnimSetDef = ron::from_str(&text).with_context(|| format!("parsing {}", file.display()))?;
    validate(&def).with_context(|| format!("in {}", file.display()))?;
    let name = file.file_stem().map_or_else(|| name_or_path.to_owned(), |s| s.to_string_lossy().into_owned());
    let expanded = expand_env(&def.clip_dir)?;
    let clip_dir = if Path::new(&expanded).is_absolute() {
        PathBuf::from(expanded)
    } else {
        file.parent().unwrap_or(Path::new(".")).join(expanded)
    };
    Ok(LoadedDef { name, file, clip_dir, def })
}

/// wasm32 (docs/design/web-client.md): like [`load`], but for when the `.ron` text is
/// already in hand (fetched over HTTP, or a File-System-Access read) instead of found
/// on disk, and `clip_dir` is wherever the web build's asset source for the clips
/// actually points (an HTTP root or picked-folder handle) — `${VAR}` env expansion is
/// a native-only concept, so the def's own `clip_dir` field is ignored here.
#[cfg(target_arch = "wasm32")]
pub fn load_from_text(name: &str, ron_text: &str, clip_dir: PathBuf) -> anyhow::Result<LoadedDef> {
    let def: AnimSetDef = ron::from_str(ron_text).with_context(|| format!("parsing {name}.ron"))?;
    validate(&def).with_context(|| format!("in {name}.ron"))?;
    Ok(LoadedDef { name: name.to_owned(), file: PathBuf::from(format!("{name}.ron")), clip_dir, def })
}

/// `${VAR}` expansion. `${OPENHL_HOME}` is the per-user data folder on every OS
/// (`shared::paths::openhl_home`: `OPENHL_HOME` if set, else `%LOCALAPPDATA%\OpenHL` /
/// `~/.local/share/OpenHL` / `~/Library/Application Support/OpenHL`). A clip dir there is only
/// a name: its clips are decoded from the install into the runtime cache (`skel_native`), so
/// the folder itself never has to exist.
fn expand_env(s: &str) -> anyhow::Result<String> {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find("${") {
        out.push_str(&rest[..i]);
        let end = rest[i..].find('}').context("unterminated ${ in clip_dir")? + i;
        let var = &rest[i + 2..end];
        #[cfg(not(target_arch = "wasm32"))]
        if var == "OPENHL_HOME" {
            out.push_str(&shared::paths::openhl_home().context("clip_dir: no per-user data folder")?.to_string_lossy());
            rest = &rest[end + 1..];
            continue;
        }
        out.push_str(&std::env::var(var).with_context(|| format!("clip_dir: environment variable {var} not set"))?);
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

fn validate(d: &AnimSetDef) -> anyhow::Result<()> {
    let clip = |n: &str| d.clips.iter().any(|c| c.name == n);
    let state = |n: &str| d.states.iter().any(|s| s.name == n);
    if !state(&d.initial) {
        bail!("initial state '{}' is not defined", d.initial);
    }
    for s in &d.states {
        match &s.motion {
            Motion::Clip(c) if !clip(c) => bail!("state {}: unknown clip '{c}'", s.name),
            Motion::Clip(_) => {}
            Motion::Blend1D { points, .. } => {
                if points.is_empty() {
                    bail!("state {}: Blend1D needs at least one point", s.name);
                }
                if let Some((c, _)) = points.iter().find(|(c, _)| !clip(c)) {
                    bail!("state {}: unknown clip '{c}'", s.name);
                }
                if points.windows(2).any(|w| w[1].1 <= w[0].1) {
                    bail!("state {}: Blend1D points must be strictly ascending", s.name);
                }
            }
        }
    }
    for t in &d.transitions {
        if !state(&t.to) {
            bail!("transition to unknown state '{}'", t.to);
        }
        if let Some(f) = t.from.iter().find(|f| *f != "*" && !state(f)) {
            bail!("transition from unknown state '{f}'");
        }
    }
    for o in &d.overlays {
        if !clip(&o.clip) {
            bail!("overlay {}: unknown clip '{}'", o.name, o.clip);
        }
        if let Some(t) = &o.then
            && !d.overlays.iter().any(|x| x.name == *t)
        {
            bail!("overlay {}: unknown `then` overlay '{t}'", o.name);
        }
    }
    if d.overlays.iter().any(|o| o.body == OverlayBody::Upper) && d.upper_body_root.is_none() {
        bail!("Upper overlays need `upper_body_root`");
    }
    Ok(())
}

/// Takes the clips named in `gone` out of a set (a clip the install couldn't provide) with
/// everything that plays them: the states using them, the transitions into those states (and
/// those states from `from` lists; a rule left with no source is dropped), the overlays (a `then`
/// to a dropped overlay ends there). Errors when what is left no longer validates (the initial
/// state was among them): then the set really can't run. Returns the dropped states.
pub fn drop_clips(d: &mut AnimSetDef, gone: &[String]) -> anyhow::Result<Vec<String>> {
    let lost = |c: &String| gone.contains(c);
    d.clips.retain(|c| !lost(&c.name));
    let mut states = vec![];
    d.states.retain(|s| {
        let uses = match &s.motion {
            Motion::Clip(c) => lost(c),
            Motion::Blend1D { points, .. } => points.iter().any(|(c, _)| lost(c)),
        };
        if uses {
            states.push(s.name.clone());
        }
        !uses
    });
    d.transitions.retain_mut(|t| {
        if states.contains(&t.to) {
            return false;
        }
        let had = t.from.len();
        t.from.retain(|f| !states.contains(f));
        had == 0 || !t.from.is_empty()
    });
    let overlays: Vec<String> = d.overlays.iter().filter(|o| lost(&o.clip)).map(|o| o.name.clone()).collect();
    d.overlays.retain(|o| !overlays.contains(&o.name));
    for o in &mut d.overlays {
        if o.then.as_ref().is_some_and(|t| overlays.contains(t)) {
            o.then = None;
        }
    }
    validate(d)?;
    Ok(states)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every shipped anim set parses and validates (G03 added HL's Accio / Descendo / frozen
    /// reactions to `biped.ron`; a typo there would only surface at runtime otherwise).
    #[test]
    fn shipped_animsets_parse_and_validate() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/animsets");
        let mut n = 0;
        for e in std::fs::read_dir(&dir).unwrap() {
            let p = e.unwrap().path();
            if p.extension().is_some_and(|x| x == "ron") {
                let text = std::fs::read_to_string(&p).unwrap();
                let def: AnimSetDef = ron::from_str(&text).unwrap_or_else(|err| panic!("{}: {err}", p.display()));
                validate(&def).unwrap_or_else(|err| panic!("{}: {err:#}", p.display()));
                n += 1;
            }
        }
        assert!(n > 10, "only {n} anim sets found in {}", dir.display());
    }

    /// rc95: a clip the install can't provide costs only its own states (the four traversal clips
    /// here), never the whole biped set; losing the initial state's clip still fails.
    #[test]
    fn biped_survives_losing_the_traversal_clips() {
        let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/animsets/biped.ron");
        let def: AnimSetDef = ron::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
        let mut d = def.clone();
        let gone: Vec<String> = ["trav_stepup", "trav_climb", "trav_climb_high", "trav_vault"].map(String::from).to_vec();
        let mut states = drop_clips(&mut d, &gone).expect("biped still valid");
        states.sort();
        assert_eq!(states, ["TravClimb", "TravClimbHigh", "TravStepUp", "TravVault"]);
        assert!(!d.transitions.iter().any(|t| t.to.starts_with("Trav") || t.from.iter().any(|f| f.starts_with("Trav"))));
        assert_eq!(d.states.len() + 4, def.states.len());
        // Only the traversal rules went (7 of them).
        assert_eq!(d.transitions.len() + 7, def.transitions.len());
        let initial = def.states.iter().find(|s| s.name == def.initial).unwrap();
        let first = match &initial.motion {
            Motion::Clip(c) => c.clone(),
            Motion::Blend1D { points, .. } => points[0].0.clone(),
        };
        assert!(drop_clips(&mut def.clone(), &[first]).is_err(), "losing the initial state must fail the set");
    }

    /// RC26 (render-134 F): while on a broom only rules naming `OnBroom` are considered, so every
    /// broom state but the flight itself needs an `OnBroom` exit, or a remount during the
    /// touchdown / step-off / jump-off clip holds that clip's last frame for the whole flight.
    #[test]
    fn biped_broom_states_have_an_on_broom_exit() {
        let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/animsets/biped.ron");
        let def: AnimSetDef = ron::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
        let broom: Vec<&str> = def.states.iter().map(|s| s.name.as_str()).filter(|n| n.starts_with("Broom") && *n != "BroomFly").collect();
        assert!(broom.len() >= 6, "{broom:?}");
        for st in broom {
            assert!(
                def.transitions.iter().any(|t| t.from.iter().any(|f| f == st) && t.to != st && t.when.contains(&Cond::OnBroom)),
                "{st} has no OnBroom exit: a remount in it would freeze the rider"
            );
        }
    }
}
