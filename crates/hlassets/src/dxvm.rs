//! A CPU interpreter for Direct3D 11 compute shaders (`crate::dxbc`), enough to run HL's GPU
//! Niagara simulation shaders exactly as compiled (docs/design/spell-vfx.md).
//!
//! It executes like the GPU does: a thread group is one **wave** of up to [`LANES`] lanes and
//! every instruction runs across the active lanes under an execution mask (`if`/`else`/`loop`/
//! `break`/`continue` push and pop masks). That amortises decoding over the wave and lets the
//! per-lane loops vectorise. Barriers (`sync`) are no-ops: the whole group is one wave.
//!
//! - Typed buffers (`Buffer<T>` / `RWBuffer<T>`) hold one 32-bit channel per element (UE binds
//!   R32 formats); constant buffers are `u32` arrays; groupshared memory is per group.
//! - Arithmetic follows D3D10+ rules (IEEE floats, wrapping ints, `0xFFFFFFFF` booleans,
//!   `udiv` by zero = all ones, shifts masked to 5 bits). Atomics run lane by lane, in order.

use std::collections::HashMap;

use anyhow::{Result, bail};

use crate::dxbc::{Index, Operand, Shader, op, operand};

/// Lanes per wave (HL's Niagara shaders use 64-thread groups).
pub const LANES: usize = 64;

/// A bound buffer (one 32-bit channel per element unless [`Buf::typed`]). Shared copy-on-write,
/// so a dispatch split over threads shares its inputs and gives each slice its own outputs.
#[derive(Clone, Debug, Default)]
pub struct Buf {
    pub data: std::sync::Arc<Vec<u32>>,
    /// Channels per element of a typed SRV (`Buffer<float4>` = 4) for `ld`; 0 = 1.
    pub comps: u32,
}

impl Buf {
    pub fn new(data: Vec<u32>) -> Buf {
        Buf { data: std::sync::Arc::new(data), comps: 0 }
    }
    /// A typed buffer of `comps`-channel elements (`Buffer<uint2>`, `Buffer<float4>`, …).
    pub fn typed(data: Vec<u32>, comps: u32) -> Buf {
        Buf { data: std::sync::Arc::new(data), comps }
    }
    /// The contents, without a copy when nothing else shares them.
    pub fn into_vec(self) -> Vec<u32> {
        std::sync::Arc::try_unwrap(self.data).unwrap_or_else(|a| (*a).clone())
    }
}

/// A bound 2D/3D texture (RGBA f32 texels, shared), sampled (tri)linearly, wrapping or
/// clamping per axis (the sampler state the data interface binds).
#[derive(Clone, Debug, Default)]
pub struct Tex {
    pub w: u32,
    pub h: u32,
    pub d: u32,
    pub texels: std::sync::Arc<Vec<[f32; 4]>>,
    pub wrap: [bool; 3],
}

#[derive(Clone, Default)]
pub struct Bindings {
    pub cb: HashMap<u32, Vec<u32>>,
    pub srv: HashMap<u32, Buf>,
    pub tex: HashMap<u32, Tex>,
    pub uav: HashMap<u32, Buf>,
}

/// Pre-computed structure: matching else/endif/endloop.
pub struct Program {
    pub shader: Shader,
    jump: Vec<usize>,
    /// tgsm id → (stride bytes (0 = raw), length in u32s)
    tgsm: Vec<(u32, usize)>,
}

impl Program {
    pub fn new(shader: Shader) -> Result<Program> {
        let n = shader.instrs.len();
        let mut jump = vec![usize::MAX; n];
        let mut st: Vec<(u32, usize, Option<usize>)> = vec![];
        for (pc, ins) in shader.instrs.iter().enumerate() {
            match ins.op {
                op::IF => st.push((op::IF, pc, None)),
                op::ELSE => {
                    let Some(top) = st.last_mut() else { bail!("else without if at {pc}") };
                    top.2 = Some(pc);
                }
                op::ENDIF => {
                    let Some((_, ifpc, elsepc)) = st.pop() else { bail!("endif without if at {pc}") };
                    match elsepc {
                        Some(e) => {
                            jump[ifpc] = e;
                            jump[e] = pc;
                        }
                        None => jump[ifpc] = pc,
                    }
                }
                op::LOOP => st.push((op::LOOP, pc, None)),
                op::ENDLOOP => {
                    let Some((_, lpc, _)) = st.pop() else { bail!("endloop without loop at {pc}") };
                    jump[lpc] = pc;
                    jump[pc] = lpc;
                }
                // switch / retc / call / callc: not used by Niagara simulation shaders.
                op::SWITCH | op::RETC | 4 | 5 => bail!("unsupported control flow (opcode {}) at {pc}", ins.op),
                _ => {}
            }
        }
        anyhow::ensure!(st.is_empty(), "unbalanced control flow");
        let mut tgsm = vec![];
        for (o, t) in &shader.decls {
            match *o {
                op::DCL_TGSM_STRUCTURED if t.len() >= 4 => {
                    let id = t[1] as usize;
                    if tgsm.len() <= id {
                        tgsm.resize(id + 1, (0, 0));
                    }
                    tgsm[id] = (t[2], (t[2] as usize / 4) * t[3] as usize);
                }
                op::DCL_TGSM_RAW if t.len() >= 3 => {
                    let id = t[1] as usize;
                    if tgsm.len() <= id {
                        tgsm.resize(id + 1, (0, 0));
                    }
                    tgsm[id] = (0, t[2] as usize / 4);
                }
                _ => {}
            }
        }
        Ok(Program { shader, jump, tgsm })
    }
}

/// Lane values of one 4-component operand.
type V4 = [[u32; LANES]; 4];

#[inline]
fn f(x: u32) -> f32 {
    f32::from_bits(x)
}
#[inline]
fn b(x: f32) -> u32 {
    x.to_bits()
}
#[inline]
fn m(c: bool) -> u32 {
    if c { u32::MAX } else { 0 }
}

fn f16_to_f32(h: u16) -> f32 {
    crate::decode::staticmesh::half(h)
}

