//! HL's music SoundBank (`music_akb.bnk`, bank version 140): the HIRC music object types
//! (segment 10 / track 11 / switch 12 / random-sequence 13), events (4) and actions (3).
//! Field-for-field port of `tools/hlconv/src/MusicBank.cs` (proven 7,279/7,279 objects on the
//! real bank, every object consuming its declared size exactly), on top of
//! [`crate::wwise::Chunks`] for the outer BKHD/DIDX/DATA/HIRC framing.

use std::collections::HashMap;

use anyhow::{Result, bail, ensure};

use crate::reader::Reader;
use crate::wwise::Chunks;

pub const SUPPORTED_VERSION: u32 = 140;

#[derive(Clone, Debug, Default)]
pub struct NodeBase {
    pub bus: u32,
    pub parent: u32,
    /// Property id -> raw 32-bit value (ordered as stored).
    pub props: Vec<(u8, u32)>,
    pub state_groups: Vec<(u32, Vec<u32>)>,
    pub rtpcs: Vec<(u32, u32)>,
}

impl NodeBase {
    /// A float property (id 0 = volume dB), last write wins like the C# dictionary.
    pub fn prop(&self, id: u8) -> Option<f32> {
        self.props.iter().rev().find(|p| p.0 == id).map(|p| f32::from_bits(p.1))
    }
}

#[derive(Clone, Debug, Default)]
pub struct Meter {
    pub grid_period_ms: f64,
    pub grid_offset_ms: f64,
    pub tempo: f32,
    pub beats_per_bar: u8,
    pub beat_value: u8,
}

#[derive(Clone, Debug)]
pub struct Stinger {
    pub trigger: u32,
    pub segment: u32,
    pub sync: u32,
    pub cue_filter: u32,
    pub dont_repeat_ms: i32,
    pub lookahead: u32,
}

#[derive(Clone, Copy, Debug)]
pub struct Fade {
    pub time_ms: i32,
    pub curve: u32,
    pub offset_ms: i32,
}

#[derive(Clone, Debug)]
pub struct TransObject {
    pub segment: u32,
    pub fade_in: Fade,
    pub fade_out: Fade,
    pub play_pre_entry: bool,
    pub play_post_exit: bool,
}

#[derive(Clone, Debug)]
pub struct Rule {
    pub src: Vec<i32>,
    pub dst: Vec<i32>,
    pub src_fade: Fade,
    pub src_sync: u32,
    pub src_cue_filter: u32,
    pub play_post_exit: bool,
    pub dst_fade: Fade,
    pub dst_cue_filter: u32,
    pub jump_to: u32,
    pub jump_type: u16,
    pub entry: u16,
    pub play_pre_entry: bool,
    pub match_cue: bool,
    pub transition: Option<TransObject>,
}

#[derive(Clone, Debug, Default)]
pub struct MusicNode {
    pub flags: u8,
    pub base: NodeBase,
    pub children: Vec<u32>,
    pub meter: Meter,
    pub stingers: Vec<Stinger>,
    /// Switch / random-sequence only.
    pub rules: Vec<Rule>,
}

#[derive(Clone, Debug)]
pub struct Marker {
    pub id: u32,
    pub pos_ms: f64,
    pub name: String,
}

