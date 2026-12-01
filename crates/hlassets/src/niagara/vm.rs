//! VectorVM interpreter (UE4.27 `VectorVM.cpp` semantics, reimplemented).
//!
//! Bytecode is the cooked, unoptimised `FNiagaraVMExecutableData::ByteCode`:
//! `op:u8` then operands. Ops with inputs carry one `src-type` byte (bit *i* set = input *i*
//! is a constant), then a `u16` per input (temp register index, or a constant-table byte
//! offset), then a `u16` destination register (`outputdata_*`: the bit covers the value only).
//!
//! The constant table is a run of byte tables an offset walks across (verified against HL's
//! scripts, see docs/design/spell-vfx.md):
//! - particle scripts: `[Global 32 B][System 48 B][Owner 496 B][Emitter 32 B][external store]`,
//!   interpolated spawn adds the previous frame's copy: `[G S O E][ext cur][G S O E prev][ext prev]`;
//! - system scripts: `[Global 32 B][external store]`;
//! - then the script's literals (`ScriptLiterals`) — `enter_stat_scope` operands point there too.
//!
//! Registers are plain lanes (no SIMD): each temp register is `n` `u32`s over the batch.
//! Bools are masks (`-1` true, `0` false) as in UE (`FNiagaraBool::True`).

use anyhow::{Result, bail, ensure};

#[allow(non_camel_case_types)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Op {
    done = 0,
    add,
    sub,
    mul,
    div,
    mad,
    lerp,
    rcp,
    rsq,
    sqrt,
    neg,
    abs,
    exp,
    exp2,
    log,
    log2,
    sin,
    cos,
    tan,
    asin,
    acos,
    atan,
    atan2,
    ceil,
    floor,
    fmod,
    frac,
    trunc,
    clamp,
    min,
    max,
    pow,
    round,
    sign,
    step,
    random,
    noise,
    cmplt,
    cmple,
    cmpgt,
    cmpge,
    cmpeq,
    cmpneq,
    select,
    addi,
    subi,
    muli,
    divi,
    clampi,
    mini,
    maxi,
    absi,
    negi,
    signi,
    randomi,
    cmplti,
    cmplei,
    cmpgti,
    cmpgei,
    cmpeqi,
    cmpneqi,
    bit_and,
    bit_or,
    bit_xor,
    bit_not,
    bit_lshift,
    bit_rshift,
    logic_and,
    logic_or,
    logic_xor,
    logic_not,
    f2i,
    i2f,
    f2b,
    b2f,
    i2b,
    b2i,
    inputdata_float,
    inputdata_int32,
    inputdata_half,
    inputdata_noadvance_float,
    inputdata_noadvance_int32,
    inputdata_noadvance_half,
    outputdata_float,
    outputdata_int32,
    outputdata_half,
    acquireindex,
    external_func_call,
    exec_index,
    noise2D,
    noise3D,
    enter_stat_scope,
    exit_stat_scope,
    update_id,
    acquire_id,
}

pub const NUM_OPS: u8 = Op::acquire_id as u8 + 1;

impl Op {
    pub fn from_u8(b: u8) -> Option<Op> {
        // SAFETY-free: match the discriminant range, then transmute via a table.
        if b < NUM_OPS { Some(OPS[b as usize]) } else { None }
    }

    /// Number of (constant-or-register) inputs of a plain kernel op.
    pub fn arity(self) -> Option<usize> {
        use Op::*;
        Some(match self {
            add | sub | mul | div | atan2 | fmod | min | max | pow | step | cmplt | cmple | cmpgt | cmpge | cmpeq | cmpneq | addi | subi | muli | divi | mini | maxi | cmplti | cmplei | cmpgti | cmpgei | cmpeqi | cmpneqi | bit_and | bit_or | bit_xor | bit_lshift | bit_rshift | logic_and | logic_or | logic_xor => 2,
            mad | lerp | clamp | select | clampi => 3,
            rcp | rsq | sqrt | neg | abs | exp | exp2 | log | log2 | sin | cos | tan | asin | acos | atan | ceil | floor | frac | trunc | round | sign | random | absi | negi | signi | randomi | bit_not | logic_not | f2i | i2f | f2b | b2f | i2b | b2i => 1,
            noise => 3,
            noise2D => 2,
            noise3D => 3,
            _ => return None,
        })
    }
}

