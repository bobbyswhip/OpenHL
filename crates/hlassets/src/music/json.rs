//! A tiny ordered JSON tree written exactly the way hlconv's `System.Text.Json` settings write it
//! (indented by two spaces, CRLF line breaks, `"key": value`, shortest round-trip numbers in .NET
//! notation such as `1.4210854715202E-12`, the default encoder's `\uXXXX` escapes), so the Rust
//! export of `music_graph.json` is byte-comparable with the one `hlconv music` wrote.

#[derive(Clone, Debug)]
pub enum J {
    Null,
    Bool(bool),
    I(i64),
    U(u64),
    F64(f64),
    F32(f32),
    S(String),
    A(Vec<J>),
    O(Vec<(String, J)>),
}

impl From<bool> for J {
    fn from(v: bool) -> J {
        J::Bool(v)
    }
}
impl From<u32> for J {
    fn from(v: u32) -> J {
        J::U(v.into())
    }
}
impl From<u16> for J {
    fn from(v: u16) -> J {
        J::U(v.into())
    }
}
impl From<u8> for J {
    fn from(v: u8) -> J {
        J::U(v.into())
    }
}
impl From<i32> for J {
    fn from(v: i32) -> J {
        J::I(v.into())
    }
}
impl From<i16> for J {
    fn from(v: i16) -> J {
        J::I(v.into())
    }
}
impl From<i64> for J {
    fn from(v: i64) -> J {
        J::I(v)
    }
}
impl From<u64> for J {
    fn from(v: u64) -> J {
        J::U(v)
    }
}
impl From<usize> for J {
    fn from(v: usize) -> J {
        J::U(v as u64)
    }
}
impl From<f64> for J {
    fn from(v: f64) -> J {
        J::F64(v)
    }
}
impl From<f32> for J {
    fn from(v: f32) -> J {
        J::F32(v)
    }
}
impl From<&str> for J {
    fn from(v: &str) -> J {
        J::S(v.to_owned())
    }
}
impl From<String> for J {
    fn from(v: String) -> J {
        J::S(v)
    }
}
impl<T: Into<J>> From<Option<T>> for J {
    fn from(v: Option<T>) -> J {
        v.map_or(J::Null, Into::into)
    }
}
impl<T: Into<J>> From<Vec<T>> for J {
    fn from(v: Vec<T>) -> J {
        J::A(v.into_iter().map(Into::into).collect())
    }
}

/// Builder for an object. `.put` always writes (dictionary semantics: nulls kept); `.opt` drops
/// a null (anonymous-type semantics under `WhenWritingNull`).
#[derive(Default)]
pub struct Obj(pub Vec<(String, J)>);

impl Obj {
    pub fn new() -> Obj {
        Obj(vec![])
    }
    pub fn put(mut self, k: &str, v: impl Into<J>) -> Obj {
        self.0.push((k.to_owned(), v.into()));
        self
    }
    pub fn opt(mut self, k: &str, v: impl Into<J>) -> Obj {
        let v = v.into();
        if !matches!(v, J::Null) {
            self.0.push((k.to_owned(), v));
        }
        self
    }
    pub fn j(self) -> J {
        J::O(self.0)
    }
}

/// `Math.Round(v, digits)` (banker's rounding, the .NET way: scale, round to even, unscale).
pub fn round(v: f64, digits: i32) -> f64 {
    let p = 10f64.powi(digits);
    (v * p).round_ties_even() / p
}

