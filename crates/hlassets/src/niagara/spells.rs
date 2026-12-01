//! HL's spell tools (`/Game/Gameplay/ToolSet/Spells/**/BP_*Spell`) → which Niagara systems and
//! Wwise events each stage plays, read from the blueprint defaults exactly as the game's
//! `MultiFX2` component bundles hold them:
//!
//! - every `*FX2` array (`PrepMuzzleFX2`, `MuzzleFX2`, `HitActorFX2`, `HitTerrainFX2`,
//!   `HitBlockedFX2`, `FizzleOutFX2`, `ProtegoActivateFX2`, ...) → its stage;
//! - `MultiFX2_NiagraVfx.NiagaraVfx` → a system, `MultiFX2_Sfx.Sfx` → an event;
//! - the projectile (`MunitionActor` → `BP_SubSonic_*`) → its `NiagaraComponent` templates
//!   (`Asset` + user-parameter overrides) as stage `Projectile`;
//! - `*Motion*` event properties, AOE munitions and Protego's shield actor likewise.

use std::collections::HashSet;

use anyhow::{Context, Result};

use super::asset::{ParamStore, VarType};
use crate::props::{Properties, Value};
use crate::provider::Provider;
use crate::zen::{ObjRef, Object};

#[derive(Clone, Debug, Default)]
pub struct FxRef {
    /// Niagara system package path.
    pub system: String,
    /// Component / spawn-info overrides: user parameters set on the instance.
    pub user_overrides: Vec<(String, VarType, Vec<u8>)>,
    /// Attach socket (spawn info), when given.
    pub socket: Option<String>,
    /// HL's `FXFilter_*` conditions on this bundle (all must pass for it to play).
    pub filters: Vec<FxFilter>,
    /// The bundle's `bAttached`: HL attaches the component to the tool's owner (the caster's
    /// wand for every prep / muzzle bundle and Incendio's flame, the target for `AffectTarget`),
    /// so it moves with them; `false` spawns it in the world where the stage happens (impacts,
    /// fizzles, blocks).
    pub attached: bool,
    /// The bundle's `bIgnoreDeactivate`: when HL deactivates the stage (the prep ends at the
    /// muzzle, the tool ends), this component is left to play out instead of being deactivated.
    pub ignore_deactivate: bool,
    /// `Ends` -> `MultiFX2End_Fadeout.FadeOutTime` (s): how long the component fades when it ends.
    pub fade_out: Option<f32>,
    /// `Ends` -> `MultiFX2End_NiagraVfx.NiagaraVfx`: the system HL plays where it ends
    /// (Levioso's `AttachTarget_Poof` when the levitation drops).
    pub end_system: Option<String>,
    /// `Adjustments` -> `FXAdjustments_Location.Location` (`ObjectBottomLoc`, `ObjectCenterLoc`,
    /// `WandtipLoc`, ...): where on the target HL places the component.
    pub location: Option<String>,
    /// A Cascade system (`MultiFX2_Vfx` / a munition's `ParticleSystemComponent`), drawn by
    /// `crate::cascade` through the same runtime.
    pub cascade: bool,
    /// `MultiFX2_VfxBones.BoneList`: the target bones HL attaches the system to (first found per
    /// skeleton naming, up to [`Self::max_bones`]): Imperius' eye ribbons and head / spine glow.
    pub bones: Vec<String>,
    /// `MultiFX2_VfxBones.MaxBoneFX` (0 = not a bone bundle).
    pub max_bones: usize,
}

/// `MultiFX2_MaterialParameterColor` / `MultiFX2_MaterialParameterCurve`: a material parameter HL
/// sets on the caster's wand mesh while the stage plays (`WandGlowColor`, `WandGlowScale`).
#[derive(Clone, Debug, PartialEq)]
pub enum MatParam {
    Color { name: String, rgba: [f32; 4] },
    /// The curve's keys `(time s, value)` (linear, held at both ends).
    Curve { name: String, keys: Vec<(f32, f32)> },
}

/// `MultiFX2_SkinFx`: one of HL's SkinFX material effects on the target's body
/// (`BP_SkinFX_ForceSpell`, `BP_SkinFX_Imperio`, `BP_SkinFX_ArrestoMomentum`, ...), with the
/// bundle's parameter overrides and the effect class's own envelope.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SkinFxRef {
    /// The SkinFX blueprint class path.
    pub class: String,
    /// `ESkinFXEffectEndStyle` (`JumpToRelease`, `EndSustainHold`, ...).
    pub end_style: String,
    /// `ASREnvelope`: attack, sustain, release (s), and whether the sustain holds until the effect
    /// is ended (`bSustainHold`). The bundle's `EnvelopeOverride` wins where it sets a value.
    pub attack: f32,
    pub sustain: f32,
    pub release: f32,
    pub sustain_hold: bool,
    /// Colour parameters (`Glow Color`, ...) from the bundle's `Params.Vectors`, else the class.
    pub colors: Vec<(String, [f32; 4])>,
    /// Scalar parameters from the bundle's `Params.Scalars`, else the class's `Scalars`.
    pub scalars: Vec<(String, f32)>,
    /// The material sub-type HL swaps in (`MaterialSubTypeOverride`, else the class name after
    /// `BP_SkinFX_`): which `VFX_MF_SkinFX_*` layer of the permuted character material runs
    /// (`MPMI_*_Skinfx_<Subtype>`). `BP_SkinFX_Imperio` draws the `Crucio` layer.
    pub subtype: String,
    /// `ESkinFXEffectPriority` (`High`, `VeryHigh`, ...; empty = the default `Normal`).
    pub priority: String,
    /// `AttackEase` / `ReleaseEase`: UE `EEasingFunc` name (`EaseIn`, `EaseOut`, `EaseInOut`,
    /// empty = linear) and `BlendExp` (UE's default 2).
    pub attack_ease: (String, f32),
    pub release_ease: (String, f32),
    /// Names of the [`Self::scalars`] / [`Self::colors`] HL multiplies by the ASR envelope
    /// (`bMultiplyByASREnvelope`).
    pub env_params: Vec<String>,
    /// `ScalarCurves` / `ColorCurves`: parameters driven over the effect's time.
    pub curves: Vec<SkinFxCurve>,
    /// `Sockets`: (material parameter, socket, bone) positions HL feeds the material
    /// (`AttachedImpactPoint`, Disillusionment's head-mask centre, ...).
    pub sockets: Vec<(String, String, String)>,
    /// The bundle plays only for a talent / Ancient Magic cast: one of its filters is
    /// `FXFilter_SpellUpgrade` or `FXFilter_Spell` without `bIsNot` (spellpass fixes 2026-10-28:
    /// Glacius' `Frozen` stage holds a plain DeepFreeze (`!SpellUpgrade`) and its mastery-talent
    /// twin (`SpellUpgrade`: `Caustics_EmStrength` 150, `TalentPulse`); both were played).
    pub upgrade_only: bool,
}