#[derive(Clone, Debug)]
pub struct PlaylistItem {
    pub segment: u32,
    pub item_id: u32,
    pub num_children: u32,
    pub rs_type: u32,
    pub looping: i16,
    pub loop_min: i16,
    pub loop_max: i16,
    pub weight: u32,
    pub avoid_repeat: u16,
    pub use_weight: bool,
    pub shuffle: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct TreeNode {
    pub key: u32,
    pub value: u32,
    pub weight: u16,
    pub probability: u16,
}

#[derive(Clone, Debug, Default)]
pub struct Switch {
    pub continue_playback: bool,
    pub groups: Vec<u32>,
    pub group_types: Vec<u8>,
    pub mode: u8,
    pub tree: Vec<TreeNode>,
}

/// One leaf of a switch's decision tree: key per group level (0 = any) -> node (0 = nothing).
#[derive(Clone, Debug)]
pub struct SwitchPath {
    pub keys: Vec<u32>,
    pub node: u32,
    pub weight: u16,
}

impl Switch {
    pub fn paths(&self) -> Vec<SwitchPath> {
        let mut out = vec![];
        if self.tree.is_empty() {
            return out;
        }
        fn walk(s: &Switch, idx: usize, depth: usize, keys: Vec<u32>, out: &mut Vec<SwitchPath>) {
            let n = s.tree[idx];
            if depth == s.groups.len() {
                out.push(SwitchPath { keys, node: n.value, weight: n.weight });
                return;
            }
            let first = (n.value & 0xFFFF) as usize;
            let cnt = (n.value >> 16) as usize;
            let mut c = first;
            while c < first + cnt && c < s.tree.len() {
                let mut k = keys.clone();
                k.push(s.tree[c].key);
                walk(s, c, depth + 1, k, out);
                c += 1;
            }
        }
        walk(self, 0, 0, vec![], &mut out);
        out
    }
}

#[derive(Clone, Debug)]
pub struct TrackSource {
    pub plugin: u32,
    pub stream: u8,
    pub media: u32,
    pub mem_size: u32,
    pub bits: u8,
}

#[derive(Clone, Debug)]
pub struct Clip {
    pub sub_track: u32,
    pub media: u32,
    pub event_id: u32,
    pub play_at_ms: f64,
    pub begin_trim_ms: f64,
    pub end_trim_ms: f64,
    pub src_duration_ms: f64,
}

#[derive(Clone, Debug)]
pub struct TrackSwitch {
    pub group_type: u8,
    pub group: u32,
    pub default: u32,
    pub assoc: Vec<u32>,
}

#[derive(Clone, Debug, Default)]
pub struct Track {
    pub flags: u8,
    pub sources: Vec<TrackSource>,
    pub clips: Vec<Clip>,
    pub sub_tracks: u32,
    pub automation_count: i32,
    pub base: NodeBase,
    pub track_type: u8,
    pub switch: Option<TrackSwitch>,
    pub lookahead_ms: i32,
}

#[derive(Clone, Debug, Default)]
pub struct Action {
    pub action_type: u16,
    pub target: u32,
    /// SetState / SetSwitch only.
    pub group: u32,
    pub value: u32,
}

#[derive(Clone, Debug)]
pub enum Obj {
    Action(Action),
    Event(Vec<u32>),
    Segment(MusicNode, f64, Vec<Marker>),
    Track(Track),
    Switch(MusicNode, Switch),
    RanSeq(MusicNode, Vec<PlaylistItem>),
}

impl Obj {
    pub fn music(&self) -> Option<&MusicNode> {
        match self {
            Obj::Segment(m, ..) | Obj::Switch(m, _) | Obj::RanSeq(m, _) => Some(m),
            _ => None,
        }
    }
}

pub struct MusicBank {
    pub version: u32,
    pub bank_id: u32,
    pub chunks: Chunks,
    /// Decoded objects in bank order (a repeated id replaces in place, like the C# dictionary).
    pub objects: Vec<(u32, Obj)>,
    pub index: HashMap<u32, usize>,
    pub census: HashMap<u8, usize>,
    pub errors: Vec<String>,
}

impl MusicBank {
    pub fn get(&self, id: u32) -> Option<&Obj> {
        self.index.get(&id).map(|&i| &self.objects[i].1)
    }

    /// Media `id` from this bank's own DATA chunk.
    pub fn embedded_media(&self, id: u32) -> Option<&[u8]> {
        self.chunks.embedded_media(id)
    }