const OPS: [Op; NUM_OPS as usize] = {
    let mut t = [Op::done; NUM_OPS as usize];
    let mut i = 0;
    while i < NUM_OPS as usize {
        // Op is repr(u8) with contiguous discriminants 0..NUM_OPS.
        t[i] = unsafe { std::mem::transmute::<u8, Op>(i as u8) };
        i += 1;
    }
    t
};

/// An operand: a temp register or a constant (byte offset into the concatenated tables).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Src {
    Reg(u16),
    Const(u16),
}

/// One decoded instruction.
#[derive(Clone, Debug)]
pub enum Instr {
    /// Plain kernel: inputs → one register.
    Kernel { op: Op, srcs: Vec<Src>, dst: u16 },
    Input { op: Op, dataset: u16, comp: u16, dst: u16 },
    /// `outputdata_*`: write `src` into component `comp` at the row in register `index`.
    Output { op: Op, dataset: u16, index: Src, src: Src, comp: u16 },
    /// `acquireindex`: per instance, if `valid` then a new output row → `dst` (else -1).
    AcquireIndex { dataset: u16, valid: Src, dst: u16 },
    ExecIndex { dst: u16 },
    ExtCall { func: u8, inputs: Vec<Src>, outputs: Vec<u16> },
    EnterStat(u16),
    ExitStat,
    /// `update_id`: frees/keeps persistent IDs (`id_reg` = ID index register, `index_reg` = output row).
    UpdateId { dataset: u16, id_reg: u16, index_reg: u16 },
    /// `acquire_id`: allocates persistent IDs into (`index_dst`, `tag_dst`).
    AcquireId { dataset: u16, index_dst: u16, tag_dst: u16 },
}

struct Dec<'a> {
    b: &'a [u8],
    pos: usize,
}

impl Dec<'_> {
    fn u8(&mut self) -> Result<u8> {
        ensure!(self.pos < self.b.len(), "bytecode overrun at {}", self.pos);
        self.pos += 1;
        Ok(self.b[self.pos - 1])
    }
    fn u16(&mut self) -> Result<u16> {
        ensure!(self.pos + 2 <= self.b.len(), "bytecode overrun at {}", self.pos);
        let v = u16::from_le_bytes([self.b[self.pos], self.b[self.pos + 1]]);
        self.pos += 2;
        Ok(v)
    }
    fn src(&mut self, types: u8, i: usize) -> Result<Src> {
        let v = self.u16()?;
        Ok(if types & (1 << i) != 0 { Src::Const(v) } else { Src::Reg(v) })
    }
}

/// External-function signature lookup for the decoder: (inputs, outputs) of function `i`.
pub type Sig<'a> = &'a dyn Fn(u8) -> Option<(usize, usize)>;