/// One `SkinFXScalarCurve` (one channel) or `SkinFXColorCurve` (R, G, B, A channels) of a SkinFX
/// class: keys `(time s, value)` evaluated linearly (cubic keys taken as linear), held at both
/// ends, or looped (`bLoop`), times `OutputScale`, times the envelope when `bMultiplyByASREnvelope`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SkinFxCurve {
    pub name: String,
    pub channels: Vec<Vec<(f32, f32)>>,
    /// The curve's `DefaultValue` (what an empty channel evaluates to).
    pub default: f32,
    pub scale: f32,
    pub looped: bool,
    pub mul_env: bool,
}

impl SkinFxCurve {
    /// Channel `c` at `t` s into the effect (before the envelope).
    pub fn eval(&self, c: usize, t: f32) -> f32 {
        let Some(keys) = self.channels.get(c).filter(|k| !k.is_empty()) else { return self.default * self.scale };
        let mut t = t;
        if self.looped
            && let (Some(a), Some(b)) = (keys.first(), keys.last())
            && b.0 > a.0
        {
            t = a.0 + (t - a.0).rem_euclid(b.0 - a.0);
        }
        eval_keys(keys, t) * self.scale
    }
}

/// One `FXFilter_*` on a `MultiFX2` bundle: its class (`FXFilter_Spell`, `FXFilter_IsOnGround`,
/// `FXFilter_ScalabilityAndPlatforms`, ...), `bIsNot`, and its properties.
#[derive(Clone, Debug, Default)]
pub struct FxFilter {
    pub class: String,
    pub not: bool,
    pub props: Properties,
}

/// A Wwise event as the game plays it: its bank (`RequiredBank`, lower-cased like the bank
/// files) and its short id (`ShortID`, the HIRC event id inside that bank).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Event {
    pub path: String,
    pub bank: String,
    pub id: u32,
    /// The `MultiFX2_Sfx` bundle's `bIgnoreDeactivate`: the sound keeps playing when the stage is
    /// deactivated (else HL stops it with the stage's other components).
    pub ignore_deactivate: bool,
    /// `bPlayAtLocation`: played at the stage's location, not on the owner's AkComponent.
    pub at_location: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Stage {
    /// `Muzzle`, `PrepMuzzle`, `Projectile`, `HitActor`, `HitTerrain`, `HitBlocked`, `FizzleOut`, ...
    pub name: String,
    pub systems: Vec<FxRef>,
    /// Wwise events (haptics-only `*_Motion` events are left out).
    pub events: Vec<Event>,
    /// Cascade particle systems referenced (not rendered; counted for coverage).
    pub cascade: Vec<String>,
    /// `MultiFX2_CameraShake.CameraShake`: camera shake classes (`BP_SpellImpact_CamShake`, ...).
    pub shakes: Vec<CameraShake>,
    /// `MultiFX2_MaterialParameterColor/Curve`: the wand glow while this stage plays.
    pub wand_params: Vec<MatParam>,
    /// `MultiFX2_SkinFx`: HL's SkinFX on the target's body.
    pub skin_fx: Vec<SkinFxRef>,
}

#[derive(Clone, Debug, Default)]
pub struct SpellChain {
    pub tool: String,
    pub stages: Vec<Stage>,
}

impl SpellChain {
    pub fn stage(&self, name: &str) -> Option<&Stage> {
        self.stages.iter().find(|s| s.name.eq_ignore_ascii_case(name))
    }
    fn stage_mut(&mut self, name: &str) -> &mut Stage {
        if let Some(i) = self.stages.iter().position(|s| s.name == name) {
            return &mut self.stages[i];
        }
        self.stages.push(Stage { name: name.to_owned(), ..Default::default() });
        self.stages.last_mut().expect("pushed")
    }
}

struct Walker<'a> {
    p: &'a Provider,
    chain: SpellChain,
    seen_bp: HashSet<String>,
}

fn stage_of(prop: &str) -> Option<String> {
    for suf in ["FX2", "FXMap", "FX"] {
        if let Some(s) = prop.strip_suffix(suf)
            && !s.is_empty()
        {
            return Some(s.to_owned());
        }
    }
    None
}