    pub fn parse(b: &[u8]) -> Result<MusicBank> {
        let chunks = Chunks::read(b)?;
        if chunks.version != SUPPORTED_VERSION {
            bail!("bank version {} (only {SUPPORTED_VERSION} is supported; HIRC layouts differ between versions)", chunks.version);
        }
        let Some((hoff, hlen)) = chunks.hirc else { bail!("bank has no HIRC chunk") };
        let mut bank = MusicBank {
            version: chunks.version,
            bank_id: chunks.bank_id,
            chunks,
            objects: vec![],
            index: HashMap::new(),
            census: HashMap::new(),
            errors: vec![],
        };
        ensure!(hoff + 4 <= b.len(), "HIRC runs past end of bank");
        let count = u32::from_le_bytes(b[hoff..hoff + 4].try_into().unwrap());
        let mut o = hoff + 4;
        for _ in 0..count {
            ensure!(o + 9 <= b.len(), "HIRC object header runs past end of bank");
            let ty = b[o];
            let size = u32::from_le_bytes(b[o + 1..o + 5].try_into().unwrap()) as usize;
            let id = u32::from_le_bytes(b[o + 5..o + 9].try_into().unwrap());
            ensure!(size >= 4 && o + 5 + size <= b.len(), "HIRC object {id} runs past end of bank");
            let data = &b[o + 9..o + 5 + size];
            o += 5 + size;
            *bank.census.entry(ty).or_insert(0) += 1;
            let mut r = Reader::new(data);
            let res = match ty {
                3 => read_action(&mut r).map(Obj::Action),
                4 => (|| {
                    let n = read_var(&mut r)?;
                    (0..n).map(|_| r.u32()).collect::<Result<Vec<_>>>().map(Obj::Event)
                })(),
                10 => read_segment(&mut r),
                11 => read_track(&mut r).map(Obj::Track),
                12 => read_switch(&mut r),
                13 => read_ranseq(&mut r),
                _ => continue,
            };
            let res = res.and_then(|obj| {
                if ty != 3 && r.pos != data.len() {
                    bail!("consumed {} of {} bytes", r.pos, data.len());
                }
                Ok(obj)
            });
            match res {
                Ok(obj) => match bank.index.get(&id) {
                    Some(&i) => bank.objects[i].1 = obj,
                    None => {
                        bank.index.insert(id, bank.objects.len());
                        bank.objects.push((id, obj));
                    }
                },
                Err(e) => bank.errors.push(format!("object {id} type {ty}: {e:#}")),
            }
        }
        if o != hoff + hlen {
            bank.errors.push(format!("HIRC ended at {o}, chunk ends at {}", hoff + hlen));
        }
        Ok(bank)
    }
}

fn read_var(r: &mut Reader) -> Result<u32> {
    let mut v: u32 = 0;
    for _ in 0..5 {
        let c = r.u8()?;
        v = (v << 7) | u32::from(c & 0x7F);
        if c & 0x80 == 0 {
            return Ok(v);
        }
    }
    bail!("bad varint")
}

fn read_props(r: &mut Reader) -> Result<Vec<(u8, u32)>> {
    let n = r.u8()? as usize;
    let ids = r.take(n)?.to_vec();
    ids.into_iter().map(|id| Ok((id, r.u32()?))).collect()
}

fn skip_ranged_props(r: &mut Reader) -> Result<()> {
    let n = r.u8()? as usize;
    r.skip(n + 8 * n)
}

fn read_node_base(r: &mut Reader) -> Result<NodeBase> {
    let mut nb = NodeBase::default();
    r.u8()?; // bIsOverrideParentFX
    let nfx = r.u8()? as usize;
    if nfx > 0 {
        r.u8()?;
        r.skip(nfx * 7)?;
    }
    r.u8()?; // bIsOverrideParentMetadata
    let nmd = r.u8()? as usize;
    r.skip(nmd * 6)?;
    r.u8()?; // bOverrideAttachmentParams
    nb.bus = r.u32()?;
    nb.parent = r.u32()?;
    r.u8()?; // priority flags
    nb.props = read_props(r)?;
    skip_ranged_props(r)?;
    let pos = r.u8()?;
    if (pos >> 1) & 1 != 0 {
        r.u8()?; // 3d bits
        if (pos >> 5) & 3 != 0 {
            r.u8()?;
            r.i32()?;
            let nv = r.u32()? as usize;
            r.skip(nv * 16)?;
            let npl = r.u32()? as usize;
            r.skip(npl * 8 + npl * 12)?;
        }
    }
    let aux = r.u8()?;
    if (aux >> 3) & 1 != 0 {
        r.skip(16)?;
    }
    r.u32()?; // reflections aux bus
    r.skip(6)?; // advanced settings
    let nsp = read_var(r)?;
    for _ in 0..nsp {
        read_var(r)?;
        r.u8()?;
        r.u8()?;
    }
    let nsg = read_var(r)?;
    for _ in 0..nsg {
        let g = r.u32()?;
        r.u8()?;
        let ns = read_var(r)?;
        let mut sts = vec![];
        for _ in 0..ns {
            sts.push(r.u32()?);
            r.u32()?;
        }
        nb.state_groups.push((g, sts));
    }
    let nc = r.u16()?;
    for _ in 0..nc {
        let rid = r.u32()?;
        r.u8()?;
        r.u8()?;
        let pid = read_var(r)?;
        r.u32()?;
        r.u8()?;
        let n = r.u16()? as usize;
        r.skip(n * 12)?;
        nb.rtpcs.push((rid, pid));
    }
    Ok(nb)
}

fn read_music_node(r: &mut Reader) -> Result<MusicNode> {
    let mut m = MusicNode { flags: r.u8()?, base: read_node_base(r)?, ..Default::default() };
    let n = r.u32()?;
    for _ in 0..n {
        m.children.push(r.u32()?);
    }
    m.meter = Meter { grid_period_ms: r.f64()?, grid_offset_ms: r.f64()?, tempo: r.f32()?, beats_per_bar: r.u8()?, beat_value: r.u8()? };
    r.u8()?; // meter override flag
    let ns = r.u32()?;
    for _ in 0..ns {
        m.stingers.push(Stinger {
            trigger: r.u32()?,
            segment: r.u32()?,
            sync: r.u32()?,
            cue_filter: r.u32()?,
            dont_repeat_ms: r.i32()?,
            lookahead: r.u32()?,
        });
    }
    Ok(m)
}

fn read_fade(r: &mut Reader) -> Result<Fade> {
    Ok(Fade { time_ms: r.i32()?, curve: r.u32()?, offset_ms: r.i32()? })
}

fn read_trans_node(r: &mut Reader) -> Result<MusicNode> {
    let mut m = read_music_node(r)?;
    let nr = r.u32()?;
    for _ in 0..nr {
        let ns = r.u32()?;
        let src = (0..ns).map(|_| r.i32()).collect::<Result<Vec<_>>>()?;
        let nd = r.u32()?;
        let dst = (0..nd).map(|_| r.i32()).collect::<Result<Vec<_>>>()?;
        let src_fade = read_fade(r)?;
        let src_sync = r.u32()?;
        let src_cue_filter = r.u32()?;
        let play_post_exit = r.u8()? != 0;
        let dst_fade = read_fade(r)?;
        let dst_cue_filter = r.u32()?;
        let jump_to = r.u32()?;
        let jump_type = r.u16()?;
        let entry = r.u16()?;
        let play_pre_entry = r.u8()? != 0;
        let match_cue = r.u8()? != 0;
        let transition = if r.u8()? != 0 {
            Some(TransObject {
                segment: r.u32()?,
                fade_in: read_fade(r)?,
                fade_out: read_fade(r)?,
                play_pre_entry: r.u8()? != 0,
                play_post_exit: r.u8()? != 0,
            })
        } else {
            None
        };
        m.rules.push(Rule {
            src,
            dst,
            src_fade,
            src_sync,
            src_cue_filter,
            play_post_exit,
            dst_fade,
            dst_cue_filter,
            jump_to,
            jump_type,
            entry,
            play_pre_entry,
            match_cue,
            transition,
        });
    }
    Ok(m)
}

fn cstring(r: &mut Reader) -> Result<String> {
    let rest = &r.buf()[r.pos..];
    let Some(end) = rest.iter().position(|&c| c == 0) else { bail!("unterminated string") };
    let s = String::from_utf8_lossy(&rest[..end]).into_owned();
    r.skip(end + 1)?;
    Ok(s)
}

fn read_segment(r: &mut Reader) -> Result<Obj> {
    let m = read_music_node(r)?;
    let dur = r.f64()?;
    let n = r.u32()?;
    let mut markers = vec![];
    for _ in 0..n {
        markers.push(Marker { id: r.u32()?, pos_ms: r.f64()?, name: cstring(r)? });
    }
    Ok(Obj::Segment(m, dur, markers))
}

fn read_ranseq(r: &mut Reader) -> Result<Obj> {
    let m = read_trans_node(r)?;
    let n = r.u32()?;
    let mut pl = vec![];
    for _ in 0..n {
        pl.push(PlaylistItem {
            segment: r.u32()?,
            item_id: r.u32()?,
            num_children: r.u32()?,
            rs_type: r.u32()?,
            looping: r.i16()?,
            loop_min: r.i16()?,
            loop_max: r.i16()?,
            weight: r.u32()?,
            avoid_repeat: r.u16()?,
            use_weight: r.u8()? != 0,
            shuffle: r.u8()? != 0,
        });
    }
    Ok(Obj::RanSeq(m, pl))
}

fn read_switch(r: &mut Reader) -> Result<Obj> {
    let m = read_trans_node(r)?;
    let mut s = Switch { continue_playback: r.u8()? != 0, ..Default::default() };
    let depth = r.u32()?;
    for _ in 0..depth {
        s.groups.push(r.u32()?);
    }
    for _ in 0..depth {
        s.group_types.push(r.u8()?);
    }
    let size = r.u32()?;
    s.mode = r.u8()?;
    for _ in 0..size / 12 {
        s.tree.push(TreeNode { key: r.u32()?, value: r.u32()?, weight: r.u16()?, probability: r.u16()? });
    }
    Ok(Obj::Switch(m, s))
}

fn read_track(r: &mut Reader) -> Result<Track> {
    let mut t = Track { flags: r.u8()?, ..Default::default() };
    let ns = r.u32()?;
    for _ in 0..ns {
        t.sources.push(TrackSource { plugin: r.u32()?, stream: r.u8()?, media: r.u32()?, mem_size: r.u32()?, bits: r.u8()? });
    }
    let nc = r.u32()?;
    for _ in 0..nc {
        t.clips.push(Clip {
            sub_track: r.u32()?,
            media: r.u32()?,
            event_id: r.u32()?,
            play_at_ms: r.f64()?,
            begin_trim_ms: r.f64()?,
            end_trim_ms: r.f64()?,
            src_duration_ms: r.f64()?,
        });
    }
    t.sub_tracks = if nc > 0 { r.u32()? } else { 0 };
    let na = r.u32()?;
    for _ in 0..na {
        r.u32()?;
        r.u32()?;
        let np = r.u32()? as usize;
        r.skip(np * 12)?;
    }
    t.automation_count = na as i32;
    t.base = read_node_base(r)?;
    t.track_type = r.u8()?;
    if t.track_type == 3 {
        let group_type = r.u8()?;
        let group = r.u32()?;
        let default = r.u32()?;
        let n = r.u32()?;
        let assoc = (0..n).map(|_| r.u32()).collect::<Result<Vec<_>>>()?;
        read_fade(r)?;
        r.u32()?;
        r.u32()?;
        read_fade(r)?;
        t.switch = Some(TrackSwitch { group_type, group, default, assoc });
    }
    t.lookahead_ms = r.i32()?;
    Ok(t)
}

fn read_action(r: &mut Reader) -> Result<Action> {
    let mut a = Action { action_type: r.u16()?, target: r.u32()?, ..Default::default() };
    r.u8()?; // target is a bus
    read_props(r)?;
    skip_ranged_props(r)?;
    let hi = a.action_type & 0xFF00;
    if hi == 0x1200 || hi == 0x1900 {
        a.group = r.u32()?;
        a.value = r.u32()?;
    }
    Ok(a)
}
