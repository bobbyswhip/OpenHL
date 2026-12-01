//! SceneRig solver (docs/design/polish-ledger.md "World life"): HL's scripted vignettes (world events, ambient
//! scenes) are `SceneRig` assets: a node graph of *elements* (actions such as `SceneAction_Animation`,
//! `SceneAction_Transform`, FX, audio, visibility) owned by *proxy actors* (`SceneRigProxyActor` -> a spawner), timed
//! by a graph of `TimeRig*Event`s. This module resolves that graph into a flat, absolute timeline in seconds from
//! the rig's start, which the server and client can play without knowing anything about the TimeRig system.
//!
//! Event semantics (derived from `SR_DugbogEatDeer`, whose externals only make sense this way):
//! - `Relative`: the referenced element's `Start` / `Finish` / named symbol, plus `Offset.Time`.
//! - `External`: `DefaultTime` after the *owning element's start* (a Finish = the element's duration; the rig's
//!   own named symbols = seconds after the rig starts). Game code may override it at run time; we use the default.
//! - `Self`: `Offset.Time` after the owning element's start (zero offset = an instant).
//! - `Auto`: the natural end: an animation's clip length, the rig's last child finish otherwise.
//! - `Custom` (`BlendIn`, `BlendOut`, `NaturalFinish`): fired by the action itself; not timing anchors.
//!
//! Element names repeat inside a rig (`TimeRigRelativeEvent_0` x43), so everything is keyed by export index.

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::props::{Properties, Value};
use crate::provider::Provider;
use crate::zen::{ObjRef, Object, PackageHeader};

/// Bump when the output layout or solver rules change.
pub const VERSION: u32 = 3;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Default)]
pub struct Timeline {
    /// World-event name (`WE_DUGBOG_VS_DEER`) and its event map's leaf (`WE_DugbogVsDeer`); empty for a bare solve.
    pub event: String,
    pub map: String,
    /// Where the rig sits in its event map's frame (UE cm, yaw degrees): the `SceneRigActor`'s own component.
    pub root_offset: [f32; 3],
    pub root_yaw_deg: f32,
    /// The SceneRig package path.
    pub rig: String,
    /// Seconds from start to the rig's finish.
    pub duration: f32,
    /// The rig's named symbols (`EatDeer`) as seconds from start.
    pub named: Vec<(String, f32)>,
    pub actors: Vec<Actor>,
    /// Elements owned by the rig itself (audio, messages).
    pub rig_actions: Vec<Action>,
}

impl Timeline {
    /// Art-table kind / animset name of actor `ai` (`we_sr_we_deathday_waltz01_2p_0`): one per rig actor, so events with
    /// several rigs (the Deathday party) never collide.
    pub fn actor_kind(&self, ai: usize) -> String {
        format!("we_{}_{}", self.rig.rsplit('/').next().unwrap_or("").to_ascii_lowercase(), ai)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Default)]
pub struct Actor {
    /// Export index of the proxy element (stable id inside the rig).
    pub id: u32,
    pub name: String,
    /// What the rig spawns for it: the spawner class (`Spawn_BySkeletalMesh`) and its asset, if any. Empty class = the
    /// actor is provided by the event's Blueprint (a placed actor) and must be bound by hand.
    pub spawn_class: String,
    pub asset: String,
    pub actions: Vec<Action>,
    /// Where the actor stands in the rig's frame (UE cm) and its facing (UE yaw degrees), for hand-ported events whose
    /// actors are spread over the event map (the kite stations); `[0; 3]` / 0 = at the rig root, as every SceneRig actor.
    #[serde(default)]
    pub origin: [f32; 3],
    #[serde(default)]
    pub yaw_deg: f32,
    /// Visual scale (0 = unset = 1).
    #[serde(default)]
    pub scale: f32,
}

