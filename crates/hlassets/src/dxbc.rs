//! DXBC (Direct3D shader model 5) containers: the `RDEF` reflection chunk and the `SHEX`/`SHDR`
//! token stream decoded into instructions — used to run HL's GPU Niagara simulation shaders on
//! the CPU (`crate::niagara::gpu`, docs/design/spell-vfx.md). Pure Rust, no D3D.
//!
//! Format reference: Microsoft's public `d3d11tokenizedprogramformat.hpp` and the DXBC
//! container / `D3D11_SHADER_*` reflection layouts (reimplemented).

use anyhow::{Context, Result, bail, ensure};

use crate::reader::Reader;

#[derive(Clone, Debug)]
pub struct CbVar {
    pub name: String,
    pub offset: u32,
    pub size: u32,
    pub elements: u32,
}

#[derive(Clone, Debug)]
pub struct CBuffer {
    pub name: String,
    pub size: u32,
    pub vars: Vec<CbVar>,
}

#[derive(Clone, Debug)]
pub struct Binding {
    pub name: String,
    /// D3D_SHADER_INPUT_TYPE (0 cbuffer, 2 texture, 3 sampler, 4 uav typed, 5 structured,
    /// 6 uav structured, 7 byte address, 8 uav byte address, …).
    pub kind: u32,
    pub dimension: u32,
    pub bind_point: u32,
    pub bind_count: u32,
}

#[derive(Clone, Debug, Default)]
pub struct Rdef {
    pub cbuffers: Vec<CBuffer>,
    pub bindings: Vec<Binding>,
}

impl Rdef {
    pub fn binding(&self, name: &str) -> Option<&Binding> {
        self.bindings.iter().find(|b| b.name == name)
    }
    /// The cbuffer bound at register `slot`.
    pub fn cbuffer_at(&self, slot: u32) -> Option<&CBuffer> {
        let b = self.bindings.iter().find(|b| b.kind == 0 && b.bind_point == slot)?;
        self.cbuffers.iter().find(|c| c.name == b.name)
    }
}

fn cstr(b: &[u8], off: usize) -> String {
    let s = b.get(off..).unwrap_or(&[]);
    let end = s.iter().position(|c| *c == 0).unwrap_or(s.len());
    String::from_utf8_lossy(&s[..end]).into_owned()
}

fn parse_rdef(b: &[u8]) -> Result<Rdef> {
    let mut r = Reader::new(b);
    let cb_count = r.u32()? as usize;
    let cb_off = r.u32()? as usize;
    let bind_count = r.u32()? as usize;
    let bind_off = r.u32()? as usize;
    let mut out = Rdef::default();
    for i in 0..bind_count {
        let mut r = Reader::at(b, bind_off + i * 32);
        let name = cstr(b, r.u32()? as usize);
        let kind = r.u32()?;
        let _ret = r.u32()?;
        let dimension = r.u32()?;
        let _samples = r.u32()?;
        let bind_point = r.u32()?;
        let bind_count = r.u32()?;
        out.bindings.push(Binding { name, kind, dimension, bind_point, bind_count });
    }
    for i in 0..cb_count {
        let mut r = Reader::at(b, cb_off + i * 24);
        let name = cstr(b, r.u32()? as usize);
        let var_count = r.u32()? as usize;
        let var_off = r.u32()? as usize;
        let size = r.u32()?;
        let mut vars = vec![];
        for v in 0..var_count {
            // SM5 (RD11): 40-byte variable descriptors.
            let mut r = Reader::at(b, var_off + v * 40);
            let vname = cstr(b, r.u32()? as usize);
            let offset = r.u32()?;
            let vsize = r.u32()?;
            let _flags = r.u32()?;
            let type_off = r.u32()? as usize;
            let elements = Reader::at(b, type_off + 8).u16().map(|x| x as u32).unwrap_or(0);
            vars.push(CbVar { name: vname, offset, size: vsize, elements });
        }
        out.cbuffers.push(CBuffer { name, size, vars });
    }
    Ok(out)
}