impl Walker<'_> {
    fn class_of(&self, r: ObjRef) -> String {
        match r {
            ObjRef::Export { pkg, index } => self.p.header(pkg).map(|h| self.p.class_name(&h, index as usize)).unwrap_or_default(),
            _ => String::new(),
        }
    }

    fn record_system(&mut self, stage: &str, fx: FxRef) {
        let s = self.chain.stage_mut(stage);
        if !s.systems.iter().any(|x| x.system == fx.system) {
            s.systems.push(fx);
        }
    }

    /// A Wwise event object `r` (`AkAudioEvent`) as the game plays it, with its bundle's flags.
    fn event(&self, r: ObjRef, path: &str, ignore_deactivate: bool, at_location: bool) -> Option<Event> {
        let eo = Object::load_ref(self.p, r).ok()?;
        let bank = eo.props.object("RequiredBank").and_then(|b| self.p.obj_name(eo.resolve(self.p, b)))?;
        let id = match eo.props.get("ShortID") {
            Some(Value::UInt(u)) => *u as u32,
            Some(Value::Int(i)) => *i as u32,
            _ => return None,
        };
        Some(Event { path: path.to_owned(), bank: bank.to_ascii_lowercase(), id, ignore_deactivate, at_location }).filter(|ev| !ev.bank.contains("_motion_"))
    }

    fn push_event(&mut self, stage: &str, ev: Event) {
        let s = self.chain.stage_mut(stage);
        if !s.events.iter().any(|e| e.bank == ev.bank && e.id == ev.id) {
            s.events.push(ev);
        }
    }

    /// A bundle's `Filters` (`FXFilter_*` objects).
    fn filters(&self, o: &Object) -> Vec<FxFilter> {
        o.props
            .array("Filters")
            .unwrap_or(&[])
            .iter()
            .filter_map(|f| f.as_object().filter(|i| *i != 0))
            .filter_map(|i| {
                let r = o.resolve(self.p, i);
                let class = self.class_of(r);
                let fo = Object::load_ref(self.p, r).ok()?;
                Some(FxFilter { not: fo.props.bool("bIsNot").unwrap_or(false), props: (*fo.props).clone(), class })
            })
            .collect()
    }

    /// A bundle's `Ends` (fade-out time, end system) and `Adjustments` (location).
    fn ends_and_location(&self, o: &Object) -> (Option<f32>, Option<String>, Option<String>) {
        let objs = |name: &str| -> Vec<(String, Object)> {
            o.props
                .array(name)
                .unwrap_or(&[])
                .iter()
                .filter_map(|f| f.as_object().filter(|i| *i != 0))
                .filter_map(|i| {
                    let r = o.resolve(self.p, i);
                    Some((self.class_of(r), Object::load_ref(self.p, r).ok()?))
                })
                .collect()
        };
        let (mut fade, mut end) = (None, None);
        for (class, eo) in objs("Ends") {
            match class.as_str() {
                "MultiFX2End_Fadeout" => fade = Some(eo.props.f32("FadeOutTime").unwrap_or(0.0)),
                "MultiFX2End_NiagraVfx" => end = eo.props.object("NiagaraVfx").and_then(|i| self.p.obj_package_path(eo.resolve(self.p, i))),
                _ => {}
            }
        }
        let location = objs("Adjustments").into_iter().find(|(c, _)| c == "FXAdjustments_Location").and_then(|(_, a)| a.props.name("Location").map(|l| l.trim_start_matches("EMultiFXLocation::").to_owned()));
        (fade, end, location)
    }

    /// Walks a value inside object `o` under `stage`.
    fn value(&mut self, o: &Object, stage: &str, prop: &str, v: &Value, depth: usize) {
        if depth > 12 {
            return;
        }
        let stage_here = stage_of(prop).unwrap_or_else(|| stage.to_owned());
        match v {
            Value::Object(i) if *i != 0 => {
                let r = o.resolve(self.p, *i);
                let class = self.class_of(r);
                let path = self.p.obj_package_path(r).unwrap_or_default();
                match class.as_str() {
                    "NiagaraSystem" => self.record_system(&stage_here, FxRef { system: path, ..Default::default() }),
                    "AkAudioEvent" => {
                        if let Some(ev) = self.event(r, &path, false, false) {
                            self.push_event(&stage_here, ev);
                        }
                    }
                    "ParticleSystem" => {
                        let s = self.chain.stage_mut(&stage_here);
                        if !s.cascade.contains(&path) {
                            s.cascade.push(path);
                        }
                    }
                    c if c.starts_with("MultiFX2_") || c.starts_with("UMultiFX2_") || c.starts_with("FXFilter") => {
                        if let Ok(sub) = Object::load_ref(self.p, r) {
                            self.multifx(&sub, &stage_here, depth + 1);
                        }
                    }
                    "BlueprintGeneratedClass" if path.contains("/Munitions/") || prop.contains("Munition") || prop.contains("ActorClass") => {
                        let st = if prop == "MunitionActor" { "Projectile".to_owned() } else { prop.trim_end_matches("Class").trim_end_matches("Actor").to_owned() };
                        self.blueprint(&path, &st, depth + 1);
                    }
                    _ => {}
                }
            }
            Value::Struct { props, .. } => self.props(o, &stage_here, props, depth + 1),
            Value::Array(a) => a.iter().for_each(|x| self.value(o, &stage_here, prop, x, depth + 1)),
            Value::Map(m) => m.iter().for_each(|(_, x)| self.value(o, &stage_here, prop, x, depth + 1)),
            _ => {}
        }
    }

    fn props(&mut self, o: &Object, stage: &str, props: &Properties, depth: usize) {
        for p in &props.0 {
            // Motion events (`MuzzleMotionFX`) are AK events: stage = the prop minus "MotionFX".
            let st = p.name.strip_suffix("MotionFX").map(|s| format!("{s}Motion")).unwrap_or_else(|| stage.to_owned());
            self.value(o, &st, &p.name, &p.value, depth);
        }
    }

    fn multifx(&mut self, o: &Object, stage: &str, depth: usize) {
        let class = self.p.class_name(&o.header, o.index);
        // `MultiFX2_NiagraVfx` (a Niagara system) and `MultiFX2_Vfx` (a Cascade one, e.g. Levioso's
        // `P_Levioso_Muzzle` / `P_Levioso_Impact`, Accio's impacts): the same bundle fields.
        let (asset_prop, cascade) = match class.as_str() {
            "MultiFX2_NiagraVfx" => ("NiagaraVfx", false),
            "MultiFX2_Vfx" => ("Vfx", true),
            // Imperius' aura: Cascade systems on named bones of the target.
            "MultiFX2_VfxBones" => ("Vfx", true),
            "MultiFX2_CameraShake" => {
                if let Some(r) = o.props.object("CameraShake").map(|i| o.resolve(self.p, i))
                    && let Some(path) = self.p.obj_package_path(r)
                    && let Some(shake) = camera_shake(self.p, &path)
                {
                    let s = self.chain.stage_mut(stage);
                    if !s.shakes.iter().any(|x| x.class == shake.class) {
                        s.shakes.push(shake);
                    }
                }
                return;
            }
            "MultiFX2_MaterialParameterColor" | "MultiFX2_MaterialParameterCurve" => {
                let Some(name) = o.props.name("ParameterName").map(str::to_owned) else { return };
                let param = if class.ends_with("Color") {
                    o.props.get("ColorParameter").and_then(Value::as_linear_color).map(|rgba| MatParam::Color { name, rgba })
                } else {
                    o.props.object("CurveParameter").map(|i| o.resolve(self.p, i)).and_then(|r| self.p.obj_package_path(r)).and_then(|path| float_curve(self.p, &path)).map(|keys| MatParam::Curve { name, keys })
                };
                if let Some(param) = param {
                    let s = self.chain.stage_mut(stage);
                    if !s.wand_params.contains(&param) {
                        s.wand_params.push(param);
                    }
                }
                return;
            }
            "MultiFX2_SkinFx" => {
                if let Some(r) = o.props.object("SkinFx").map(|i| o.resolve(self.p, i))
                    && let Some(path) = self.p.obj_package_path(r)
                {
                    let mut fx = skin_fx(self.p, &path, &o.props);
                    fx.upgrade_only = self.filters(o).iter().any(|f| !f.not && matches!(f.class.as_str(), "FXFilter_SpellUpgrade" | "FXFilter_Spell"));
                    let s = self.chain.stage_mut(stage);
                    if !s.skin_fx.contains(&fx) {
                        s.skin_fx.push(fx);
                    }
                }
                return;
            }
            "MultiFX2_Sfx" => {
                if let Some(r) = o.props.object("Sfx").map(|i| o.resolve(self.p, i))
                    && let Some(path) = self.p.obj_package_path(r)
                    && let Some(ev) = self.event(r, &path, o.props.bool("bIgnoreDeactivate").unwrap_or(false), o.props.bool("bPlayAtLocation").unwrap_or(false))
                {
                    self.push_event(stage, ev);
                }
                return;
            }
            _ => {
                self.props(o, stage, &o.props.clone(), depth);
                return;
            }
        };
        if let Some(r) = o.props.object(asset_prop).map(|i| o.resolve(self.p, i))
            && let Some(path) = self.p.obj_package_path(r)
        {
            let socket = o
                .props
                .object("SpawnInfo")
                .and_then(|i| Object::load_ref(self.p, o.resolve(self.p, i)).ok())
                .and_then(|si| si.props.name("SocketName").or_else(|| si.props.name("AttachPointName")).map(str::to_owned))
                .filter(|s| s != "None");
            let (fade_out, end_system, location) = self.ends_and_location(o);
            if cascade {
                let s = self.chain.stage_mut(stage);
                if !s.cascade.contains(&path) {
                    s.cascade.push(path.clone());
                }
            }
            let fx = FxRef {
                system: path,
                user_overrides: vec![],
                socket,
                filters: self.filters(o),
                attached: o.props.bool("bAttached").unwrap_or(false),
                ignore_deactivate: o.props.bool("bIgnoreDeactivate").unwrap_or(false),
                fade_out,
                end_system,
                location,
                cascade,
                bones: o.props.get("BoneList").map(|v| match v {
                    Value::Names(n) => n.clone(),
                    Value::Array(a) => a.iter().filter_map(|x| x.as_name().map(str::to_owned)).collect(),
                    _ => vec![],
                }).unwrap_or_default(),
                max_bones: if class == "MultiFX2_VfxBones" { o.props.i32("MaxBoneFX").unwrap_or(1).max(1) as usize } else { 0 },
            };
            self.record_system(stage, fx);
        }
    }

    /// A blueprint class (munition, Protego actor): its Niagara components and its defaults.
    fn blueprint(&mut self, class_path: &str, stage: &str, depth: usize) {
        if !self.seen_bp.insert(class_path.to_owned()) || depth > 8 {
            return;
        }
        let Ok(h) = self.p.header_by_path(class_path) else { return };
        for i in 0..h.exports.len() {
            let class = self.p.class_name(&h, i);
            let name = h.exports[i].name.clone();
            let Ok(o) = Object::load(self.p, h.clone(), i) else { continue };
            if class == "NiagaraComponent" {
                let Some(path) = o.props.object("Asset").and_then(|a| self.p.obj_package_path(o.resolve(self.p, a))) else { continue };
                let mut overrides = vec![];
                if let Some(store) = o.props.strukt("OverrideParameters") {
                    let ps = param_store(self.p, &o, store);
                    for (n, t, off) in &ps.params {
                        if matches!(t, VarType::DataInterface(_)) {
                            continue;
                        }
                        let sz = t.byte_size();
                        if off + sz <= ps.data.len() {
                            overrides.push((n.clone(), t.clone(), ps.data[*off..off + sz].to_vec()));
                        }
                    }
                }
                let socket = o.props.name("AttachSocketName").map(str::to_owned).filter(|s| s != "None");
                let _ = name;
                // A munition's own component rides the munition (the client follows its bolt).
                self.record_system(stage, FxRef { system: path, user_overrides: overrides, socket, attached: true, ..Default::default() });
            } else if class == "ParticleSystemComponent" {
                if let Some(path) = o.props.object("Template").and_then(|a| self.p.obj_package_path(o.resolve(self.p, a))) {
                    let s = self.chain.stage_mut(stage);
                    if !s.cascade.contains(&path) {
                        s.cascade.push(path.clone());
                    }
                    // Drawn too (the Cascade runtime), riding the munition like its Niagara components.
                    self.record_system(stage, FxRef { system: path, attached: true, cascade: true, ..Default::default() });
                }
            } else if h.exports[i].is_cdo() {
                // The munition's own FX2 bundles (impact FX on some AOE munitions).
                self.props(&o, stage, &o.props.clone(), depth + 1);
            }
        }
    }
}