/// Decodes a whole script into instructions (stops at `done`).
pub fn decode(bytecode: &[u8], sig: Sig) -> Result<Vec<Instr>> {
    let mut d = Dec { b: bytecode, pos: 0 };
    let mut out = vec![];
    loop {
        let at = d.pos;
        let b = d.u8()?;
        let Some(op) = Op::from_u8(b) else { bail!("unknown opcode {b} at {at}") };
        use Op::*;
        let ins = match op {
            done => break,
            inputdata_float | inputdata_int32 | inputdata_half | inputdata_noadvance_float | inputdata_noadvance_int32 | inputdata_noadvance_half => {
                let dataset = d.u16()?;
                let comp = d.u16()?;
                let dst = d.u16()?;
                Instr::Input { op, dataset, comp, dst }
            }
            outputdata_float | outputdata_int32 | outputdata_half => {
                // The type bit covers the value only; the row index is always a register.
                let t = d.u8()?;
                let dataset = d.u16()?;
                let index = Src::Reg(d.u16()?);
                let src = d.src(t, 0)?;
                let comp = d.u16()?;
                Instr::Output { op, dataset, index, src, comp }
            }
            acquireindex => {
                let t = d.u8()?;
                let dataset = d.u16()?;
                let valid = d.src(t, 0)?;
                let dst = d.u16()?;
                Instr::AcquireIndex { dataset, valid, dst }
            }
            exec_index => Instr::ExecIndex { dst: d.u16()? },
            external_func_call => {
                let func = d.u8()?;
                let Some((ni, no)) = sig(func) else { bail!("external function {func} has no binding (at {at})") };
                let mut inputs = vec![];
                for _ in 0..ni {
                    let v = d.u16()?;
                    // VVM_EXT_FUNC_INPUT_LOC_BIT: the high bit marks a register (verified: the
                    // flagged inputs are the registers computed just before the call).
                    inputs.push(if v & 0x8000 != 0 { Src::Reg(v & 0x7fff) } else { Src::Const(v) });
                }
                let mut outputs = vec![];
                for _ in 0..no {
                    outputs.push(d.u16()?);
                }
                Instr::ExtCall { func, inputs, outputs }
            }
            enter_stat_scope => Instr::EnterStat(d.u16()?),
            exit_stat_scope => Instr::ExitStat,
            update_id => {
                let dataset = d.u16()?;
                let id_reg = d.u16()?;
                let index_reg = d.u16()?;
                Instr::UpdateId { dataset, id_reg, index_reg }
            }
            acquire_id => {
                let dataset = d.u16()?;
                let index_dst = d.u16()?;
                let tag_dst = d.u16()?;
                Instr::AcquireId { dataset, index_dst, tag_dst }
            }
            _ => {
                let n = op.arity().ok_or_else(|| anyhow::anyhow!("no arity for {op:?}"))?;
                let t = d.u8()?;
                let mut srcs = Vec::with_capacity(n);
                for i in 0..n {
                    srcs.push(d.src(t, i)?);
                }
                let dst = d.u16()?;
                Instr::Kernel { op, srcs, dst }
            }
        };
        out.push(ins);
    }
    ensure!(d.pos == bytecode.len(), "trailing bytes after done: {} of {}", d.pos, bytecode.len());
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// Execution
// ---------------------------------------------------------------------------------------------

/// A data set buffer, column per component (`FNiagaraDataBuffer`).
#[derive(Clone, Debug, Default)]
pub struct DataBuffer {
    pub floats: Vec<Vec<f32>>,
    pub ints: Vec<Vec<i32>>,
    pub count: usize,
}

impl DataBuffer {
    pub fn new(float_components: usize, int_components: usize) -> Self {
        DataBuffer { floats: vec![vec![]; float_components], ints: vec![vec![]; int_components], count: 0 }
    }
    /// Grows every column to hold `n` rows (new rows zeroed).
    pub fn reserve_rows(&mut self, n: usize) {
        for c in &mut self.floats {
            if c.len() < n {
                c.resize(n, 0.0);
            }
        }
        for c in &mut self.ints {
            if c.len() < n {
                c.resize(n, 0);
            }
        }
    }
    pub fn clear(&mut self) {
        self.count = 0;
    }
    /// Copies row `src` of `other` to row `dst` of self (same layout).
    pub fn copy_row_from(&mut self, dst: usize, other: &DataBuffer, src: usize) {
        for (a, b) in self.floats.iter_mut().zip(&other.floats) {
            a[dst] = b[src];
        }
        for (a, b) in self.ints.iter_mut().zip(&other.ints) {
            a[dst] = b[src];
        }
    }
}

/// Persistent particle IDs (`FNiagaraDataSet` ID table + free list).
#[derive(Clone, Debug, Default)]
pub struct IdTable {
    pub free: Vec<i32>,
    pub next: i32,
    /// ID index → current row (-1 = free).
    pub rows: Vec<i32>,
    pub acquire_tag: i32,
}

/// One data set bound to an execution: read rows `[input_start, input_start + n)` of `input`,
/// write rows acquired in `output` (its `count` grows).
pub struct DataSetBinding<'a> {
    pub input: Option<&'a DataBuffer>,
    pub input_start: usize,
    pub output: Option<&'a mut DataBuffer>,
    pub ids: Option<&'a mut IdTable>,
}