/// D3D10/11 operand types we interpret.
pub mod operand {
    pub const TEMP: u32 = 0;
    pub const INPUT: u32 = 1;
    pub const OUTPUT: u32 = 2;
    pub const INDEXABLE_TEMP: u32 = 3;
    pub const IMM32: u32 = 4;
    pub const SAMPLER: u32 = 6;
    pub const RESOURCE: u32 = 7;
    pub const CBUFFER: u32 = 8;
    pub const ICB: u32 = 9;
    pub const LABEL: u32 = 10;
    pub const NULL: u32 = 13;
    pub const UAV: u32 = 30;
    pub const TGSM: u32 = 31;
    pub const THREAD_ID: u32 = 32;
    pub const THREAD_GROUP_ID: u32 = 33;
    pub const THREAD_ID_IN_GROUP: u32 = 34;
    pub const THREAD_ID_IN_GROUP_FLAT: u32 = 36;
}

#[derive(Clone, Debug, PartialEq)]
pub enum Index {
    Imm(u32),
    /// `[reg.c + imm]`
    Rel(Box<Operand>, u32),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Operand {
    pub ty: u32,
    /// Component count (0, 1 or 4).
    pub comps: u32,
    /// Write mask (dest) — bit per component.
    pub mask: u8,
    /// Read swizzle (source): component per lane.
    pub swizzle: [u8; 4],
    pub index: Vec<Index>,
    /// Immediate values (IMM32).
    pub imm: [u32; 4],
    pub neg: bool,
    pub abs: bool,
}

#[derive(Clone, Debug)]
pub struct Instr {
    pub op: u32,
    /// Opcode-specific control bits (11..24) of the opcode token.
    pub ctrl: u32,
    pub saturate: bool,
    /// `if_nz` / `breakc_nz` / … (vs `_z`).
    pub nz: bool,
    pub ops: Vec<Operand>,
    /// Extra raw DWORDs for declarations (e.g. thread group size).
    pub raw: Vec<u32>,
}

#[derive(Clone, Debug, Default)]
pub struct Shader {
    pub program_type: u32,
    pub instrs: Vec<Instr>,
    pub icb: Vec<u32>,
    pub temps: u32,
    /// (register, size in vec4s, components)
    pub indexable: Vec<(u32, u32, u32)>,
    pub thread_group: [u32; 3],
    pub rdef: Rdef,
    /// Program version (major, minor).
    pub version: (u32, u32),
    /// Declarations: (opcode, raw tokens after the opcode token).
    pub decls: Vec<(u32, Vec<u32>)>,
}

pub mod op {
    pub const ADD: u32 = 0;
    pub const AND: u32 = 1;
    pub const BREAK: u32 = 2;
    pub const BREAKC: u32 = 3;
    pub const CASE: u32 = 6;
    pub const CONTINUE: u32 = 7;
    pub const CONTINUEC: u32 = 8;
    pub const DEFAULT: u32 = 10;
    pub const DISCARD: u32 = 13;
    pub const DIV: u32 = 14;
    pub const DP2: u32 = 15;
    pub const DP3: u32 = 16;
    pub const DP4: u32 = 17;
    pub const ELSE: u32 = 18;
    pub const ENDIF: u32 = 21;
    pub const ENDLOOP: u32 = 22;
    pub const ENDSWITCH: u32 = 23;
    pub const EQ: u32 = 24;
    pub const EXP: u32 = 25;
    pub const FRC: u32 = 26;
    pub const FTOI: u32 = 27;
    pub const FTOU: u32 = 28;
    pub const GE: u32 = 29;
    pub const IADD: u32 = 30;
    pub const IF: u32 = 31;
    pub const IEQ: u32 = 32;
    pub const IGE: u32 = 33;
    pub const ILT: u32 = 34;
    pub const IMAD: u32 = 35;
    pub const IMAX: u32 = 36;
    pub const IMIN: u32 = 37;
    pub const IMUL: u32 = 38;
    pub const INE: u32 = 39;
    pub const INEG: u32 = 40;
    pub const ISHL: u32 = 41;
    pub const ISHR: u32 = 42;
    pub const ITOF: u32 = 43;
    pub const LD: u32 = 45;
    pub const LOG: u32 = 47;
    pub const LOOP: u32 = 48;
    pub const LT: u32 = 49;
    pub const MAD: u32 = 50;
    pub const MIN: u32 = 51;
    pub const MAX: u32 = 52;
    pub const CUSTOMDATA: u32 = 53;
    pub const MOV: u32 = 54;
    pub const MOVC: u32 = 55;
    pub const MUL: u32 = 56;
    pub const NE: u32 = 57;
    pub const NOP: u32 = 58;
    pub const NOT: u32 = 59;
    pub const OR: u32 = 60;
    pub const RESINFO: u32 = 61;
    pub const RET: u32 = 62;
    pub const RETC: u32 = 63;
    pub const ROUND_NE: u32 = 64;
    pub const ROUND_NI: u32 = 65;
    pub const ROUND_PI: u32 = 66;
    pub const ROUND_Z: u32 = 67;
    pub const RSQ: u32 = 68;
    pub const SAMPLE: u32 = 69;
    pub const SAMPLE_L: u32 = 72;
    pub const SAMPLE_B: u32 = 74;
    pub const SQRT: u32 = 75;
    pub const SWITCH: u32 = 76;
    pub const SINCOS: u32 = 77;
    pub const UDIV: u32 = 78;
    pub const ULT: u32 = 79;
    pub const UGE: u32 = 80;
    pub const UMUL: u32 = 81;
    pub const UMAD: u32 = 82;
    pub const UMAX: u32 = 83;
    pub const UMIN: u32 = 84;
    pub const USHR: u32 = 85;
    pub const UTOF: u32 = 86;
    pub const XOR: u32 = 87;
    pub const DCL_RESOURCE: u32 = 88;
    pub const DCL_CONSTANT_BUFFER: u32 = 89;
    pub const DCL_SAMPLER: u32 = 90;
    pub const DCL_INPUT: u32 = 95;
    pub const DCL_TEMPS: u32 = 104;
    pub const DCL_INDEXABLE_TEMP: u32 = 105;
    pub const DCL_GLOBAL_FLAGS: u32 = 106;
    pub const LOD: u32 = 108;
    pub const GATHER4: u32 = 109;
    pub const BUFINFO: u32 = 121;
    pub const RCP: u32 = 129;
    pub const F32TOF16: u32 = 130;
    pub const F16TOF32: u32 = 131;
    pub const UADDC: u32 = 132;
    pub const USUBB: u32 = 133;
    pub const COUNTBITS: u32 = 134;
    pub const FIRSTBIT_HI: u32 = 135;
    pub const FIRSTBIT_LO: u32 = 136;
    pub const FIRSTBIT_SHI: u32 = 137;
    pub const UBFE: u32 = 138;
    pub const IBFE: u32 = 139;
    pub const BFI: u32 = 140;
    pub const BFREV: u32 = 141;
    pub const SWAPC: u32 = 142;
    pub const DCL_THREAD_GROUP: u32 = 155;
    pub const DCL_UAV_TYPED: u32 = 156;
    pub const DCL_UAV_RAW: u32 = 157;
    pub const DCL_UAV_STRUCTURED: u32 = 158;
    pub const DCL_TGSM_RAW: u32 = 159;
    pub const DCL_TGSM_STRUCTURED: u32 = 160;
    pub const DCL_RESOURCE_RAW: u32 = 161;
    pub const DCL_RESOURCE_STRUCTURED: u32 = 162;
    pub const LD_UAV_TYPED: u32 = 163;
    pub const STORE_UAV_TYPED: u32 = 164;
    pub const LD_RAW: u32 = 165;
    pub const STORE_RAW: u32 = 166;
    pub const LD_STRUCTURED: u32 = 167;
    pub const STORE_STRUCTURED: u32 = 168;
    pub const ATOMIC_AND: u32 = 169;
    pub const ATOMIC_OR: u32 = 170;
    pub const ATOMIC_XOR: u32 = 171;
    pub const ATOMIC_CMP_STORE: u32 = 172;
    pub const ATOMIC_IADD: u32 = 173;
    pub const ATOMIC_IMAX: u32 = 174;
    pub const ATOMIC_IMIN: u32 = 175;
    pub const ATOMIC_UMAX: u32 = 176;
    pub const ATOMIC_UMIN: u32 = 177;
    pub const IMM_ATOMIC_ALLOC: u32 = 178;
    pub const IMM_ATOMIC_CONSUME: u32 = 179;
    pub const IMM_ATOMIC_IADD: u32 = 180;
    pub const IMM_ATOMIC_AND: u32 = 181;
    pub const IMM_ATOMIC_OR: u32 = 182;
    pub const IMM_ATOMIC_XOR: u32 = 183;
    pub const IMM_ATOMIC_EXCH: u32 = 184;
    pub const IMM_ATOMIC_CMP_EXCH: u32 = 185;
    pub const IMM_ATOMIC_IMAX: u32 = 186;
    pub const IMM_ATOMIC_IMIN: u32 = 187;
    pub const IMM_ATOMIC_UMAX: u32 = 188;
    pub const IMM_ATOMIC_UMIN: u32 = 189;
    pub const SYNC: u32 = 190;
}

/// First opcode that is a declaration we skip at run time.
pub fn is_decl(o: u32) -> bool {
    (op::DCL_RESOURCE..=op::DCL_GLOBAL_FLAGS).contains(&o) || (143..=162).contains(&o) || o == op::CUSTOMDATA || o == 206
}

struct Tok<'a> {
    t: &'a [u32],
    i: usize,
}