/// Curve key: (time relative to the action's start, value, interpolation 0 = constant 1 = linear 2 = cubic).
pub type Key = (f32, f32, u8);

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub enum Action {
    Animation { clip: String, layer: String, start: f32, end: f32, blend_in: f32 },
    /// Per-axis (x, y, z) curves, UE axes and centimetres / degrees, relative to the actor's parent transform.
    Transform { start: f32, end: f32, translate: [Vec<Key>; 3], rotate: [Vec<Key>; 3], scale: [Vec<Key>; 3] },
    /// Hidden during the span (`SceneAction_Visibility`: `UserName` says "Hidden").
    Hide { start: f32, end: f32 },
    FadeIn { start: f32, end: f32 },
    FadeOut { start: f32, end: f32 },
    Fx { system: String, bone: String, translation: [f32; 3], rotation: [f32; 4], start: f32, end: f32 },
    Audio { event: String, start: f32, end: f32 },
    WaterRipple { radius: f32, start: f32, end: f32 },
    Message { name: String, start: f32 },
}

struct Rig<'a> {
    p: &'a Provider,
    h: std::sync::Arc<PackageHeader>,
    objs: Vec<Option<Object>>,
    class: Vec<String>,
    /// event export -> owning element export
    owner: HashMap<usize, usize>,
    memo: HashMap<usize, Option<f32>>,
    elem_start: HashMap<usize, Option<f32>>,
    clip_len: HashMap<String, f32>,
}

fn export_of(h: &PackageHeader, p: &Provider, v: &Value) -> Option<usize> {
    match v {
        Value::Object(i) => match p.resolve_package_index(h, *i) {
            ObjRef::Export { pkg, index } if pkg == h.id => Some(index as usize),
            _ => None,
        },
        _ => None,
    }
}