/// External functions: `func` = index into the script's `CalledVMExternalFunctions`;
/// `inputs[k]` holds lane values (as raw bits), `outputs[k]` must be filled for all lanes.
pub trait ExternalFns {
    fn call(&mut self, func: usize, n: usize, inputs: &[Vec<u32>], outputs: &mut [Vec<u32>]);
}

/// Tiny xorshift (UE's `FRandomStream` isn't needed bit-for-bit: Niagara's random module
/// outputs are only required to be uniformly distributed).
#[derive(Clone, Debug)]
pub struct Rng(pub u64);

impl Rng {
    pub fn next_u32(&mut self) -> u32 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        (x >> 32) as u32
    }
    /// [0, 1)
    pub fn frac(&mut self) -> f32 {
        (self.next_u32() >> 8) as f32 / (1u32 << 24) as f32
    }
}

/// A decoded, ready-to-run script.
#[derive(Clone, Debug)]
pub struct Program {
    pub instrs: Vec<Instr>,
    pub num_regs: usize,
}

impl Program {
    pub fn new(bytecode: &[u8], num_regs: usize, sig: Sig) -> Result<Program> {
        let instrs = decode(bytecode, sig)?;
        // Registers referenced must fit (cheap sanity check against a wrong decode).
        let mut max = 0usize;
        let mut see = |r: u16| max = max.max(r as usize + 1);
        for i in &instrs {
            match i {
                Instr::Kernel { srcs, dst, .. } => {
                    srcs.iter().for_each(|s| if let Src::Reg(r) = s { see(*r) });
                    see(*dst);
                }
                Instr::Input { dst, .. } | Instr::ExecIndex { dst } | Instr::AcquireIndex { dst, .. } => see(*dst),
                Instr::Output { index, src, .. } => {
                    if let Src::Reg(r) = index {
                        see(*r)
                    }
                    if let Src::Reg(r) = src {
                        see(*r)
                    }
                }
                Instr::ExtCall { inputs, outputs, .. } => {
                    inputs.iter().for_each(|s| if let Src::Reg(r) = s { see(*r) });
                    outputs.iter().filter(|o| **o != 0xffff).for_each(|o| see(*o));
                }
                Instr::AcquireId { index_dst, tag_dst, .. } => {
                    see(*index_dst);
                    see(*tag_dst)
                }
                Instr::UpdateId { id_reg, index_reg, .. } => {
                    see(*id_reg);
                    see(*index_reg)
                }
                _ => {}
            }
        }
        ensure!(max <= num_regs.max(1) + 1, "script uses {max} registers but declares {num_regs}");
        Ok(Program { instrs, num_regs: num_regs.max(max) })
    }
}

#[inline]
fn f(x: u32) -> f32 {
    f32::from_bits(x)
}
#[inline]
fn b(x: f32) -> u32 {
    x.to_bits()
}
#[inline]
fn mask(c: bool) -> u32 {
    if c { u32::MAX } else { 0 }
}

/// Reusable register file.
#[derive(Default)]
pub struct Scratch {
    regs: Vec<u32>,
    tmp_in: Vec<Vec<u32>>,
    tmp_out: Vec<Vec<u32>>,
}

/// Lanes per kernel chunk (see [`exec`]).
const CHUNK: usize = 64;