fn f32_to_f16(v: f32) -> u16 {
    let x = v.to_bits();
    let sign = ((x >> 16) & 0x8000) as u16;
    let e = ((x >> 23) & 0xFF) as i32 - 127 + 15;
    let mant = x & 0x7F_FFFF;
    if ((x >> 23) & 0xFF) == 0xFF {
        return sign | 0x7C00 | if mant != 0 { 0x200 } else { 0 };
    }
    if e >= 31 {
        return sign | 0x7C00;
    }
    if e <= 0 {
        if e < -10 {
            return sign;
        }
        let m = (mant | 0x80_0000) >> (1 - e);
        return sign | ((m + 0x1000) >> 13) as u16;
    }
    let h = sign | ((e as u16) << 10) | (mant >> 13) as u16;
    if mant & 0x1000 != 0 { h.wrapping_add(1) } else { h }
}

#[derive(Clone, Copy, Debug)]
enum Frame {
    /// Saved mask outside the `if`, and the lanes still owed the `else`.
    If { outer: u64, else_mask: u64 },
    /// Saved mask outside the loop; lanes that `break` out; lanes that `continue`d this pass.
    Loop { outer: u64, broken: u64, cont: u64 },
}

struct Wave<'a> {
    prog: &'a Program,
    r: Vec<V4>,
    x: Vec<Vec<V4>>,
    tid: [[u32; LANES]; 3],
    gtid: [[u32; LANES]; 3],
    gid: [u32; 3],
    flat: [u32; LANES],
    /// Lanes alive in this wave (threads beyond the dispatch are never active).
    live: u64,
    /// Lanes that executed `ret`.
    done: u64,
    tgsm: Vec<Vec<u32>>,
}

#[inline]
fn lanes(mask: u64) -> impl Iterator<Item = usize> {
    let mut mk = mask;
    std::iter::from_fn(move || {
        if mk == 0 {
            return None;
        }
        let i = mk.trailing_zeros() as usize;
        mk &= mk - 1;
        Some(i)
    })
}