/// A parameter store's (name, type, offset) + data (no data interfaces).
fn param_store(p: &Provider, o: &Object, s: &Properties) -> ParamStore {
    let mut out = ParamStore {
        data: match s.get("ParameterData") {
            Some(Value::Array(a)) => a.iter().filter_map(|x| if let Value::Byte(b) = x { Some(*b) } else { None }).collect(),
            _ => vec![],
        },
        ..Default::default()
    };
    for v in s.array("SortedParameterOffsets").unwrap_or(&[]) {
        let Some(st) = v.as_struct() else { continue };
        let Some(name) = st.name("Name") else { continue };
        let td = st.strukt("TypeDef");
        let class = td.and_then(|t| t.object("ClassStructOrEnum")).map(|i| o.resolve(p, i)).and_then(|r| p.obj_name(r)).unwrap_or_default();
        let ty = match class.as_str() {
            "NiagaraFloat" => VarType::Float,
            "Vector2D" => VarType::Vec2,
            "Vector" => VarType::Vec3,
            "Vector4" => VarType::Vec4,
            "LinearColor" => VarType::Color,
            "Quat" => VarType::Quat,
            "NiagaraInt32" => VarType::Int,
            "NiagaraBool" => VarType::Bool,
            c if c.starts_with("NiagaraDataInterface") => VarType::DataInterface(c.to_owned()),
            c => VarType::Other(c.to_owned()),
        };
        out.params.push((name.to_owned(), ty, st.i32("Offset").unwrap_or(0).max(0) as usize));
    }
    out
}