impl Rig<'_> {
    fn props(&self, i: usize) -> Option<&Properties> {
        self.objs.get(i)?.as_ref().map(|o| &*o.props)
    }
    fn obj_idx(&self, i: usize, name: &str) -> Option<usize> {
        let v = self.props(i)?.get(name)?;
        export_of(&self.h, self.p, v)
    }
    fn f32(&self, i: usize, name: &str) -> Option<f32> {
        self.props(i)?.f32(name)
    }
    /// `{OwningElement, Event}` struct property -> event export index.
    fn event_ref(&self, i: usize, name: &str) -> Option<usize> {
        let s = self.props(i)?.strukt(name)?;
        export_of(&self.h, self.p, s.get("Event")?)
    }
    fn offset(&self, ev: usize) -> f32 {
        self.props(ev).and_then(|p| p.strukt("Offset")).and_then(|o| o.f32("Time")).unwrap_or(0.0)
    }
    fn children(&self, i: usize) -> Vec<usize> {
        match self.props(i).and_then(|p| p.array("ChildElements")) {
            Some(a) => a.iter().filter_map(|v| export_of(&self.h, self.p, v)).collect(),
            None => vec![],
        }
    }

    /// The named event of element `el`: `Start`, `Finish` or one of its `NamedSymbols`.
    fn named_event(&self, el: usize, name: &str) -> Option<usize> {
        match name {
            "Start" => self.event_ref(el, "Start"),
            "Finish" => self.event_ref(el, "Finish"),
            other => {
                let syms = self.props(el)?.array("NamedSymbols")?;
                syms.iter().find_map(|s| {
                    let Value::Struct { props, .. } = s else { return None };
                    (props.name("Name") == Some(other)).then(|| export_of(&self.h, self.p, props.get("Event")?)).flatten()
                })
            }
        }
    }

    fn start_of(&mut self, el: usize) -> Option<f32> {
        if let Some(t) = self.elem_start.get(&el) {
            return *t;
        }
        self.elem_start.insert(el, Some(0.0)); // cycle guard
        let t = match self.event_ref(el, "Start") {
            Some(ev) => self.time(ev),
            None => Some(0.0),
        };
        self.elem_start.insert(el, t);
        t
    }

    fn clip_seconds(&mut self, el: usize) -> Option<f32> {
        let clip_obj = self.obj_idx(el, "Animation")?;
        let path = self.props(clip_obj)?.get("AnimationClip").and_then(|v| match v {
            Value::Object(i) => {
                let r = self.p.resolve_package_index(&self.h, *i);
                self.p.obj_package_path(r)
            }
            _ => None,
        })?;
        if let Some(l) = self.clip_len.get(&path) {
            return Some(*l);
        }
        let len = crate::decode::anim::decode(self.p, &path).ok()?.sequence_length;
        self.clip_len.insert(path, len);
        Some(len)
    }

    /// Absolute seconds of event `ev`, `None` when it cannot be resolved.
    fn time(&mut self, ev: usize) -> Option<f32> {
        if let Some(t) = self.memo.get(&ev) {
            return *t;
        }
        self.memo.insert(ev, None); // cycle guard
        let owner = self.owner.get(&ev).copied();
        let class = self.class[ev].clone();
        let is_start = owner.is_some_and(|o| self.event_ref(o, "Start") == Some(ev));
        let t = match class.as_str() {
            "TimeRigRelativeEvent" => {
                let pr = self.props(ev).and_then(|p| p.strukt("ParentReference"));
                let el = pr.and_then(|s| s.get("ReferenceElement")).and_then(|v| export_of(&self.h, self.p, v));
                let name = pr.and_then(|s| s.name("Name")).map(str::to_owned);
                match (el, name) {
                    (Some(el), Some(name)) => {
                        // An element's `Start` with no event of its own (the rig's) is time zero.
                        let base = match self.named_event(el, &name) {
                            Some(pe) => self.time(pe),
                            None if name == "Start" => Some(0.0),
                            None => None,
                        };
                        base.map(|t| t + self.offset(ev))
                    }
                    _ => None,
                }
            }
            "TimeRigExternalEvent" => {
                let base = match owner {
                    Some(o) if !is_start => self.start_of(o).unwrap_or(0.0),
                    _ => 0.0,
                };
                Some(base + self.f32(ev, "DefaultTime").unwrap_or(0.0))
            }
            "TimeRigSelfEvent" => {
                let base = match owner {
                    Some(o) if !is_start => self.start_of(o).unwrap_or(0.0),
                    _ => 0.0,
                };
                Some(base + self.offset(ev))
            }
            "TimeRigAutoEvent" => match owner {
                Some(o) if self.class[o] == "SceneAction_Animation" => {
                    let s = self.start_of(o).unwrap_or(0.0);
                    self.clip_seconds(o).map(|l| s + l)
                }
                _ => None, // resolved by the caller (rig / non-clip natural end)
            },
            _ => None,
        };
        self.memo.insert(ev, t);
        t
    }

    fn span(&mut self, el: usize, rig_end: f32) -> (f32, f32) {
        let s = self.start_of(el).unwrap_or(0.0);
        let e = self.event_ref(el, "Finish").and_then(|ev| self.time(ev)).unwrap_or(rig_end).max(s);
        (s, e)
    }

    fn curve(&self, v: Option<&Properties>) -> [Vec<Key>; 3] {
        let mut out: [Vec<Key>; 3] = Default::default();
        let Some(p) = v else { return out };
        for (axis, pr) in p.0.iter().filter(|x| x.name == "VectorCurves").take(3).enumerate() {
            let Value::Struct { props, .. } = &pr.value else { continue };
            for k in props.array("Keys").unwrap_or(&[]) {
                let Value::Struct { props: kp, .. } = k else { continue };
                let interp = match kp.name("InterpMode").map(|s| s.rsplit("::").next().unwrap_or(s)) {
                    Some("RCIM_Constant") => 0,
                    Some("RCIM_Cubic") => 2,
                    _ => 1,
                };
                out[axis].push((kp.f32("Time").unwrap_or(0.0), kp.f32("Value").unwrap_or(0.0), interp));
            }
        }
        out
    }

    fn path_of_prop(&self, i: usize, name: &str) -> String {
        match self.props(i).and_then(|p| p.get(name)) {
            Some(Value::Object(x)) => {
                let r = self.p.resolve_package_index(&self.h, *x);
                format!("{}", self.p.obj_package_path(r).unwrap_or_default())
            }
            Some(Value::SoftObject { path, .. }) => path.split('.').next().unwrap_or(path).to_owned(),
            _ => String::new(),
        }
    }

    fn action(&mut self, el: usize, rig_end: f32) -> Option<Action> {
        let class = self.class[el].clone();
        let (start, end) = self.span(el, rig_end);
        Some(match class.as_str() {
            "SceneAction_Animation" => {
                let clip_obj = self.obj_idx(el, "Animation")?;
                let clip = self.path_of_prop(clip_obj, "AnimationClip");
                let layer = self.props(el).and_then(|p| p.strukt("Layer")).and_then(|l| l.name("LayerName")).unwrap_or("Base").to_owned();
                let blend_in = self.obj_idx(el, "BlendInTime").and_then(|f| self.f32(f, "Value")).unwrap_or(0.2);
                Action::Animation { clip, layer, start, end, blend_in }
            }
            "SceneAction_Transform" => {
                let p = self.props(el)?;
                if p.get("TranslateCurve").is_none() && p.get("RotateCurve").is_none() && p.get("ScaleCurve").is_none() {
                    return None;
                }
                let t = self.curve(p.strukt("TranslateCurve"));
                let r = self.curve(p.strukt("RotateCurve"));
                let s = self.curve(p.strukt("ScaleCurve"));
                Action::Transform { start, end, translate: t, rotate: r, scale: s }
            }
            "SceneAction_Visibility" => Action::Hide { start, end },
            "SceneAction_ObjectFadeIn" => Action::FadeIn { start, end },
            "SceneAction_ObjectFadeOut" => Action::FadeOut { start, end },
            "BP_SceneAction_FXSystem_C" => {
                let p = self.props(el)?;
                if p.bool("Enabled") == Some(false) {
                    return None;
                }
                let tr = p.strukt("Transform");
                let v3 = tr.and_then(|t| t.vector("Translation")).unwrap_or([0.0; 3]);
                let q = tr.and_then(|t| match t.get("Rotation") {
                    Some(Value::Quat(q)) => Some(*q),
                    _ => None,
                });
                let system = self.path_of_prop(el, "DefaultParticleSystem");
                let bone = self.props(el).and_then(|p| p.name("AttachPointName")).unwrap_or("").to_owned();
                Action::Fx { system, bone, translation: v3, rotation: q.unwrap_or([0.0, 0.0, 0.0, 1.0]), start, end }
            }
            "SceneAction_AkAudioEvent" => {
                let ev = self.props(el)?.strukt("Event")?.strukt("DefaultEvent")?;
                let name = match ev.get("EventName") {
                    Some(Value::Str(s)) | Some(Value::Name(s)) | Some(Value::Text(s)) => s.clone(),
                    _ => String::new(),
                };
                Action::Audio { event: name, start, end }
            }
            "SceneAction_WaterRipple" => Action::WaterRipple { radius: self.f32(el, "Radius").unwrap_or(40.0), start, end },
            "SceneAction_HermesMessageAdvancedStartEnd" => Action::Message { name: self.props(el)?.name("StartMessage").unwrap_or("").to_owned(), start },
            _ => return None,
        })
    }
}