impl Tok<'_> {
    fn next(&mut self) -> Result<u32> {
        let v = *self.t.get(self.i).context("token stream overrun")?;
        self.i += 1;
        Ok(v)
    }
}

fn parse_operand(tk: &mut Tok) -> Result<Operand> {
    let t = tk.next()?;
    let comps = match t & 3 {
        0 => 0,
        1 => 1,
        2 => 4,
        _ => 4,
    };
    let sel_mode = (t >> 2) & 3;
    let mut mask = 0xF;
    let mut swizzle = [0, 1, 2, 3];
    if comps == 4 {
        match sel_mode {
            0 => mask = ((t >> 4) & 0xF) as u8,
            1 => {
                let s = (t >> 4) & 0xFF;
                swizzle = [(s & 3) as u8, ((s >> 2) & 3) as u8, ((s >> 4) & 3) as u8, ((s >> 6) & 3) as u8];
            }
            _ => {
                let c = ((t >> 4) & 3) as u8;
                swizzle = [c; 4];
                mask = 1 << c;
            }
        }
    } else if comps == 1 {
        mask = 1;
    }
    let ty = (t >> 12) & 0xFF;
    let dims = (t >> 20) & 3;
    let reps = [(t >> 22) & 7, (t >> 25) & 7, (t >> 28) & 7];
    let (mut neg, mut abs) = (false, false);
    let mut ext = t & 0x8000_0000 != 0;
    while ext {
        let e = tk.next()?;
        if e & 0x3F == 1 {
            let m = (e >> 6) & 0xFF;
            neg = m & 1 != 0;
            abs = m & 2 != 0;
        }
        ext = e & 0x8000_0000 != 0;
    }
    let mut imm = [0u32; 4];
    if ty == operand::IMM32 {
        for v in imm.iter_mut().take(comps.max(1) as usize) {
            *v = tk.next()?;
        }
        if comps == 1 {
            imm = [imm[0]; 4];
        }
    } else if ty == 5 {
        bail!("64-bit immediates are not supported");
    }
    let mut index = vec![];
    for rep in reps.iter().take(dims as usize) {
        index.push(match rep {
            0 => Index::Imm(tk.next()?),
            1 => {
                let lo = tk.next()?;
                let _hi = tk.next()?;
                Index::Imm(lo)
            }
            2 => Index::Rel(Box::new(parse_operand(tk)?), 0),
            3 => {
                let base = tk.next()?;
                Index::Rel(Box::new(parse_operand(tk)?), base)
            }
            r => bail!("unsupported index representation {r}"),
        });
    }
    Ok(Operand { ty, comps, mask, swizzle, index, imm, neg, abs })
}