/// OpenHL's spells (`shared::combat::Spell` names) → HL's spell tool blueprint.
/// - Basic Cast is HL's `BP_StupefySpell` (`Spell_Stupefy`, audio switch `BasicBlast`); the stun
///   HL calls Stupefy is `BP_StupefyHeavySpell` (`Spell_StupefyHeavy`).
/// - "Bombarda" uses `Expulso` (its record's audio switch is literally `Bombarda`).
/// - The Ancient Magic finisher uses HL's ancient-magic spell tool `BP_AMBossKillerSpell`.
/// - Protego is listed last (not a `Spell`: a held input).
/// - Transformation / Crucio / Imperio / Avada Kedavra: HL's own tools (`BP_TransformationOverlandSpell`,
///   `BP_CrucioSpell`, `BP_ImperiusSpell`, `BP_AvadaKedavraSpell`).
pub const TOOLS: [(&str, &str); 22] = [
    ("BasicCast", "/Game/Gameplay/ToolSet/Spells/Stupefy/BP_StupefySpell"),
    ("Stupefy", "/Game/Gameplay/ToolSet/Spells/Stupefy/BP_StupefyHeavySpell"),
    ("Expelliarmus", "/Game/Gameplay/ToolSet/Spells/Expelliarmus/BP_ExpelliarmusSpell"),
    ("Levioso", "/Game/Gameplay/ToolSet/Spells/Levioso/BP_LeviosoSpell"),
    ("Accio", "/Game/Gameplay/ToolSet/Spells/Accio/BP_AccioSpell"),
    ("Depulso", "/Game/Gameplay/ToolSet/Spells/Depulso/BP_DepulsoSpell"),
    ("Incendio", "/Game/Gameplay/ToolSet/Spells/Incendio/BP_IncendioSpell"),
    ("Confringo", "/Game/Gameplay/ToolSet/Spells/Confringo/BP_ConfringoSpell"),
    ("ArrestoMomentum", "/Game/Gameplay/ToolSet/Spells/ArrestoMomentum/BP_ArrestoMomentumSpell"),
    ("Glacius", "/Game/Gameplay/ToolSet/Spells/Glacius/BP_GlaciusSpell"),
    ("Descendo", "/Game/Gameplay/ToolSet/Spells/Descendo/BP_DescendoSpell"),
    ("Diffindo", "/Game/Gameplay/ToolSet/Spells/Diffindo/BP_DiffindoSpell"),
    ("Bombarda", "/Game/Gameplay/ToolSet/Spells/Expulso/BP_ExpulsoSpell"),
    ("Flipendo", "/Game/Gameplay/ToolSet/Spells/Flipendo/BP_FlipendoSpell"),
    ("Petrificus", "/Game/Gameplay/ToolSet/Spells/Petrificus/BP_PetrificusSpell"),
    ("Disillusionment", "/Game/Gameplay/ToolSet/Spells/Disillusionment/BP_DisillusionmentSpell"),
    ("AncientFinisher", "/Game/Gameplay/ToolSet/Spells/AMBossKiller/BP_AMBossKillerSpell"),
    // The combat Transformation (HL `TransformationOverland`) and the Unforgivables.
    ("Transformation", "/Game/Gameplay/ToolSet/Spells/Transformation/BP_TransformationOverlandSpell"),
    ("Crucio", "/Game/Gameplay/ToolSet/Spells/Crucio/BP_CrucioSpell"),
    ("Imperio", "/Game/Gameplay/ToolSet/Spells/Imperious/BP_ImperiusSpell"),
    ("AvadaKedavra", "/Game/Gameplay/ToolSet/Spells/AvadaKedavra/BP_AvadaKedavraSpell"),
    ("Protego", "/Game/Gameplay/ToolSet/Spells/Protego/BP_ProtegoSpell"),
];