/// .NET's shortest round-trip text for a double/float: decimal unless the decimal exponent is
/// above `max_digits` (15 for double, 7 for float) or below -5, then `d.dddE+XX`.
fn dotnet_number(sci: String, max_digits: i32) -> String {
    // `sci` is Rust's shortest `{:e}` form, e.g. "-1.4210854715202e-12" / "5e0".
    let (mant, exp) = sci.split_once('e').unwrap();
    let exp: i32 = exp.parse().unwrap();
    let (neg, mant) = mant.strip_prefix('-').map_or((false, mant), |m| (true, m));
    let digits: String = mant.chars().filter(|c| *c != '.').collect();
    let digits = digits.trim_end_matches('0');
    let digits = if digits.is_empty() { "0" } else { digits };
    let mut out = String::new();
    if neg {
        out.push('-');
    }
    if digits == "0" {
        out.push('0');
        return out;
    }
    let scale = exp + 1; // value = 0.d1d2... x 10^scale
    if scale > max_digits || scale < -3 {
        out.push_str(&digits[..1]);
        if digits.len() > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        out.push('E');
        out.push(if exp < 0 { '-' } else { '+' });
        out.push_str(&format!("{:02}", exp.abs()));
    } else if scale <= 0 {
        out.push_str("0.");
        for _ in 0..-scale {
            out.push('0');
        }
        out.push_str(digits);
    } else {
        let s = scale as usize;
        if digits.len() <= s {
            out.push_str(digits);
            for _ in digits.len()..s {
                out.push('0');
            }
        } else {
            out.push_str(&digits[..s]);
            out.push('.');
            out.push_str(&digits[s..]);
        }
    }
    out
}

pub fn f64_text(v: f64) -> String {
    if v == 0.0 {
        return if v.is_sign_negative() { "-0".into() } else { "0".into() };
    }
    dotnet_number(format!("{v:e}"), 15)
}

pub fn f32_text(v: f32) -> String {
    if v == 0.0 {
        return if v.is_sign_negative() { "-0".into() } else { "0".into() };
    }
    dotnet_number(format!("{v:e}"), 7)
}

fn esc(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '"' | '&' | '\'' | '+' | '<' | '>' | '`' => out.push_str(&format!("\\u{:04X}", c as u32)),
            c if (' '..='~').contains(&c) => out.push(c),
            c => {
                let mut b = [0u16; 2];
                for u in c.encode_utf16(&mut b) {
                    out.push_str(&format!("\\u{:04X}", u));
                }
            }
        }
    }
    out.push('"');
}

const NL: &str = "\r\n";

fn write(v: &J, ind: usize, out: &mut String) {
    match v {
        J::Null => out.push_str("null"),
        J::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        J::I(i) => out.push_str(&i.to_string()),
        J::U(u) => out.push_str(&u.to_string()),
        J::F64(f) => out.push_str(&f64_text(*f)),
        J::F32(f) => out.push_str(&f32_text(*f)),
        J::S(s) => esc(s, out),
        J::A(a) => {
            if a.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(NL);
                pad(ind + 1, out);
                write(x, ind + 1, out);
            }
            out.push_str(NL);
            pad(ind, out);
            out.push(']');
        }
        J::O(o) => {
            if o.is_empty() {
                out.push_str("{}");
                return;
            }
            out.push('{');
            for (i, (k, x)) in o.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(NL);
                pad(ind + 1, out);
                esc(k, out);
                out.push_str(": ");
                write(x, ind + 1, out);
            }
            out.push_str(NL);
            pad(ind, out);
            out.push('}');
        }
    }
}

fn pad(n: usize, out: &mut String) {
    for _ in 0..n {
        out.push_str("  ");
    }
}

pub fn to_string(v: &J) -> String {
    let mut s = String::with_capacity(1 << 20);
    write(v, 0, &mut s);
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_like_dotnet() {
        assert_eq!(f64_text(1.4210854715202e-12), "1.4210854715202E-12");
        assert_eq!(f64_text(-10.333333333333334), "-10.333333333333334");
        assert_eq!(f64_text(1000.0), "1000");
        assert_eq!(f64_text(0.5), "0.5");
        assert_eq!(f64_text(0.0001), "0.0001");
        assert_eq!(f64_text(0.00001), "1E-05");
        assert_eq!(f64_text(1e15), "1E+15");
        assert_eq!(f64_text(123456789012345.0), "123456789012345");
        assert_eq!(f32_text(-3.5), "-3.5");
        assert_eq!(f32_text(0.1), "0.1");
        assert_eq!(round(0.125, 2), 0.12);
        assert_eq!(round(0.375, 2), 0.38);
    }
}