/// One plain kernel op over a chunk: `o[k] = op(x[k], y[k], z[k])` for `k < m` (lanes past `m`
/// are scratch). Random ops draw exactly `m` numbers, in lane order.
fn kernel(op: Op, x: &[u32; CHUNK], y: &[u32; CHUNK], z: &[u32; CHUNK], o: &mut [u32; CHUNK], m: usize, rng: &mut Rng) {
    use Op::*;
    macro_rules! l1 {
        (|$a:ident| $e:expr) => {
            for k in 0..CHUNK {
                let $a = x[k];
                o[k] = $e;
            }
        };
    }
    macro_rules! l2 {
        (|$a:ident, $b:ident| $e:expr) => {
            for k in 0..CHUNK {
                let ($a, $b) = (x[k], y[k]);
                o[k] = $e;
            }
        };
    }
    macro_rules! l3 {
        (|$a:ident, $b:ident, $c:ident| $e:expr) => {
            for k in 0..CHUNK {
                let ($a, $b, $c) = (x[k], y[k], z[k]);
                o[k] = $e;
            }
        };
    }
    match op {
        add => l2!(|a, c| b(f(a) + f(c))),
        sub => l2!(|a, c| b(f(a) - f(c))),
        mul => l2!(|a, c| b(f(a) * f(c))),
        div => l2!(|a, c| b(f(a) / f(c))),
        mad => l3!(|a, c, e| b(f(a) * f(c) + f(e))),
        lerp => l3!(|a, c, e| b(f(a) + (f(c) - f(a)) * f(e))),
        rcp => l1!(|a| b(1.0 / f(a))),
        rsq => l1!(|a| b(1.0 / f(a).sqrt())),
        sqrt => l1!(|a| b(f(a).sqrt())),
        neg => l1!(|a| b(-f(a))),
        abs => l1!(|a| b(f(a).abs())),
        exp => l1!(|a| b(f(a).exp())),
        exp2 => l1!(|a| b(f(a).exp2())),
        log => l1!(|a| b(f(a).ln())),
        log2 => l1!(|a| b(f(a).log2())),
        sin => l1!(|a| b(f(a).sin())),
        cos => l1!(|a| b(f(a).cos())),
        tan => l1!(|a| b(f(a).tan())),
        asin => l1!(|a| b(f(a).clamp(-1.0, 1.0).asin())),
        acos => l1!(|a| b(f(a).clamp(-1.0, 1.0).acos())),
        atan => l1!(|a| b(f(a).atan())),
        atan2 => l2!(|a, c| b(f(a).atan2(f(c)))),
        ceil => l1!(|a| b(f(a).ceil())),
        floor => l1!(|a| b(f(a).floor())),
        fmod => l2!(|a, c| b(f(a) % f(c))),
        frac => l1!(|a| b(f(a) - f(a).floor())),
        trunc => l1!(|a| b(f(a).trunc())),
        clamp => l3!(|a, c, e| b(f(a).max(f(c)).min(f(e)))),
        min => l2!(|a, c| b(f(a).min(f(c)))),
        max => l2!(|a, c| b(f(a).max(f(c)))),
        pow => l2!(|a, c| b(f(a).powf(f(c)))),
        round => l1!(|a| b(f(a).round())),
        sign => l1!(|a| b(if f(a) > 0.0 {
            1.0
        } else if f(a) < 0.0 {
            -1.0
        } else {
            0.0
        })),
        step => l2!(|a, c| b(if f(c) >= f(a) { 1.0 } else { 0.0 })),
        random => {
            for k in 0..m {
                o[k] = b(rng.frac() * f(x[k]));
            }
        }
        cmplt => l2!(|a, c| mask(f(a) < f(c))),
        cmple => l2!(|a, c| mask(f(a) <= f(c))),
        cmpgt => l2!(|a, c| mask(f(a) > f(c))),
        cmpge => l2!(|a, c| mask(f(a) >= f(c))),
        cmpeq => l2!(|a, c| mask(f(a) == f(c))),
        cmpneq => l2!(|a, c| mask(f(a) != f(c))),
        select => l3!(|a, c, e| (a & c) | (!a & e)),
        addi => l2!(|a, c| (a as i32).wrapping_add(c as i32) as u32),
        subi => l2!(|a, c| (a as i32).wrapping_sub(c as i32) as u32),
        muli => l2!(|a, c| (a as i32).wrapping_mul(c as i32) as u32),
        divi => l2!(|a, c| if c as i32 == 0 { 0 } else { (a as i32).wrapping_div(c as i32) as u32 }),
        clampi => l3!(|a, c, e| (a as i32).max(c as i32).min(e as i32) as u32),
        mini => l2!(|a, c| (a as i32).min(c as i32) as u32),
        maxi => l2!(|a, c| (a as i32).max(c as i32) as u32),
        absi => l1!(|a| (a as i32).wrapping_abs() as u32),
        negi => l1!(|a| (a as i32).wrapping_neg() as u32),
        signi => l1!(|a| (a as i32).signum() as u32),
        randomi => {
            for k in 0..m {
                let mx = x[k] as i32;
                o[k] = if mx <= 0 { 0 } else { rng.next_u32() % mx as u32 };
            }
        }
        cmplti => l2!(|a, c| mask((a as i32) < c as i32)),
        cmplei => l2!(|a, c| mask((a as i32) <= c as i32)),
        cmpgti => l2!(|a, c| mask((a as i32) > c as i32)),
        cmpgei => l2!(|a, c| mask((a as i32) >= c as i32)),
        cmpeqi => l2!(|a, c| mask(a == c)),
        cmpneqi => l2!(|a, c| mask(a != c)),
        bit_and | logic_and => l2!(|a, c| a & c),
        bit_or | logic_or => l2!(|a, c| a | c),
        bit_xor | logic_xor => l2!(|a, c| a ^ c),
        bit_not | logic_not => l1!(|a| !a),
        bit_lshift => l2!(|a, c| (a as i32).wrapping_shl(c) as u32),
        bit_rshift => l2!(|a, c| (a as i32).wrapping_shr(c) as u32),
        f2i => l1!(|a| (f(a) as i32) as u32),
        i2f => l1!(|a| b(a as i32 as f32)),
        f2b => l1!(|a| mask(f(a) > 0.0)),
        b2f => l1!(|a| b(if a != 0 { 1.0 } else { 0.0 })),
        i2b => l1!(|a| mask(a as i32 > 0)),
        b2i => l1!(|a| u32::from(a != 0)),
        // noise / noise2D / noise3D and anything unknown.
        _ => *o = [0; CHUNK],
    }
}