/// An `AkAudioEvent` package (`/Game/WWise/Events/...`) → the bank + short id the game plays
/// (spell ↔ world interactions play objects' own `DeathFX2` / `FireFX2` sounds with it;
/// docs/design/spell-world-interactions.md).
pub fn resolve_event(p: &Provider, path: &str) -> Option<Event> {
    let h = p.header_by_path(path).ok()?;
    let i = h.main_export()?;
    let eo = Object::load(p, h.clone(), i).ok()?;
    let bank = eo.props.object("RequiredBank").and_then(|b| p.obj_name(eo.resolve(p, b)))?;
    let id = match eo.props.get("ShortID") {
        Some(Value::UInt(u)) => *u as u32,
        Some(Value::Int(i)) => *i as u32,
        _ => return None,
    };
    Some(Event { path: path.to_owned(), bank: bank.to_ascii_lowercase(), id, ..Default::default() })
}

/// Reads one spell tool blueprint (`/Game/Gameplay/ToolSet/Spells/X/BP_XSpell`).
pub fn read_spell(p: &Provider, tool: &str) -> Result<SpellChain> {
    let h = p.header_by_path(tool)?;
    let cdo = (0..h.exports.len()).find(|&i| h.exports[i].is_cdo()).context("no class default object")?;
    let o = Object::load(p, h.clone(), cdo)?;
    let mut w = Walker { p, chain: SpellChain { tool: tool.to_owned(), stages: vec![] }, seen_bp: HashSet::new() };
    w.props(&o, "Spell", &o.props.clone(), 0);
    w.chain.stages.retain(|s| !s.systems.is_empty() || !s.events.is_empty() || !s.cascade.is_empty() || !s.shakes.is_empty() || !s.wand_params.is_empty() || !s.skin_fx.is_empty());
    Ok(w.chain)
}

/// HL's (Matinee) camera shake: `OscillationDuration`, blend in / out, and the rotation /
/// location / FOV oscillators (amplitude: degrees / cm / degrees; frequency: UE's
/// `FOscillator`, radians of the sine per second).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CameraShake {
    pub class: String,
    pub duration: f32,
    pub blend_in: f32,
    pub blend_out: f32,
    /// Pitch, yaw, roll: (amplitude °, frequency).
    pub rot: [(f32, f32); 3],
    /// X (forward), Y (right), Z (up): (amplitude cm, frequency).
    pub loc: [(f32, f32); 3],
    pub fov: (f32, f32),
}

/// The class default object of blueprint class `path` (`/Game/.../BP_X` or `BP_X.BP_X_C`).
fn class_defaults(p: &Provider, path: &str) -> Option<Properties> {
    let pkg = path.split('.').next().unwrap_or(path);
    let h = p.header_by_path(pkg).ok()?;
    let cdo = (0..h.exports.len()).find(|&i| h.exports[i].is_cdo())?;
    Object::load(p, h, cdo).ok().map(|o| (*o.props).clone())
}

/// A camera shake class's defaults ([`CameraShake`]). UE's `UMatineeCameraShake` defaults fill
/// what the class leaves out (blend in 0.1 s, blend out 0.2 s, oscillator frequency 1).
pub fn camera_shake(p: &Provider, path: &str) -> Option<CameraShake> {
    let d = class_defaults(p, path)?;
    let osc = |s: Option<&Properties>| s.map_or((0.0, 1.0), |o| (o.f32("Amplitude").unwrap_or(0.0), o.f32("Frequency").unwrap_or(1.0)));
    let tri = |name: &str, axes: [&str; 3]| {
        let s = d.strukt(name);
        axes.map(|a| osc(s.and_then(|s| s.strukt(a))))
    };
    let shake = CameraShake {
        class: path.split('.').next().unwrap_or(path).to_owned(),
        duration: d.f32("OscillationDuration").unwrap_or(0.0),
        blend_in: d.f32("OscillationBlendInTime").unwrap_or(0.1),
        blend_out: d.f32("OscillationBlendOutTime").unwrap_or(0.2),
        rot: tri("RotOscillation", ["Pitch", "Yaw", "Roll"]),
        loc: tri("LocOscillation", ["X", "Y", "Z"]),
        fov: osc(d.strukt("FOVOscillation")),
    };
    (shake.duration > 0.0).then_some(shake)
}

/// A `CurveFloat` package's keys `(time, value)`.
pub fn float_curve(p: &Provider, path: &str) -> Option<Vec<(f32, f32)>> {
    let pkg = path.split('.').next().unwrap_or(path);
    let h = p.header_by_path(pkg).ok()?;
    let o = Object::load(p, h.clone(), h.main_export()?).ok()?;
    curve_keys(o.props.strukt("FloatCurve")?)
}

/// A `FRichCurve`'s `Keys` as `(time, value)` pairs.
fn curve_keys(c: &Properties) -> Option<Vec<(f32, f32)>> {
    let keys: Vec<(f32, f32)> = c.array("Keys")?.iter().filter_map(Value::as_struct).filter_map(|k| Some((k.f32("Time")?, k.f32("Value")?))).collect();
    (!keys.is_empty()).then_some(keys)
}

/// Linear evaluation of curve keys (held at both ends).
pub fn eval_keys(keys: &[(f32, f32)], t: f32) -> f32 {
    let Some(first) = keys.first() else { return 0.0 };
    if t <= first.0 {
        return first.1;
    }
    for w in keys.windows(2) {
        let ((t0, v0), (t1, v1)) = (w[0], w[1]);
        if t <= t1 {
            let span = (t1 - t0).max(1e-6);
            return v0 + (v1 - v0) * ((t - t0) / span);
        }
    }
    keys.last().map_or(0.0, |k| k.1)
}