/// Number of operands an opcode has (non-declarations).
fn operand_count(o: u32) -> Option<usize> {
    use op::*;
    Some(match o {
        BREAK | CONTINUE | DEFAULT | ELSE | ENDIF | ENDLOOP | ENDSWITCH | LOOP | NOP | RET | SYNC => 0,
        BREAKC | CONTINUEC | IF | RETC | SWITCH | CASE | DISCARD => 1,
        MOV | FRC | FTOI | FTOU | ITOF | UTOF | INEG | NOT | EXP | LOG | RSQ | SQRT | RCP | ROUND_NE | ROUND_NI | ROUND_PI | ROUND_Z | COUNTBITS | FIRSTBIT_HI | FIRSTBIT_LO | FIRSTBIT_SHI | BFREV | F32TOF16 | F16TOF32 | BUFINFO => 2,
        ADD | AND | DIV | DP2 | DP3 | DP4 | EQ | GE | IADD | IEQ | IGE | ILT | IMAX | IMIN | INE | ISHL | ISHR | LT | MIN | MAX | MUL | NE | OR | ULT | UGE | UMAX | UMIN | USHR | XOR | LD | LD_RAW | RESINFO | LD_UAV_TYPED | STORE_UAV_TYPED | STORE_RAW | ATOMIC_AND | ATOMIC_OR | ATOMIC_XOR | ATOMIC_IADD | ATOMIC_IMAX | ATOMIC_IMIN | ATOMIC_UMAX | ATOMIC_UMIN => 3,
        IMM_ATOMIC_ALLOC | IMM_ATOMIC_CONSUME => 2,
        SINCOS => 3,
        MAD | MOVC | IMAD | UMAD | UDIV | IMUL | UMUL | UADDC | USUBB | LD_STRUCTURED | STORE_STRUCTURED | ATOMIC_CMP_STORE | IMM_ATOMIC_IADD | IMM_ATOMIC_AND | IMM_ATOMIC_OR | IMM_ATOMIC_XOR | IMM_ATOMIC_EXCH | IMM_ATOMIC_IMAX | IMM_ATOMIC_IMIN | IMM_ATOMIC_UMAX | IMM_ATOMIC_UMIN | SAMPLE | LOD | GATHER4 | UBFE | IBFE => 4,
        SAMPLE_L | SAMPLE_B | BFI | IMM_ATOMIC_CMP_EXCH | SWAPC => 5,
        _ => return None,
    })
}