/// Executes `prog` over `n` instances.
pub fn exec(prog: &Program, consts: &[u8], datasets: &mut [DataSetBinding], ext: &mut dyn ExternalFns, n: usize, rng: &mut Rng, scratch: &mut Scratch) {
    if n == 0 {
        return;
    }
    let nr = prog.num_regs.max(1);
    scratch.regs.clear();
    scratch.regs.resize(nr * n, 0);
    let regs = &mut scratch.regs;
    let cst = |o: u16| -> u32 {
        let o = o as usize;
        if o + 4 <= consts.len() { u32::from_le_bytes([consts[o], consts[o + 1], consts[o + 2], consts[o + 3]]) } else { 0 }
    };
    // Operand fetch for lane i.
    macro_rules! get {
        ($s:expr, $i:expr) => {
            match $s {
                Src::Reg(r) => regs[r as usize * n + $i],
                Src::Const(c) => cst(c),
            }
        };
    }
    for ins in &prog.instrs {
        match ins {
            Instr::Kernel { op, srcs, dst } => {
                let d = *dst as usize * n;
                let s0 = srcs.first().copied().unwrap_or(Src::Const(0));
                let s1 = srcs.get(1).copied().unwrap_or(Src::Const(0));
                let s2 = srcs.get(2).copied().unwrap_or(Src::Const(0));
                // Lanes go in fixed-size chunks: operands are gathered into small arrays (a
                // constant is a broadcast), the op is matched once per chunk and its loop runs
                // over the whole array, which the compiler vectorises.
                let arity = op.arity().unwrap_or(0);
                let mut i0 = 0;
                while i0 < n {
                    let m = (n - i0).min(CHUNK);
                    let (mut x, mut y, mut z) = ([0u32; CHUNK], [0u32; CHUNK], [0u32; CHUNK]);
                    let fetch = |s: Src, out: &mut [u32; CHUNK]| match s {
                        Src::Reg(r) => {
                            let base = r as usize * n + i0;
                            out[..m].copy_from_slice(&regs[base..base + m]);
                        }
                        Src::Const(c) => *out = [cst(c); CHUNK],
                    };
                    fetch(s0, &mut x);
                    if arity >= 2 {
                        fetch(s1, &mut y);
                    }
                    if arity >= 3 {
                        fetch(s2, &mut z);
                    }
                    let mut o = [0u32; CHUNK];
                    kernel(*op, &x, &y, &z, &mut o, m, rng);
                    regs[d + i0..d + i0 + m].copy_from_slice(&o[..m]);
                    i0 += m;
                }
            }
            Instr::Input { op, dataset, comp, dst } => {
                let d = *dst as usize * n;
                let Some(ds) = datasets.get(*dataset as usize) else { continue };
                let Some(input) = ds.input else { continue };
                let noadvance = matches!(op, Op::inputdata_noadvance_float | Op::inputdata_noadvance_int32 | Op::inputdata_noadvance_half);
                let is_int = matches!(op, Op::inputdata_int32 | Op::inputdata_noadvance_int32);
                for i in 0..n {
                    let row = if noadvance { ds.input_start } else { ds.input_start + i };
                    regs[d + i] = if is_int {
                        input.ints.get(*comp as usize).and_then(|c| c.get(row)).copied().unwrap_or(0) as u32
                    } else {
                        input.floats.get(*comp as usize).and_then(|c| c.get(row)).copied().unwrap_or(0.0).to_bits()
                    };
                }
            }
            Instr::Output { op, dataset, index, src, comp } => {
                let Some(ds) = datasets.get_mut(*dataset as usize) else { continue };
                let Some(out) = ds.output.as_deref_mut() else { continue };
                let is_int = matches!(op, Op::outputdata_int32);
                for i in 0..n {
                    let row = get!(*index, i) as i32;
                    if row < 0 {
                        continue;
                    }
                    let v = get!(*src, i);
                    let row = row as usize;
                    if is_int {
                        if let Some(c) = out.ints.get_mut(*comp as usize) {
                            if c.len() <= row {
                                c.resize(row + 1, 0);
                            }
                            c[row] = v as i32;
                        }
                    } else if let Some(c) = out.floats.get_mut(*comp as usize) {
                        if c.len() <= row {
                            c.resize(row + 1, 0.0);
                        }
                        c[row] = f(v);
                    }
                }
            }
            Instr::AcquireIndex { dataset, valid, dst } => {
                let d = *dst as usize * n;
                let Some(ds) = datasets.get_mut(*dataset as usize) else { continue };
                let Some(out) = ds.output.as_deref_mut() else { continue };
                for i in 0..n {
                    let ok = get!(*valid, i) != 0;
                    regs[d + i] = if ok {
                        out.count += 1;
                        (out.count - 1) as u32
                    } else {
                        u32::MAX
                    };
                }
                let c = out.count;
                out.reserve_rows(c);
            }
            Instr::ExecIndex { dst } => {
                let d = *dst as usize * n;
                for i in 0..n {
                    regs[d + i] = i as u32;
                }
            }
            Instr::ExtCall { func, inputs, outputs } => {
                let mut tin = std::mem::take(&mut scratch.tmp_in);
                let mut tout = std::mem::take(&mut scratch.tmp_out);
                tin.resize_with(inputs.len(), Vec::new);
                tout.resize_with(outputs.len(), Vec::new);
                for (k, s) in inputs.iter().enumerate() {
                    tin[k].clear();
                    tin[k].extend((0..n).map(|i| get!(*s, i)));
                }
                for o in tout.iter_mut() {
                    o.clear();
                    o.resize(n, 0);
                }
                ext.call(*func as usize, n, &tin[..inputs.len()], &mut tout[..outputs.len()]);
                for (k, o) in outputs.iter().enumerate() {
                    if *o == 0xffff {
                        continue;
                    }
                    let d = *o as usize * n;
                    regs[d..d + n].copy_from_slice(&tout[k][..n]);
                }
                scratch.tmp_in = tin;
                scratch.tmp_out = tout;
            }
            Instr::EnterStat(_) | Instr::ExitStat => {}
            Instr::AcquireId { dataset, index_dst, tag_dst } => {
                let (di, dt) = (*index_dst as usize * n, *tag_dst as usize * n);
                let Some(ds) = datasets.get_mut(*dataset as usize) else { continue };
                let Some(ids) = ds.ids.as_deref_mut() else {
                    for i in 0..n {
                        regs[di + i] = i as u32;
                        regs[dt + i] = 0;
                    }
                    continue;
                };
                for i in 0..n {
                    let id = ids.free.pop().unwrap_or_else(|| {
                        ids.next += 1;
                        ids.next - 1
                    });
                    regs[di + i] = id as u32;
                    regs[dt + i] = ids.acquire_tag as u32;
                }
            }
            Instr::UpdateId { dataset, id_reg, index_reg } => {
                let (di, dx) = (*id_reg as usize * n, *index_reg as usize * n);
                let Some(ds) = datasets.get_mut(*dataset as usize) else { continue };
                let Some(ids) = ds.ids.as_deref_mut() else { continue };
                for i in 0..n {
                    let id = regs[di + i] as i32;
                    let row = regs[dx + i] as i32;
                    if id < 0 {
                        continue;
                    }
                    let id = id as usize;
                    if ids.rows.len() <= id {
                        ids.rows.resize(id + 1, -1);
                    }
                    if row < 0 {
                        ids.rows[id] = -1;
                        ids.free.push(id as i32);
                    } else {
                        ids.rows[id] = row;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct NoExt;
    impl ExternalFns for NoExt {
        fn call(&mut self, _: usize, _: usize, _: &[Vec<u32>], _: &mut [Vec<u32>]) {}
    }

    /// `out = in + 2`, culling instances whose input is negative (acquireindex on a compare).
    #[test]
    fn add_and_compact() {
        #[rustfmt::skip]
        let code = vec![
            77, 0, 0, 0, 0, 0, 0,          // inputdata_float r0 = ds0[comp 0]
            1, 0b10, 0, 0, 0, 0, 1, 0,     // add r1 = r0 + c[0]
            40, 0b10, 0, 0, 8, 0, 3, 0,    // cmpge r3 = r0 >= c[8] (0.0)
            86, 0, 0, 0, 3, 0, 2, 0,       // acquireindex r2 = ds0, valid r3
            83, 0, 0, 0, 2, 0, 1, 0, 0, 0, // outputdata_float ds0[r2].comp0 = r1
            0,
        ];
        let sig = |_: u8| None;
        let prog = Program::new(&code, 4, &sig).unwrap();
        let mut consts = vec![];
        consts.extend_from_slice(&2.0f32.to_le_bytes());
        consts.extend_from_slice(&u32::MAX.to_le_bytes());
        consts.extend_from_slice(&0.0f32.to_le_bytes());
        let mut input = DataBuffer::new(1, 0);
        input.floats[0] = vec![1.0, -5.0, 3.0];
        input.count = 3;
        let mut out = DataBuffer::new(1, 0);
        {
            let mut ds = [DataSetBinding { input: Some(&input), input_start: 0, output: Some(&mut out), ids: None }];
            exec(&prog, &consts, &mut ds, &mut NoExt, 3, &mut Rng(1), &mut Scratch::default());
        }
        assert_eq!(out.count, 2);
        assert_eq!(&out.floats[0][..2], &[3.0, 5.0]);
    }

    #[test]
    fn decode_stops_at_done_and_rejects_trailing() {
        let sig = |_: u8| None;
        assert!(decode(&[0], &sig).unwrap().is_empty());
        assert!(decode(&[0, 1], &sig).is_err());
        assert!(decode(&[250], &sig).is_err());
    }
}