/// A `SkinFXEnvelopeEase`: (`EEasingFunc` name without the prefix, `BlendExp`; UE default 2).
fn ease(e: Option<&Properties>) -> (String, f32) {
    let name = e.and_then(|e| e.name("Easing")).unwrap_or("").trim_start_matches("EEasingFunc::").to_owned();
    (name, e.and_then(|e| e.f32("BlendExp")).unwrap_or(2.0))
}

/// A `MultiFX2_SkinFx` bundle (`bundle`) and its SkinFX class (`class_path`): envelope and
/// colour / scalar parameters, the bundle's overrides first.
fn skin_fx(p: &Provider, class_path: &str, bundle: &Properties) -> SkinFxRef {
    let class = class_defaults(p, class_path).unwrap_or_default();
    let env = class.strukt("ASREnvelope").cloned().unwrap_or_default();
    let over = bundle.strukt("EnvelopeOverride").cloned().unwrap_or_default();
    let pick = |n: &str, d: f32| over.f32(n).or_else(|| env.f32(n)).unwrap_or(d);
    let mut out = SkinFxRef {
        class: class_path.split('.').next().unwrap_or(class_path).to_owned(),
        end_style: bundle.name("EndStyle").unwrap_or("").trim_start_matches("ESkinFXEffectEndStyle::").to_owned(),
        // UE's `FSkinFXASREnvelope` defaults: 0.2 s attack, 1 s sustain, 0.5 s release.
        attack: pick("AttackDuration", 0.2),
        sustain: pick("SustainDuration", 1.0),
        release: pick("ReleaseDuration", 0.5),
        sustain_hold: over.bool("bSustainHold").or_else(|| env.bool("bSustainHold")).unwrap_or(false),
        colors: vec![],
        scalars: vec![],
        subtype: class
            .strukt("MaterialSubTypeOverride")
            .and_then(|o| o.name("Name"))
            .filter(|n| *n != "None")
            .map(str::to_owned)
            .unwrap_or_else(|| class_path.rsplit('/').next().unwrap_or(class_path).split('.').next().unwrap_or("").trim_start_matches("BP_SkinFX_").to_owned()),
        priority: class.name("Priority").unwrap_or("").trim_start_matches("ESkinFXEffectPriority::").to_owned(),
        attack_ease: ease(over.strukt("AttackEase").or_else(|| env.strukt("AttackEase"))),
        release_ease: ease(over.strukt("ReleaseEase").or_else(|| env.strukt("ReleaseEase"))),
        env_params: vec![],
        curves: vec![],
        sockets: vec![],
        upgrade_only: false,
    };
    for v in class.array("Scalars").unwrap_or(&[]).iter().chain(class.array("Colors").unwrap_or(&[])).filter_map(Value::as_struct) {
        if v.bool("bMultiplyByASREnvelope") == Some(true)
            && let Some(n) = v.strukt("MaterialParameter").and_then(|m| m.name("Name"))
        {
            out.env_params.push(n.to_owned());
        }
    }
    for v in class.array("ScalarCurves").unwrap_or(&[]).iter().filter_map(Value::as_struct) {
        let Some(n) = v.strukt("MaterialParameter").and_then(|m| m.name("Name")) else { continue };
        let rc = v.strukt("ScalarCurve").and_then(|c| c.strukt("EditorCurveData"));
        out.curves.push(SkinFxCurve {
            name: n.to_owned(),
            channels: vec![rc.and_then(curve_keys).unwrap_or_default()],
            default: rc.and_then(|c| c.f32("DefaultValue")).unwrap_or(0.0),
            scale: v.f32("OutputScale").unwrap_or(1.0),
            looped: v.bool("bLoop").unwrap_or(false),
            mul_env: v.bool("bMultiplyByASREnvelope").unwrap_or(false),
        });
    }
    for v in class.array("ColorCurves").unwrap_or(&[]).iter().filter_map(Value::as_struct) {
        let Some(n) = v.strukt("MaterialParameter").and_then(|m| m.name("Name")) else { continue };
        let cc = v.strukt("ColorCurve");
        // `FRuntimeCurveLinearColor::ColorCurves[4]` (tagged as an indexed static array).
        let chans: Vec<Option<&Properties>> = (0..4).map(|i| cc.and_then(|c| c.get_indexed("ColorCurves", i as i32)).and_then(Value::as_struct)).collect();
        out.curves.push(SkinFxCurve {
            name: n.to_owned(),
            channels: chans.iter().map(|c| c.and_then(|c| curve_keys(c)).unwrap_or_default()).collect(),
            default: chans.first().copied().flatten().and_then(|c| c.f32("DefaultValue")).unwrap_or(1.0),
            scale: v.f32("OutputScale").unwrap_or(1.0),
            looped: v.bool("bLoop").unwrap_or(false),
            mul_env: v.bool("bMultiplyByASREnvelope").unwrap_or(false),
        });
    }
    for v in class.array("Sockets").unwrap_or(&[]).iter().filter_map(Value::as_struct) {
        let get = |k: &str| v.strukt(k).and_then(|m| m.name("Name")).unwrap_or("None").to_owned();
        let param = get("MaterialParameter");
        if param != "None" {
            out.sockets.push((param, get("Socket"), get("Bone")));
        }
    }
    let params = bundle.strukt("Params");
    for v in params.and_then(|p| p.array("Vectors")).unwrap_or(&[]).iter().filter_map(Value::as_struct) {
        if let (Some(n), Some(c)) = (v.name("Name"), v.get("Value").and_then(Value::as_linear_color)) {
            out.colors.push((n.to_owned(), c));
        }
    }
    for v in params.and_then(|p| p.array("Scalars")).unwrap_or(&[]).iter().filter_map(Value::as_struct) {
        if let (Some(n), Some(x)) = (v.name("Name"), v.f32("Value")) {
            out.scalars.push((n.to_owned(), x));
        }
    }
    // The class's own parameters where the bundle doesn't override them.
    for v in class.array("Vectors").unwrap_or(&[]).iter().filter_map(Value::as_struct) {
        let n = v.strukt("MaterialParameter").and_then(|m| m.name("Name")).map(str::to_owned);
        let c = v.get("Vector").or_else(|| v.get("Value")).and_then(Value::as_linear_color);
        if let (Some(n), Some(c)) = (n, c)
            && !out.colors.iter().any(|(k, _)| *k == n)
        {
            out.colors.push((n, c));
        }
    }
    for v in class.array("Scalars").unwrap_or(&[]).iter().filter_map(Value::as_struct) {
        let n = v.strukt("MaterialParameter").and_then(|m| m.name("Name")).map(str::to_owned);
        if let (Some(n), Some(x)) = (n, v.f32("Scalar"))
            && !out.scalars.iter().any(|(k, _)| *k == n)
        {
            out.scalars.push((n, x));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// HL's wand-glow curves are linear key lists held at both ends (`VFX_C_WandGlow_PrepMuzzle_
    /// Generic` 0 -> 1 over 0.5 s, `_EndMuzzle_Generic` 1 -> 0 over 1 s).
    #[test]
    fn curve_keys_are_linear_and_held() {
        let prep = [(0.0, 0.0), (0.5, 1.0)];
        assert_eq!(eval_keys(&prep, -1.0), 0.0);
        assert!((eval_keys(&prep, 0.25) - 0.5).abs() < 1e-6);
        assert_eq!(eval_keys(&prep, 3.0), 1.0);
        let end = [(0.0, 1.0), (1.0, 0.0)];
        assert!((eval_keys(&end, 0.75) - 0.25).abs() < 1e-6);
        assert_eq!(eval_keys(&[], 1.0), 0.0);
    }

    /// SkinFX curves: linear keys held at the ends, `bLoop` wraps over the key span, `OutputScale`
    /// multiplies, an empty channel reads the curve's default (`BP_SkinFX_ArrestoMomentum`'s
    /// `Glow_Boost` 1 -> 0 over 0.6 s, x20; Imperio's looping emissive colour keys).
    #[test]
    fn skin_fx_curves_eval() {
        let boost = SkinFxCurve { name: "Glow_Boost".into(), channels: vec![vec![(0.0, 1.0), (0.6, 0.0)]], default: 1.0, scale: 20.0, looped: false, mul_env: false };
        assert!((boost.eval(0, 0.3) - 10.0).abs() < 1e-4);
        assert_eq!(boost.eval(0, 5.0), 0.0);
        let cool = SkinFxCurve { name: "Emiss Color Cool".into(), channels: vec![vec![(0.25, 10.0), (1.25, 0.0)], vec![], vec![], vec![]], default: 1.0, scale: 1.0, looped: true, mul_env: true };
        assert!((cool.eval(0, 0.75) - 5.0).abs() < 1e-4);
        assert!((cool.eval(0, 1.75) - 5.0).abs() < 1e-4, "looped");
        assert_eq!(cool.eval(1, 3.0), 1.0, "empty channel = default");
    }

    /// The real install (needs HL, `--ignored`): HL's bundles beyond Niagara / Cascade / sound are
    /// read: Imperius' bone-attached aura, Transformation's hide / spawn / restore stages, the
    /// wand glow, camera shakes and SkinFX.
    #[test]
    #[ignore]
    fn reads_bones_shakes_glow_and_skin_fx() {
        let install = crate::locate::find_install().expect("install");
        let p = Provider::for_install(&install).expect("provider");
        let imp = read_spell(&p, "/Game/Gameplay/ToolSet/Spells/Imperious/BP_ImperiusSpell").expect("imperius");
        let aura = imp.stage("Imperius").expect("ImperiusFX2");
        assert!(aura.systems.iter().any(|s| s.max_bones > 0 && s.bones.iter().any(|b| b.eq_ignore_ascii_case("eye_l") || b.eq_ignore_ascii_case("eye_left"))), "{:?}", aura.systems.iter().map(|s| (&s.system, &s.bones)).collect::<Vec<_>>());
        assert!(aura.skin_fx.iter().any(|f| f.class.ends_with("BP_SkinFX_Imperio")));
        // Imperio draws the Crucio layer, with its curves (radius grow, looping emissive colours).
        let sfx = aura.skin_fx.iter().find(|f| f.class.ends_with("BP_SkinFX_Imperio")).expect("imperio skinfx");
        assert_eq!(sfx.subtype, "Crucio");
        assert!(sfx.curves.iter().any(|c| c.name == "SkinFXRadius" && c.channels[0].len() == 2));
        assert!(sfx.curves.iter().any(|c| c.name == "Emiss Color Hot" && c.looped && c.mul_env && c.channels.len() == 4));
        let hit = imp.stage("HitActor").expect("HitActorFX2");
        assert!(hit.shakes.iter().any(|s| s.duration > 0.0 && s.rot[0].0 > 0.0));
        let prep = imp.stage("PrepMuzzle").expect("PrepMuzzleFX2");
        assert!(prep.wand_params.iter().any(|m| matches!(m, MatParam::Color { name, .. } if name == "WandGlowColor")));
        assert!(prep.wand_params.iter().any(|m| matches!(m, MatParam::Curve { name, keys } if name == "WandGlowScale" && keys.len() >= 2)));
        let tr = read_spell(&p, "/Game/Gameplay/ToolSet/Spells/Transformation/BP_TransformationOverlandSpell").expect("transformation");
        for st in ["Hide", "Spawn", "Unspawn", "Restore"] {
            assert!(tr.stage(st).is_some_and(|s| !s.systems.is_empty()), "{st}");
        }
    }
}