fn parse_shex(t: &[u32], out: &mut Shader) -> Result<()> {
    ensure!(t.len() >= 2, "empty SHEX");
    out.program_type = t[0] >> 16;
    out.version = ((t[0] >> 4) & 0xF, t[0] & 0xF);
    let len = (t[1] as usize).min(t.len());
    let mut i = 2;
    while i < len {
        let tok = t[i];
        let o = tok & 0x7FF;
        if o == op::CUSTOMDATA {
            let class = tok >> 11;
            let n = *t.get(i + 1).context("custom data length")? as usize;
            if class == 3 {
                out.icb = t.get(i + 2..i + n).context("icb")?.to_vec();
            }
            i += n.max(2);
            continue;
        }
        let n = ((tok >> 24) & 0x7F) as usize;
        ensure!(n > 0, "zero-length instruction {o} at {i}");
        let end = i + n;
        let ctrl = (tok >> 11) & 0x1FFF;
        let mut tk = Tok { t: &t[..end.min(t.len())], i: i + 1 };
        // Extended opcode tokens (sample offsets, resource dims/return types): skipped.
        let mut ext = tok & 0x8000_0000 != 0;
        while ext {
            let e = tk.next()?;
            ext = e & 0x8000_0000 != 0;
        }
        match o {
            op::DCL_TEMPS => out.temps = tk.next()?,
            op::DCL_INDEXABLE_TEMP => {
                let reg = tk.next()?;
                let size = tk.next()?;
                let comps = tk.next()?;
                out.indexable.push((reg, size, comps));
            }
            op::DCL_THREAD_GROUP => out.thread_group = [tk.next()?, tk.next()?, tk.next()?],
            _ if is_decl(o) => out.decls.push((o, t[i + 1..end.min(t.len())].to_vec())),
            _ => {
                let count = operand_count(o).with_context(|| format!("unsupported opcode {o} at token {i}"))?;
                let mut ops = Vec::with_capacity(count);
                for _ in 0..count {
                    ops.push(parse_operand(&mut tk)?);
                }
                ensure!(tk.i == end, "opcode {o} at {i}: decoded {} of {n} tokens", tk.i - i);
                out.instrs.push(Instr { op: o, ctrl, saturate: ctrl & (1 << 2) != 0, nz: ctrl & (1 << 7) != 0, ops, raw: vec![] });
            }
        }
        i = end;
    }
    Ok(())
}

/// Parses a DXBC container (reflection + SM5 code).
pub fn parse(b: &[u8]) -> Result<Shader> {
    ensure!(b.len() >= 32 && &b[..4] == b"DXBC", "not a DXBC container");
    let mut r = Reader::at(b, 28);
    let n = r.u32()? as usize;
    let mut out = Shader::default();
    for k in 0..n {
        let off = Reader::at(b, 32 + k * 4).u32()? as usize;
        let tag = b.get(off..off + 4).context("chunk tag")?;
        let size = Reader::at(b, off + 4).u32()? as usize;
        let data = b.get(off + 8..off + 8 + size).context("chunk data")?;
        match tag {
            b"RDEF" => out.rdef = parse_rdef(data)?,
            b"SHEX" | b"SHDR" => {
                let toks: Vec<u32> = data.as_chunks::<4>().0.iter().map(|c| u32::from_le_bytes(*c)).collect();
                parse_shex(&toks, &mut out)?;
            }
            _ => {}
        }
    }
    ensure!(!out.instrs.is_empty(), "no code chunk");
    Ok(out)
}