/// Resolves one SceneRig package into a [`Timeline`].
pub fn solve(p: &Provider, path: &str) -> Result<Timeline> {
    let h = p.header_by_path(path).with_context(|| format!("SceneRig {path}"))?;
    let n = h.exports.len();
    let mut objs = Vec::with_capacity(n);
    let mut class = Vec::with_capacity(n);
    for i in 0..n {
        class.push(p.class_name(&h, i));
        objs.push(Object::load(p, h.clone(), i).ok());
    }
    let mut rig = Rig { p, h: h.clone(), objs, class, owner: HashMap::new(), memo: HashMap::new(), elem_start: HashMap::new(), clip_len: HashMap::new() };
    let rig_idx = (0..n).find(|&i| rig.class[i] == "SceneRig").context("no SceneRig export")?;
    // Event ownership: every element's {Start, Finish, Blend*, ...} and the rig's NamedSymbols.
    for el in 0..n {
        let Some(props) = rig.props(el) else { continue };
        let mut pairs: Vec<usize> = vec![];
        for pr in &props.0 {
            if let Value::Struct { props: s, .. } = &pr.value
                && let Some(ev) = s.get("Event").and_then(|v| export_of(&h, p, v))
            {
                pairs.push(ev);
            }
            if pr.name == "NamedSymbols"
                && let Value::Array(a) = &pr.value
            {
                for s in a {
                    if let Value::Struct { props: sp, .. } = s
                        && let Some(ev) = sp.get("Event").and_then(|v| export_of(&h, p, v))
                    {
                        pairs.push(ev);
                    }
                }
            }
        }
        for ev in pairs {
            rig.owner.entry(ev).or_insert(el);
        }
    }
    // The rig's natural end needs its children's finishes; solve them with the rig end unknown first.
    let proxies: Vec<usize> = rig.children(rig_idx).into_iter().filter(|&c| rig.class[c] == "SceneRigProxyActor").collect();
    let mut rig_children: Vec<usize> = rig.children(rig_idx);
    for &pxy in &proxies {
        rig_children.extend(rig.children(pxy));
    }
    let mut end = 0.0f32;
    for &el in &rig_children {
        if matches!(rig.class[el].as_str(), "SceneRigProxyActor") {
            continue;
        }
        let (s, e) = {
            let s = rig.start_of(el).unwrap_or(0.0);
            let e = rig.event_ref(el, "Finish").and_then(|ev| rig.time(ev));
            (s, e)
        };
        end = end.max(e.unwrap_or(s));
    }
    // Named symbols.
    let mut named = vec![];
    let syms: Vec<(String, usize)> = rig
        .props(rig_idx)
        .and_then(|p| p.array("NamedSymbols"))
        .map(|a| {
            a.iter()
                .filter_map(|s| {
                    let Value::Struct { props, .. } = s else { return None };
                    Some((props.name("Name")?.to_owned(), props.get("Event").and_then(|v| export_of(&h, p, v))?))
                })
                .collect()
        })
        .unwrap_or_default();
    for (name, ev) in syms {
        if let Some(t) = rig.time(ev) {
            named.push((name, t));
        }
    }
    let mut actors = vec![];
    for &pxy in &proxies {
        let spawner = rig.obj_idx(pxy, "Actor").and_then(|a| rig.obj_idx(a, "Spawner"));
        let (spawn_class, asset) = match spawner {
            Some(sp) => {
                let asset = rig.props(sp).map(|pr| {
                    ["SkeletalMesh", "StaticMesh", "ActorClass", "Class", "Blueprint"]
                        .iter()
                        .find_map(|k| pr.get(k).map(|_| rig.path_of_prop(sp, k)))
                        .unwrap_or_default()
                });
                (rig.class[sp].clone(), asset.unwrap_or_default())
            }
            None => (String::new(), String::new()),
        };
        // `Spawn_ByDBInfo`: a character from the game DB (a ghost, a student); the asset reads `db:<type>:<id>`.
        let (spawn_class, asset) = match spawner.and_then(|sp| rig.props(sp).and_then(|pr| pr.strukt("DBInfo")).map(|d| (sp, d))) {
            Some((sp, d)) if rig.class[sp] == "Spawn_ByDBInfo" => {
                let g = |k: &str| match d.get(k) {
                    Some(Value::Str(s)) | Some(Value::Name(s)) | Some(Value::Text(s)) => s.clone(),
                    _ => String::new(),
                };
                (spawn_class, format!("db:{}:{}", g("ObjectType"), g("ObjectToSpawn")))
            }
            _ => (spawn_class, asset),
        };
        let mut actions = vec![];
        for el in rig.children(pxy) {
            if let Some(a) = rig.action(el, end) {
                actions.push(a);
            }
        }
        let name = rig.props(pxy).and_then(|p| p.name("UserName")).unwrap_or("").to_owned();
        actors.push(Actor { id: pxy as u32, name, spawn_class, asset, actions, ..Default::default() });
    }
    let mut rig_actions = vec![];
    for el in rig.children(rig_idx) {
        if rig.class[el] != "SceneRigProxyActor"
            && let Some(a) = rig.action(el, end)
        {
            rig_actions.push(a);
        }
    }
    // An animation that runs to the end of the rig / its clip: grow the duration to the latest action end.
    let mut duration = end;
    for a in actors.iter().flat_map(|a| a.actions.iter()).chain(rig_actions.iter()) {
        let e = match a {
            Action::Animation { end, .. } | Action::Transform { end, .. } | Action::Hide { end, .. } | Action::FadeIn { end, .. } | Action::FadeOut { end, .. } | Action::Fx { end, .. } | Action::Audio { end, .. } | Action::WaterRipple { end, .. } => *end,
            Action::Message { start, .. } => *start,
        };
        duration = duration.max(e);
    }
    Ok(Timeline { rig: path.to_owned(), duration, named, actors, rig_actions, ..Default::default() })
}