impl Wave<'_> {
    fn index(&self, bind: &Bindings, ix: &Index, lane: usize) -> u32 {
        match ix {
            Index::Imm(i) => *i,
            Index::Rel(o, base) => {
                let v = self.read_lane(bind, o, lane);
                base.wrapping_add(v[0])
            }
        }
    }

    /// One lane of a source operand (used for relative addressing).
    fn read_lane(&self, bind: &Bindings, o: &Operand, lane: usize) -> [u32; 4] {
        let raw: [u32; 4] = match o.ty {
            operand::TEMP => {
                let reg = o.index.first().map_or(0, |i| self.index(bind, i, lane)) as usize;
                self.r.get(reg).map_or([0; 4], |r| [r[0][lane], r[1][lane], r[2][lane], r[3][lane]])
            }
            operand::IMM32 => o.imm,
            operand::CBUFFER => {
                let slot = o.index.first().map_or(0, |i| self.index(bind, i, lane));
                let el = o.index.last().map_or(0, |i| self.index(bind, i, lane)) as usize * 4;
                bind.cb.get(&slot).map_or([0; 4], |c| [c.get(el).copied().unwrap_or(0), c.get(el + 1).copied().unwrap_or(0), c.get(el + 2).copied().unwrap_or(0), c.get(el + 3).copied().unwrap_or(0)])
            }
            _ => [0; 4],
        };
        if o.comps == 1 && o.ty != operand::IMM32 {
            return [raw[o.swizzle[0] as usize]; 4];
        }
        [raw[o.swizzle[0] as usize], raw[o.swizzle[1] as usize], raw[o.swizzle[2] as usize], raw[o.swizzle[3] as usize]]
    }

    /// A source operand across all lanes (swizzled; float modifiers applied).
    fn read(&self, bind: &Bindings, o: &Operand, mask: u64, out: &mut V4) {
        let simple_index = o.index.iter().all(|i| matches!(i, Index::Imm(_)));
        match o.ty {
            operand::TEMP if simple_index => {
                let reg = match o.index.first() {
                    Some(Index::Imm(i)) => *i as usize,
                    _ => 0,
                };
                if let Some(r) = self.r.get(reg) {
                    for c in 0..4 {
                        out[c] = r[o.swizzle[c] as usize];
                    }
                    if o.comps == 1 {
                        let s = r[o.swizzle[0] as usize];
                        for c in out.iter_mut() {
                            *c = s;
                        }
                    }
                } else {
                    *out = [[0; LANES]; 4];
                }
            }
            operand::IMM32 => {
                for (dst, v) in out.iter_mut().zip(o.imm) {
                    *dst = [v; LANES];
                }
            }
            operand::CBUFFER if simple_index => {
                let slot = match o.index.first() {
                    Some(Index::Imm(i)) => *i,
                    _ => 0,
                };
                let el = match o.index.last() {
                    Some(Index::Imm(i)) => *i as usize * 4,
                    _ => 0,
                };
                let raw = bind.cb.get(&slot).map_or([0; 4], |c| [c.get(el).copied().unwrap_or(0), c.get(el + 1).copied().unwrap_or(0), c.get(el + 2).copied().unwrap_or(0), c.get(el + 3).copied().unwrap_or(0)]);
                let sw = if o.comps == 1 { [o.swizzle[0]; 4] } else { o.swizzle };
                for c in 0..4 {
                    out[c] = [raw[sw[c] as usize]; LANES];
                }
            }
            operand::THREAD_ID | operand::THREAD_ID_IN_GROUP | operand::THREAD_GROUP_ID | operand::THREAD_ID_IN_GROUP_FLAT => {
                let src: [[u32; LANES]; 4] = match o.ty {
                    operand::THREAD_ID => [self.tid[0], self.tid[1], self.tid[2], [0; LANES]],
                    operand::THREAD_ID_IN_GROUP => [self.gtid[0], self.gtid[1], self.gtid[2], [0; LANES]],
                    operand::THREAD_GROUP_ID => [[self.gid[0]; LANES], [self.gid[1]; LANES], [self.gid[2]; LANES], [0; LANES]],
                    _ => [self.flat; 4],
                };
                let sw = if o.comps == 1 { [o.swizzle[0]; 4] } else { o.swizzle };
                for c in 0..4 {
                    out[c] = src[sw[c] as usize];
                }
            }
            _ => {
                // Relative indexing / indexable temps / icb: lane by lane.
                for l in lanes(mask) {
                    let v = self.read_lane_full(bind, o, l);
                    for c in 0..4 {
                        out[c][l] = v[c];
                    }
                }
            }
        }
        if o.abs || o.neg {
            for c in out.iter_mut() {
                for x in c.iter_mut() {
                    let mut v = f(*x);
                    if o.abs {
                        v = v.abs();
                    }
                    if o.neg {
                        v = -v;
                    }
                    *x = b(v);
                }
            }
        }
    }

    fn read_lane_full(&self, bind: &Bindings, o: &Operand, lane: usize) -> [u32; 4] {
        let raw: [u32; 4] = match o.ty {
            operand::TEMP | operand::IMM32 | operand::CBUFFER => {
                let mut o2 = o.clone();
                o2.swizzle = [0, 1, 2, 3];
                o2.comps = 4;
                self.read_lane(bind, &o2, lane)
            }
            operand::INDEXABLE_TEMP => {
                let reg = o.index.first().map_or(0, |i| self.index(bind, i, lane)) as usize;
                let el = o.index.get(1).map_or(0, |i| self.index(bind, i, lane)) as usize;
                self.x.get(reg).and_then(|v| v.get(el)).map_or([0; 4], |x| [x[0][lane], x[1][lane], x[2][lane], x[3][lane]])
            }
            operand::ICB => {
                let el = o.index.last().map_or(0, |i| self.index(bind, i, lane)) as usize * 4;
                let icb = &self.prog.shader.icb;
                [icb.get(el).copied().unwrap_or(0), icb.get(el + 1).copied().unwrap_or(0), icb.get(el + 2).copied().unwrap_or(0), icb.get(el + 3).copied().unwrap_or(0)]
            }
            _ => [0; 4],
        };
        if o.comps == 1 && o.ty != operand::IMM32 {
            return [raw[o.swizzle[0] as usize]; 4];
        }
        [raw[o.swizzle[0] as usize], raw[o.swizzle[1] as usize], raw[o.swizzle[2] as usize], raw[o.swizzle[3] as usize]]
    }

    /// Integer source (negate/abs as two's complement).
    fn read_i(&self, bind: &Bindings, o: &Operand, mask: u64, out: &mut V4) {
        if !o.neg && !o.abs {
            self.read(bind, o, mask, out);
            return;
        }
        let mut o2 = o.clone();
        o2.neg = false;
        o2.abs = false;
        self.read(bind, &o2, mask, out);
        for c in out.iter_mut() {
            for x in c.iter_mut() {
                let mut v = *x as i32;
                if o.abs {
                    v = v.wrapping_abs();
                }
                if o.neg {
                    v = v.wrapping_neg();
                }
                *x = v as u32;
            }
        }
    }

    fn write(&mut self, bind: &Bindings, o: &Operand, v: &V4, mask: u64, sat: bool) {
        match o.ty {
            operand::TEMP => {
                let reg = match o.index.first() {
                    Some(Index::Imm(i)) => *i as usize,
                    _ => 0,
                };
                if self.r.len() <= reg {
                    self.r.resize(reg + 1, [[0; LANES]; 4]);
                }
                let full = mask == u64::MAX;
                for (c, (dst, src)) in self.r[reg].iter_mut().zip(v).enumerate() {
                    if o.mask & (1 << c) == 0 {
                        continue;
                    }
                    if full && !sat {
                        *dst = *src;
                    } else {
                        for l in lanes(mask) {
                            dst[l] = if sat { b(f(src[l]).clamp(0.0, 1.0)) } else { src[l] };
                        }
                    }
                }
            }
            operand::INDEXABLE_TEMP => {
                for l in lanes(mask) {
                    let reg = o.index.first().map_or(0, |i| self.index(bind, i, l)) as usize;
                    let el = o.index.get(1).map_or(0, |i| self.index(bind, i, l)) as usize;
                    if let Some(slot) = self.x.get_mut(reg).and_then(|x| x.get_mut(el)) {
                        for c in 0..4 {
                            if o.mask & (1 << c) != 0 {
                                slot[c][l] = if sat { b(f(v[c][l]).clamp(0.0, 1.0)) } else { v[c][l] };
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn slot(&self, o: &Operand) -> u32 {
        match o.index.first() {
            Some(Index::Imm(i)) => *i,
            _ => 0,
        }
    }
}

/// Dispatch statistics.
#[derive(Debug, Default, Clone, Copy)]
pub struct Stats {
    pub threads: usize,
    pub instructions: u64,
}

/// Runs `groups` thread groups (1-D in x is what Niagara dispatches). `threads` (if set)
/// limits the live threads (lanes past it in the last group stay inactive, as they would early
/// out on the GPU).
pub fn dispatch(prog: &Program, bind: &mut Bindings, groups: [u32; 3]) -> Result<Stats> {
    dispatch_x(prog, bind, groups, 0..groups[0])
}

/// [`dispatch`] of the X groups `xs` only (group and thread ids stay those of the full
/// dispatch), so one dispatch can be split over threads.
pub fn dispatch_x(prog: &Program, bind: &mut Bindings, groups: [u32; 3], xs: std::ops::Range<u32>) -> Result<Stats> {
    let tg = prog.shader.thread_group;
    let per = (tg[0] * tg[1] * tg[2]) as usize;
    if per > LANES {
        bail!("thread group of {per} exceeds the {LANES}-lane wave");
    }
    let temps = prog.shader.temps as usize;
    let mut stats = Stats::default();
    let live = if per == LANES { u64::MAX } else { (1u64 << per) - 1 };
    let mut r = vec![[[0u32; LANES]; 4]; temps];
    for gz in 0..groups[2] {
        for gy in 0..groups[1] {
            for gx in xs.clone() {
                for reg in r.iter_mut() {
                    *reg = [[0; LANES]; 4];
                }
                let mut w = Wave {
                    prog,
                    r: std::mem::take(&mut r),
                    x: prog.shader.indexable.iter().fold(vec![], |mut v, (reg, size, _)| {
                        if v.len() <= *reg as usize {
                            v.resize(*reg as usize + 1, vec![]);
                        }
                        v[*reg as usize] = vec![[[0u32; LANES]; 4]; *size as usize];
                        v
                    }),
                    tid: [[0; LANES]; 3],
                    gtid: [[0; LANES]; 3],
                    gid: [gx, gy, gz],
                    flat: [0; LANES],
                    live,
                    done: 0,
                    tgsm: prog.tgsm.iter().map(|(_, n)| vec![0u32; *n]).collect(),
                };
                for k in 0..per {
                    let k32 = k as u32;
                    let gt = [k32 % tg[0], (k32 / tg[0]) % tg[1], k32 / (tg[0] * tg[1])];
                    for (g, v) in w.gtid.iter_mut().zip(gt) {
                        g[k] = v;
                    }
                    w.tid[0][k] = gx * tg[0] + gt[0];
                    w.tid[1][k] = gy * tg[1] + gt[1];
                    w.tid[2][k] = gz * tg[2] + gt[2];
                    w.flat[k] = k32;
                }
                stats.threads += per;
                stats.instructions += run_wave(&mut w, bind)?;
                r = w.r;
            }
        }
    }
    Ok(stats)
}

fn cond_mask(v: &[u32; LANES], nz: bool, mask: u64) -> u64 {
    let mut out = 0u64;
    for l in lanes(mask) {
        if (v[l] != 0) == nz {
            out |= 1 << l;
        }
    }
    out
}

fn tex_sample(tex: &Tex, uvw: [f32; 3]) -> [f32; 4] {
    if tex.texels.is_empty() || tex.w == 0 || tex.h == 0 {
        return [0.0; 4];
    }
    let d = tex.d.max(1);
    let coord = |u: f32, n: u32, wrap: bool| -> (usize, usize, f32) {
        let x = u * n as f32 - 0.5;
        if wrap {
            let i0 = (x.floor() as i64).rem_euclid(n as i64) as usize;
            (i0, (i0 + 1) % n as usize, x - x.floor())
        } else {
            let x = x.clamp(0.0, (n - 1) as f32);
            let i0 = x.floor() as usize;
            (i0, (i0 + 1).min(n as usize - 1), x - i0 as f32)
        }
    };
    let (x0, x1, fx) = coord(uvw[0], tex.w, tex.wrap[0]);
    let (y0, y1, fy) = coord(uvw[1], tex.h, tex.wrap[1]);
    let (z0, z1, fz) = if d > 1 { coord(uvw[2], d, tex.wrap[2]) } else { (0, 0, 0.0) };
    let at = |x: usize, y: usize, z: usize| tex.texels.get((z * tex.h as usize + y) * tex.w as usize + x).copied().unwrap_or([0.0; 4]);
    let lerp = |a: [f32; 4], b: [f32; 4], t: f32| [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t, a[3] + (b[3] - a[3]) * t];
    let plane = |z: usize| lerp(lerp(at(x0, y0, z), at(x1, y0, z), fx), lerp(at(x0, y1, z), at(x1, y1, z), fx), fy);
    lerp(plane(z0), plane(z1), fz)
}

fn run_wave(w: &mut Wave, bind: &mut Bindings) -> Result<u64> {
    let instrs = &w.prog.shader.instrs;
    let mut stack: Vec<Frame> = vec![];
    let mut mask = w.live;
    let mut pc = 0usize;
    let mut count = 0u64;
    let mut a: Box<V4> = Box::new([[0; LANES]; 4]);
    let mut c2: Box<V4> = Box::new([[0; LANES]; 4]);
    let mut d: Box<V4> = Box::new([[0; LANES]; 4]);
    let mut e: Box<V4> = Box::new([[0; LANES]; 4]);
    let mut out: Box<V4> = Box::new([[0; LANES]; 4]);
    // Dev: `OPENHL_DXVM_TRACE=1` prints lane 0's destination register after each instruction
    // of the first wave (shader debugging; off by default, costs one env lookup per wave).
    static TRACE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let trace = *TRACE.get_or_init(|| std::env::var("OPENHL_DXVM_TRACE").is_ok_and(|v| v == "1")) && w.gid == [0, 0, 0];
    while pc < instrs.len() {
        if trace && pc > 0 {
            let prev = &instrs[pc - 1];
            if let Some(d0) = prev.ops.first().filter(|o| o.ty == 0)
                && let Some(Index::Imm(r)) = d0.index.first()
            {
                let v = w.r[*r as usize];
                eprintln!("trace pc {} op {} r{} = [{:e}, {:e}, {:e}, {:e}] lane0 active={}", pc - 1, prev.op, r, f32::from_bits(v[0][0]), f32::from_bits(v[1][0]), f32::from_bits(v[2][0]), f32::from_bits(v[3][0]), (mask & !w.done) & 1);
            }
        }
        let ins = &instrs[pc];
        count += 1;
        if count > 2_000_000 {
            bail!("runaway shader (pc {pc})");
        }
        let o = &ins.ops;
        let sat = ins.saturate;
        let active = mask & !w.done;
        // Control flow first (it manages masks even when no lane is active).
        match ins.op {
            op::IF => {
                w.read(bind, &o[0], active, &mut a);
                let t = cond_mask(&a[0], ins.nz, active);
                stack.push(Frame::If { outer: mask, else_mask: active & !t });
                mask = t;
                if t == 0 {
                    // Skip to else (or endif).
                    pc = w.prog.jump[pc];
                    continue;
                }
                pc += 1;
                continue;
            }
            op::ELSE => {
                if let Some(Frame::If { else_mask, .. }) = stack.last().copied() {
                    mask = else_mask;
                    if else_mask & !w.done == 0 {
                        pc = w.prog.jump[pc];
                        continue;
                    }
                }
                pc += 1;
                continue;
            }
            op::ENDIF => {
                if let Some(Frame::If { outer, .. }) = stack.pop() {
                    mask = outer;
                }
                pc += 1;
                continue;
            }
            op::LOOP => {
                stack.push(Frame::Loop { outer: mask, broken: 0, cont: 0 });
                pc += 1;
                continue;
            }
            op::ENDLOOP => {
                let Some(Frame::Loop { outer, broken, cont }) = stack.last().copied() else { bail!("endloop without loop") };
                let again = (mask | cont) & !broken & !w.done;
                if again != 0 {
                    mask = again;
                    if let Some(Frame::Loop { cont, .. }) = stack.last_mut() {
                        *cont = 0;
                    }
                    pc = w.prog.jump[pc] + 1;
                } else {
                    stack.pop();
                    mask = outer;
                    pc += 1;
                }
                continue;
            }
            op::BREAK | op::BREAKC | op::CONTINUE | op::CONTINUEC => {
                let hit = if matches!(ins.op, op::BREAKC | op::CONTINUEC) {
                    w.read(bind, &o[0], active, &mut a);
                    cond_mask(&a[0], ins.nz, active)
                } else {
                    active
                };
                let is_break = matches!(ins.op, op::BREAK | op::BREAKC);
                // Lanes leaving: remove from every frame's mask up to the innermost loop.
                for fr in stack.iter_mut().rev() {
                    match fr {
                        Frame::If { outer, else_mask } => {
                            *outer &= !hit;
                            *else_mask &= !hit;
                        }
                        Frame::Loop { broken, cont, .. } => {
                            if is_break {
                                *broken |= hit;
                            } else {
                                *cont |= hit;
                            }
                            break;
                        }
                    }
                }
                mask &= !hit;
                pc += 1;
                continue;
            }
            op::RET => {
                w.done |= active;
                if w.done & w.live == w.live {
                    break;
                }
                mask &= !active;
                pc += 1;
                continue;
            }
            op::SYNC | op::NOP | op::DISCARD => {
                pc += 1;
                continue;
            }
            _ => {}
        }
        if active == 0 {
            pc += 1;
            continue;
        }
        let mk = active;
        macro_rules! bin {
            ($read:ident, $body:expr) => {{
                w.$read(bind, &o[1], mk, &mut a);
                w.$read(bind, &o[2], mk, &mut c2);
                for k in 0..4 {
                    for l in 0..LANES {
                        out[k][l] = $body(a[k][l], c2[k][l]);
                    }
                }
                w.write(bind, &o[0], &out, mk, sat);
            }};
        }
        macro_rules! un {
            ($read:ident, $body:expr) => {{
                w.$read(bind, &o[1], mk, &mut a);
                for k in 0..4 {
                    for l in 0..LANES {
                        out[k][l] = $body(a[k][l]);
                    }
                }
                w.write(bind, &o[0], &out, mk, sat);
            }};
        }
        match ins.op {
            op::ADD => bin!(read, |x: u32, y: u32| b(f(x) + f(y))),
            op::MUL => bin!(read, |x: u32, y: u32| b(f(x) * f(y))),
            op::DIV => bin!(read, |x: u32, y: u32| b(f(x) / f(y))),
            op::MIN => bin!(read, |x: u32, y: u32| b(f(x).min(f(y)))),
            op::MAX => bin!(read, |x: u32, y: u32| b(f(x).max(f(y)))),
            op::EQ => bin!(read, |x: u32, y: u32| m(f(x) == f(y))),
            op::NE => bin!(read, |x: u32, y: u32| m(f(x) != f(y))),
            op::LT => bin!(read, |x: u32, y: u32| m(f(x) < f(y))),
            op::GE => bin!(read, |x: u32, y: u32| m(f(x) >= f(y))),
            op::IADD => bin!(read_i, |x: u32, y: u32| x.wrapping_add(y)),
            op::IMAX => bin!(read_i, |x: u32, y: u32| (x as i32).max(y as i32) as u32),
            op::IMIN => bin!(read_i, |x: u32, y: u32| (x as i32).min(y as i32) as u32),
            op::UMAX => bin!(read_i, |x: u32, y: u32| x.max(y)),
            op::UMIN => bin!(read_i, |x: u32, y: u32| x.min(y)),
            op::IEQ => bin!(read_i, |x: u32, y: u32| m(x == y)),
            op::INE => bin!(read_i, |x: u32, y: u32| m(x != y)),
            op::IGE => bin!(read_i, |x: u32, y: u32| m(x as i32 >= y as i32)),
            op::ILT => bin!(read_i, |x: u32, y: u32| m((x as i32) < y as i32)),
            op::UGE => bin!(read_i, |x: u32, y: u32| m(x >= y)),
            op::ULT => bin!(read_i, |x: u32, y: u32| m(x < y)),
            op::AND => bin!(read_i, |x: u32, y: u32| x & y),
            op::OR => bin!(read_i, |x: u32, y: u32| x | y),
            op::XOR => bin!(read_i, |x: u32, y: u32| x ^ y),
            op::ISHL => bin!(read_i, |x: u32, y: u32| x.wrapping_shl(y & 31)),
            op::ISHR => bin!(read_i, |x: u32, y: u32| ((x as i32) >> (y & 31)) as u32),
            op::USHR => bin!(read_i, |x: u32, y: u32| x >> (y & 31)),
            op::MOV => {
                w.read(bind, &o[1], mk, &mut a);
                w.write(bind, &o[0], &a, mk, sat);
            }
            op::FRC => un!(read, |x: u32| b(f(x) - f(x).floor())),
            op::EXP => un!(read, |x: u32| b(f(x).exp2())),
            op::LOG => un!(read, |x: u32| b(f(x).log2())),
            op::RSQ => un!(read, |x: u32| b(1.0 / f(x).sqrt())),
            op::SQRT => un!(read, |x: u32| b(f(x).sqrt())),
            op::RCP => un!(read, |x: u32| b(1.0 / f(x))),
            op::ROUND_NE => un!(read, |x: u32| b(f(x).round_ties_even())),
            op::ROUND_NI => un!(read, |x: u32| b(f(x).floor())),
            op::ROUND_PI => un!(read, |x: u32| b(f(x).ceil())),
            op::ROUND_Z => un!(read, |x: u32| b(f(x).trunc())),
            op::FTOI => un!(read, |x: u32| (f(x) as i32) as u32),
            op::FTOU => un!(read, |x: u32| f(x) as u32),
            op::ITOF => un!(read_i, |x: u32| b(x as i32 as f32)),
            op::UTOF => un!(read_i, |x: u32| b(x as f32)),
            op::NOT => un!(read_i, |x: u32| !x),
            op::INEG => un!(read_i, |x: u32| (x as i32).wrapping_neg() as u32),
            op::F32TOF16 => un!(read, |x: u32| f32_to_f16(f(x)) as u32),
            op::F16TOF32 => un!(read_i, |x: u32| b(f16_to_f32(x as u16))),
            op::COUNTBITS => un!(read_i, |x: u32| x.count_ones()),
            op::FIRSTBIT_HI => un!(read_i, |x: u32| if x == 0 { u32::MAX } else { x.leading_zeros() }),
            op::FIRSTBIT_LO => un!(read_i, |x: u32| if x == 0 { u32::MAX } else { x.trailing_zeros() }),
            op::FIRSTBIT_SHI => un!(read_i, |x: u32| {
                let v = if (x as i32) < 0 { !x } else { x };
                if v == 0 { u32::MAX } else { v.leading_zeros() }
            }),
            op::BFREV => un!(read_i, |x: u32| x.reverse_bits()),
            op::MAD | op::IMAD | op::UMAD => {
                let float = ins.op == op::MAD;
                if float {
                    w.read(bind, &o[1], mk, &mut a);
                    w.read(bind, &o[2], mk, &mut c2);
                    w.read(bind, &o[3], mk, &mut d);
                } else {
                    w.read_i(bind, &o[1], mk, &mut a);
                    w.read_i(bind, &o[2], mk, &mut c2);
                    w.read_i(bind, &o[3], mk, &mut d);
                }
                for k in 0..4 {
                    for l in 0..LANES {
                        out[k][l] = if float { b(f(a[k][l]) * f(c2[k][l]) + f(d[k][l])) } else { a[k][l].wrapping_mul(c2[k][l]).wrapping_add(d[k][l]) };
                    }
                }
                w.write(bind, &o[0], &out, mk, sat);
            }
            op::DP2 | op::DP3 | op::DP4 => {
                w.read(bind, &o[1], mk, &mut a);
                w.read(bind, &o[2], mk, &mut c2);
                let n = match ins.op {
                    op::DP2 => 2,
                    op::DP3 => 3,
                    _ => 4,
                };
                for l in 0..LANES {
                    let mut s = 0f32;
                    for k in 0..n {
                        s += f(a[k][l]) * f(c2[k][l]);
                    }
                    for k in 0..4 {
                        out[k][l] = b(s);
                    }
                }
                w.write(bind, &o[0], &out, mk, sat);
            }
            op::MOVC => {
                w.read(bind, &o[1], mk, &mut a);
                w.read(bind, &o[2], mk, &mut c2);
                w.read(bind, &o[3], mk, &mut d);
                for k in 0..4 {
                    for l in 0..LANES {
                        out[k][l] = if a[k][l] != 0 { c2[k][l] } else { d[k][l] };
                    }
                }
                w.write(bind, &o[0], &out, mk, sat);
            }
            op::SINCOS => {
                w.read(bind, &o[2], mk, &mut a);
                if o[0].ty != operand::NULL {
                    for k in 0..4 {
                        for l in 0..LANES {
                            out[k][l] = b(f(a[k][l]).sin());
                        }
                    }
                    w.write(bind, &o[0], &out, mk, sat);
                }
                if o[1].ty != operand::NULL {
                    for k in 0..4 {
                        for l in 0..LANES {
                            out[k][l] = b(f(a[k][l]).cos());
                        }
                    }
                    w.write(bind, &o[1], &out, mk, sat);
                }
            }
            op::IMUL | op::UMUL | op::UDIV | op::UADDC | op::USUBB => {
                w.read_i(bind, &o[2], mk, &mut a);
                w.read_i(bind, &o[3], mk, &mut c2);
                for k in 0..4 {
                    for l in 0..LANES {
                        let (x, y) = (a[k][l], c2[k][l]);
                        let (hi, lo) = match ins.op {
                            op::IMUL => {
                                let p = (x as i32 as i64 * y as i32 as i64) as u64;
                                ((p >> 32) as u32, p as u32)
                            }
                            op::UMUL => {
                                let p = x as u64 * y as u64;
                                ((p >> 32) as u32, p as u32)
                            }
                            op::UDIV => (x.checked_div(y).unwrap_or(u32::MAX), x.checked_rem(y).unwrap_or(u32::MAX)),
                            op::UADDC => (x.wrapping_add(y), x.overflowing_add(y).1 as u32),
                            _ => (x.wrapping_sub(y), x.overflowing_sub(y).1 as u32),
                        };
                        out[k][l] = hi;
                        e[k][l] = lo;
                    }
                }
                if o[0].ty != operand::NULL {
                    w.write(bind, &o[0], &out, mk, false);
                }
                if o[1].ty != operand::NULL {
                    w.write(bind, &o[1], &e, mk, false);
                }
            }
            op::UBFE | op::IBFE => {
                w.read_i(bind, &o[1], mk, &mut a);
                w.read_i(bind, &o[2], mk, &mut c2);
                w.read_i(bind, &o[3], mk, &mut d);
                for k in 0..4 {
                    for l in 0..LANES {
                        let (wd, of, v) = (a[k][l] & 31, c2[k][l] & 31, d[k][l]);
                        out[k][l] = if wd == 0 {
                            0
                        } else if wd + of < 32 {
                            if ins.op == op::UBFE { (v << (32 - wd - of)) >> (32 - wd) } else { (((v << (32 - wd - of)) as i32) >> (32 - wd)) as u32 }
                        } else if ins.op == op::UBFE {
                            v >> of
                        } else {
                            ((v as i32) >> of) as u32
                        };
                    }
                }
                w.write(bind, &o[0], &out, mk, false);
            }
            op::BFI => {
                w.read_i(bind, &o[1], mk, &mut a);
                w.read_i(bind, &o[2], mk, &mut c2);
                w.read_i(bind, &o[3], mk, &mut d);
                w.read_i(bind, &o[4], mk, &mut e);
                for k in 0..4 {
                    for l in 0..LANES {
                        let (wd, of) = (a[k][l] & 31, c2[k][l] & 31);
                        let mask = (((1u64 << wd) - 1) as u32) << of;
                        out[k][l] = ((d[k][l] << of) & mask) | (e[k][l] & !mask);
                    }
                }
                w.write(bind, &o[0], &out, mk, false);
            }
            op::SWAPC => {
                w.read(bind, &o[2], mk, &mut a);
                w.read(bind, &o[3], mk, &mut c2);
                w.read(bind, &o[4], mk, &mut d);
                for k in 0..4 {
                    for l in 0..LANES {
                        let s = a[k][l] != 0;
                        out[k][l] = if s { d[k][l] } else { c2[k][l] };
                        e[k][l] = if s { c2[k][l] } else { d[k][l] };
                    }
                }
                w.write(bind, &o[0], &out, mk, false);
                w.write(bind, &o[1], &e, mk, false);
            }
            // ---- memory (lane by lane)
            op::LD | op::LD_UAV_TYPED => {
                w.read_i(bind, &o[1], mk, &mut a);
                let res = &o[2];
                let slot = w.slot(res);
                let buf = if ins.op == op::LD { bind.srv.get(&slot) } else { bind.uav.get(&slot) };
                let comps = buf.map_or(1, |bf| bf.comps.clamp(1, 4) as usize);
                for l in lanes(mk) {
                    // Out-of-range loads read 0 (D3D); missing channels the format's defaults.
                    let mut raw = [0, 0, 0, b(1.0)];
                    let at = a[0][l] as usize * comps;
                    for (k, r) in raw.iter_mut().enumerate().take(comps) {
                        *r = buf.and_then(|bf| bf.data.get(at + k)).copied().unwrap_or(0);
                    }
                    for k in 0..4 {
                        out[k][l] = raw[res.swizzle[k] as usize];
                    }
                }
                w.write(bind, &o[0], &out, mk, false);
            }
            op::STORE_UAV_TYPED => {
                let slot = w.slot(&o[0]);
                w.read_i(bind, &o[1], mk, &mut a);
                w.read(bind, &o[2], mk, &mut c2);
                if let Some(bf) = bind.uav.get_mut(&slot) {
                    let data = std::sync::Arc::make_mut(&mut bf.data);
                    for l in lanes(mk) {
                        let i = a[0][l] as usize;
                        if i < data.len() {
                            data[i] = c2[0][l];
                        }
                    }
                }
            }
            op::LD_RAW | op::LD_STRUCTURED => {
                let res = if ins.op == op::LD_RAW { &o[2] } else { &o[3] };
                w.read_i(bind, &o[1], mk, &mut a);
                if ins.op == op::LD_STRUCTURED {
                    w.read_i(bind, &o[2], mk, &mut c2);
                }
                let slot = w.slot(res);
                let stride = if res.ty == operand::TGSM { w.prog.tgsm.get(slot as usize).map_or(4, |x| x.0) as usize / 4 } else { 1 };
                for l in lanes(mk) {
                    let addr = if ins.op == op::LD_RAW { a[0][l] as usize / 4 } else { a[0][l] as usize * stride.max(1) + c2[0][l] as usize / 4 };
                    let fetch = |k: usize| -> u32 {
                        match res.ty {
                            operand::TGSM => w.tgsm.get(slot as usize).and_then(|g| g.get(addr + k)).copied().unwrap_or(0),
                            operand::UAV => bind.uav.get(&slot).and_then(|g| g.data.get(addr + k)).copied().unwrap_or(0),
                            _ => bind.srv.get(&slot).and_then(|g| g.data.get(addr + k)).copied().unwrap_or(0),
                        }
                    };
                    let raw = [fetch(0), fetch(1), fetch(2), fetch(3)];
                    for k in 0..4 {
                        out[k][l] = raw[res.swizzle[k] as usize];
                    }
                }
                w.write(bind, &o[0], &out, mk, false);
            }
            op::STORE_RAW | op::STORE_STRUCTURED => {
                let dst = &o[0];
                w.read_i(bind, &o[1], mk, &mut a);
                if ins.op == op::STORE_STRUCTURED {
                    w.read_i(bind, &o[2], mk, &mut c2);
                    w.read(bind, &o[3], mk, &mut d);
                } else {
                    w.read(bind, &o[2], mk, &mut d);
                }
                let slot = w.slot(dst);
                let stride = if dst.ty == operand::TGSM { w.prog.tgsm.get(slot as usize).map_or(4, |x| x.0) as usize / 4 } else { 1 };
                for l in lanes(mk) {
                    let addr = if ins.op == op::STORE_RAW { a[0][l] as usize / 4 } else { a[0][l] as usize * stride.max(1) + c2[0][l] as usize / 4 };
                    let mut k = 0;
                    for comp in 0..4 {
                        if dst.mask & (1 << comp) == 0 {
                            continue;
                        }
                        let cell = match dst.ty {
                            operand::TGSM => w.tgsm.get_mut(slot as usize).and_then(|g| g.get_mut(addr + k)),
                            _ => bind.uav.get_mut(&slot).and_then(|g| std::sync::Arc::make_mut(&mut g.data).get_mut(addr + k)),
                        };
                        if let Some(x) = cell {
                            *x = d[comp][l];
                        }
                        k += 1;
                    }
                }
            }
            op::ATOMIC_IADD
            | op::ATOMIC_AND
            | op::ATOMIC_OR
            | op::ATOMIC_XOR
            | op::ATOMIC_IMAX
            | op::ATOMIC_IMIN
            | op::ATOMIC_UMAX
            | op::ATOMIC_UMIN
            | op::IMM_ATOMIC_IADD
            | op::IMM_ATOMIC_AND
            | op::IMM_ATOMIC_OR
            | op::IMM_ATOMIC_XOR
            | op::IMM_ATOMIC_EXCH
            | op::IMM_ATOMIC_IMAX
            | op::IMM_ATOMIC_IMIN
            | op::IMM_ATOMIC_UMAX
            | op::IMM_ATOMIC_UMIN
            | op::IMM_ATOMIC_CMP_EXCH
            | op::ATOMIC_CMP_STORE => {
                let imm = ins.op >= op::IMM_ATOMIC_IADD;
                let cmp = matches!(ins.op, op::IMM_ATOMIC_CMP_EXCH | op::ATOMIC_CMP_STORE);
                let (res, base) = if imm { (&o[1], 2) } else { (&o[0], 1) };
                w.read_i(bind, &o[base], mk, &mut a);
                w.read_i(bind, &o[base + 1], mk, &mut c2);
                if cmp {
                    w.read_i(bind, &o[base + 2], mk, &mut d);
                }
                let slot = w.slot(res);
                let stride = if res.ty == operand::TGSM { w.prog.tgsm.get(slot as usize).map_or(0, |x| x.0) as usize } else { 0 };
                for l in lanes(mk) {
                    // Structured TGSM: address = (index, byte offset); raw: byte address; UAV: element.
                    let addr = match res.ty {
                        operand::TGSM if stride > 0 => (a[0][l] as usize * stride + a[1][l] as usize) / 4,
                        operand::TGSM => a[0][l] as usize / 4,
                        _ => a[0][l] as usize,
                    };
                    let v = c2[0][l];
                    let cell = match res.ty {
                        operand::TGSM => w.tgsm.get_mut(slot as usize).and_then(|g| g.get_mut(addr)),
                        _ => bind.uav.get_mut(&slot).and_then(|g| std::sync::Arc::make_mut(&mut g.data).get_mut(addr)),
                    };
                    let old = match cell {
                        Some(cl) => {
                            let old = *cl;
                            *cl = match ins.op {
                                op::ATOMIC_IADD | op::IMM_ATOMIC_IADD => old.wrapping_add(v),
                                op::ATOMIC_AND | op::IMM_ATOMIC_AND => old & v,
                                op::ATOMIC_OR | op::IMM_ATOMIC_OR => old | v,
                                op::ATOMIC_XOR | op::IMM_ATOMIC_XOR => old ^ v,
                                op::IMM_ATOMIC_EXCH => v,
                                op::ATOMIC_IMAX | op::IMM_ATOMIC_IMAX => (old as i32).max(v as i32) as u32,
                                op::ATOMIC_IMIN | op::IMM_ATOMIC_IMIN => (old as i32).min(v as i32) as u32,
                                op::ATOMIC_UMAX | op::IMM_ATOMIC_UMAX => old.max(v),
                                op::ATOMIC_UMIN | op::IMM_ATOMIC_UMIN => old.min(v),
                                _ => {
                                    if old == v {
                                        d[0][l]
                                    } else {
                                        old
                                    }
                                }
                            };
                            old
                        }
                        None => 0,
                    };
                    for k in 0..4 {
                        out[k][l] = old;
                    }
                }
                if imm && o[0].ty != operand::NULL {
                    w.write(bind, &o[0], &out, mk, false);
                }
            }
            op::BUFINFO => {
                let slot = w.slot(&o[1]);
                let n = match o[1].ty {
                    operand::UAV => bind.uav.get(&slot).map_or(0, |x| x.data.len()),
                    _ => bind.srv.get(&slot).map_or(0, |x| x.data.len()),
                } as u32;
                *out = [[n; LANES]; 4];
                w.write(bind, &o[0], &out, mk, false);
            }
            op::SAMPLE | op::SAMPLE_L | op::SAMPLE_B | op::GATHER4 => {
                w.read(bind, &o[1], mk, &mut a);
                let res = &o[2];
                let slot = w.slot(res);
                let tex = bind.tex.get(&slot);
                for l in lanes(mk) {
                    let v = tex.map_or([0.0; 4], |tx| tex_sample(tx, [f(a[0][l]), f(a[1][l]), f(a[2][l])]));
                    for k in 0..4 {
                        out[k][l] = b(v[res.swizzle[k] as usize]);
                    }
                }
                w.write(bind, &o[0], &out, mk, sat);
            }
            op::RESINFO => {
                let res = &o[2];
                let (tw, th, td) = bind.tex.get(&w.slot(res)).map_or((0, 0, 0), |tx| (tx.w, tx.h, tx.d.max(1)));
                let raw = [b(tw as f32), b(th as f32), b(td as f32), b(1.0)];
                for k in 0..4 {
                    out[k] = [raw[res.swizzle[k] as usize]; LANES];
                }
                w.write(bind, &o[0], &out, mk, false);
            }
            other => bail!("dxvm: opcode {other} not implemented (pc {pc})"),
        }
        pc += 1;
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dxbc::{Instr, Operand};

    fn reg(ty: u32, i: u32, mask: u8, sw: [u8; 4]) -> Operand {
        Operand { ty, comps: 4, mask, swizzle: sw, index: vec![Index::Imm(i)], imm: [0; 4], neg: false, abs: false }
    }
    fn imm(v: u32) -> Operand {
        Operand { ty: operand::IMM32, comps: 1, mask: 1, swizzle: [0; 4], index: vec![], imm: [v; 4], neg: false, abs: false }
    }
    fn tid() -> Operand {
        Operand { ty: operand::THREAD_ID, comps: 4, mask: 0xF, swizzle: [0; 4], index: vec![], imm: [0; 4], neg: false, abs: false }
    }
    fn ins(op: u32, ops: Vec<Operand>, nz: bool) -> Instr {
        Instr { op, ctrl: 0, saturate: false, nz, ops, raw: vec![] }
    }

    /// `u0[i] = i < 10 ? i * 2 : sum(0..3)` — exercises masks through if/else and a loop with
    /// `breakc`, across a partially-masked wave.
    #[test]
    fn masks_if_else_loop() {
        let x = 1u8;
        let r0x = || reg(operand::TEMP, 0, x, [0; 4]);
        let r1x = || reg(operand::TEMP, 1, x, [0; 4]);
        let r2x = || reg(operand::TEMP, 2, x, [0; 4]);
        let instrs = vec![
            ins(op::MOV, vec![r0x(), tid()], false),
            ins(op::ULT, vec![r1x(), r0x(), imm(10)], false),
            ins(op::IF, vec![r1x()], true),
            ins(op::IADD, vec![r2x(), r0x(), r0x()], false),
            ins(op::ELSE, vec![], false),
            ins(op::MOV, vec![r2x(), imm(0)], false),
            ins(op::MOV, vec![r1x(), imm(0)], false),
            ins(op::LOOP, vec![], false),
            ins(op::UGE, vec![reg(operand::TEMP, 3, x, [0; 4]), r1x(), imm(3)], false),
            ins(op::BREAKC, vec![reg(operand::TEMP, 3, x, [0; 4])], true),
            ins(op::IADD, vec![r2x(), r2x(), r1x()], false),
            ins(op::IADD, vec![r1x(), r1x(), imm(1)], false),
            ins(op::ENDLOOP, vec![], false),
            ins(op::ENDIF, vec![], false),
            ins(op::STORE_UAV_TYPED, vec![reg(operand::UAV, 0, 0xF, [0; 4]), tid(), r2x()], false),
            ins(op::RET, vec![], false),
        ];
        let shader = Shader { program_type: 5, instrs, temps: 4, thread_group: [64, 1, 1], ..Default::default() };
        let prog = Program::new(shader).unwrap();
        let mut bind = Bindings::default();
        bind.uav.insert(0, Buf::new(vec![u32::MAX; 128]));
        dispatch(&prog, &mut bind, [2, 1, 1]).unwrap();
        let out = &bind.uav[&0].data;
        for i in 0..128u32 {
            let want = if i < 10 { i * 2 } else { 3 };
            assert_eq!(out[i as usize], want, "lane {i}");
        }
    }
}