#[derive(Serialize, Deserialize)]
struct Cache {
    version: u32,
    rigs: Vec<Timeline>,
}

/// The cached timelines, if current.
pub fn load_cached(cache: &Path) -> Option<Vec<Timeline>> {
    let c: Cache = serde_json::from_slice(&std::fs::read(cache).ok()?).ok()?;
    (c.version == VERSION).then_some(c.rigs)
}

/// Writes `rigs` next to the other world-event data.
pub fn save(cache: &Path, rigs: &[Timeline]) -> Result<()> {
    if let Some(d) = cache.parent() {
        std::fs::create_dir_all(d).ok();
    }
    crate::cache::write_file_atomic(cache, &serde_json::to_vec(&Cache { version: VERSION, rigs: rigs.to_vec() })?).with_context(|| format!("writing {}", cache.display()))?;
    Ok(())
}

/// The SceneRigs an event map plays: (rig package, offset UE cm, yaw degrees) per `SceneRig_Direct` provider, with the
/// placement of the `SceneRigActor` that uses it (its `SceneComponent`'s relative transform).
pub fn rigs_of_map(p: &Provider, map_path: &str) -> Vec<(String, [f32; 3], f32)> {
    let Ok(h) = p.header_by_path(map_path) else { return vec![] };
    let n = h.exports.len();
    let mut out = vec![];
    for i in 0..n {
        if p.class_name(&h, i) != "SceneRig_Direct" {
            continue;
        }
        let Ok(o) = Object::load(p, h.clone(), i) else { continue };
        let rig = match o.props.get("SceneRig") {
            Some(Value::SoftObject { path, .. }) => path.split('.').next().unwrap_or(path).to_owned(),
            Some(Value::Object(x)) => {
                let r = p.resolve_package_index(&h, *x);
                match p.obj_package_path(r) {
                    Some(s) => s,
                    None => continue,
                }
            }
            _ => continue,
        };
        // The actor that names this provider.
        let (mut off, mut yaw) = ([0.0; 3], 0.0);
        for j in 0..n {
            if p.class_name(&h, j) != "SceneRigActor" {
                continue;
            }
            let Ok(a) = Object::load(p, h.clone(), j) else { continue };
            if a.props.get("SceneRigProvider").and_then(|v| export_of(&h, p, v)) != Some(i) {
                continue;
            }
            if let Some(c) = a.props.get("SceneComponent").and_then(|v| export_of(&h, p, v))
                && let Ok(co) = Object::load(p, h.clone(), c)
            {
                off = co.props.vector("RelativeLocation").unwrap_or([0.0; 3]);
                yaw = co.props.rotator("RelativeRotation").map_or(0.0, |r| r[1]);
            }
        }
        out.push((rig, off, yaw));
    }
    out
}

/// Every scripted world event's timeline (events whose map plays a SceneRig), cached in `cache`.
/// Timelines of Blueprint-scripted events that we hand-port (their K2 graphs are not decoded; their data is baked by
/// [`super::bpdata`] readers): `event` is the world-event table row.
pub fn extra_timelines(p: &Provider, e: &super::worldevents::WorldEvent) -> Vec<Timeline> {
    let mut v = vec![];
    if e.name == "WE_MAGIC_KITE_BATTLE" {
        match super::kites::build(p, e.map_path.as_deref().unwrap_or("")) {
            Ok(mut t) => {
                t.event = e.name.clone();
                t.map = e.map.clone();
                v.push(t);
            }
            Err(err) => eprintln!("scenerig: {} kites: {err:#}", e.name),
        }
    }
    v
}

pub fn load_or_build(p: &Provider, events: &[super::worldevents::WorldEvent], cache: &Path) -> Result<(Vec<Timeline>, bool)> {
    if let Some(r) = load_cached(cache) {
        return Ok((r, true));
    }
    let mut rigs = vec![];
    for e in events.iter().filter(|e| !e.map.is_empty() && e.status == "FUNCTIONAL") {
        let Some(map_path) = e.map_path.as_deref() else { continue };
        rigs.extend(extra_timelines(p, e));
        for (rig, off, yaw) in rigs_of_map(p, map_path) {
            match solve(p, &rig) {
                Ok(mut t) => {
                    t.event = e.name.clone();
                    t.map = e.map.clone();
                    t.root_offset = off;
                    t.root_yaw_deg = yaw;
                    rigs.push(t);
                }
                Err(err) => eprintln!("scenerig: {} ({rig}): {err:#}", e.name),
            }
        }
    }
    save(cache, &rigs)?;
    Ok((rigs, false))
}
