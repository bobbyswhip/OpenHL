//! Tagged (versioned) property serialization, UE4.27: `FPropertyTag` stream
//! terminated by `None`, into a generic value tree plus typed getters.
//!
//! Getters are strict about the property type (a `float` getter does not accept
//! an `IntProperty`), matching CUE4Parse's `TryGetValue<T>` semantics that the
//! hlconv reference relies on. Values that cannot be decoded (unknown native
//! structs inside containers, exotic text histories) are kept as
//! [`Value::Raw`] and the reader resynchronises on the tag's size.
//!
//! Format reference: CUE4Parse `FPropertyTag`, `FPropertyTagData`,
//! `UScriptArray/Set/Map`, `FScriptStruct` (Apache-2.0), reimplemented.

use anyhow::{Context, Result, bail, ensure};

use crate::reader::Reader;

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Bool(bool),
    Int(i64),
    UInt(u64),
    Float(f32),
    Double(f64),
    Byte(u8),
    /// NameProperty, and enum values (`EnumType::Value`).
    Name(String),
    Str(String),
    Text(String),
    /// Serialized `FPackageIndex` (resolve against the owning package).
    Object(i32),
    SoftObject { path: String, sub: String },
    Guid([u8; 16]),
    Vector([f32; 3]),
    Vector2D([f32; 2]),
    Vector4([f32; 4]),
    /// Pitch, yaw, roll (degrees).
    Rotator([f32; 3]),
    Quat([f32; 4]),
    /// RGBA (converted from UE's BGRA memory order).
    Color([u8; 4]),
    LinearColor([f32; 4]),
    Box { min: [f32; 3], max: [f32; 3], valid: bool },
    IntPoint([i32; 2]),
    IntVector([i32; 3]),
    Matrix([f32; 16]),
    Names(Vec<String>),
    /// A struct serialized as tagged properties.
    Struct { ty: String, props: Properties },
    Array(Vec<Value>),
    Map(Vec<(Value, Value)>),
    /// Delegates, field paths, lazy pointers, ...: not needed, kept opaque.
    Opaque(&'static str),
    Raw { ty: String, bytes: usize, error: String },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Property {
    pub name: String,
    pub array_index: i32,
    pub value: Value,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Properties(pub Vec<Property>);

impl Properties {
    /// First property with this name (case-insensitive, as CUE4Parse's `TryGetValue`).
    pub fn get(&self, name: &str) -> Option<&Value> {
        self.0.iter().find(|p| p.name.eq_ignore_ascii_case(name)).map(|p| &p.value)
    }
    pub fn get_indexed(&self, name: &str, index: i32) -> Option<&Value> {
        self.0.iter().find(|p| p.name.eq_ignore_ascii_case(name) && p.array_index == index).map(|p| &p.value)
    }
    pub fn bool(&self, name: &str) -> Option<bool> {
        self.get(name)?.as_bool()
    }
    pub fn f32(&self, name: &str) -> Option<f32> {
        self.get(name)?.as_f32()
    }
    pub fn i32(&self, name: &str) -> Option<i32> {
        self.get(name)?.as_i32()
    }
    pub fn name(&self, name: &str) -> Option<&str> {
        self.get(name)?.as_name()
    }
    pub fn object(&self, name: &str) -> Option<i32> {
        self.get(name)?.as_object()
    }
    pub fn vector(&self, name: &str) -> Option<[f32; 3]> {
        self.get(name)?.as_vector()
    }
    pub fn rotator(&self, name: &str) -> Option<[f32; 3]> {
        self.get(name)?.as_rotator()
    }
    pub fn soft(&self, name: &str) -> Option<&str> {
        self.get(name)?.as_soft()
    }
    pub fn strukt(&self, name: &str) -> Option<&Properties> {
        self.get(name)?.as_struct()
    }
    pub fn array(&self, name: &str) -> Option<&[Value]> {
        self.get(name)?.as_array()
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl Value {
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(b) => Some(*b),
            _ => None,
        }
    }
    pub fn as_f32(&self) -> Option<f32> {
        match self {
            Value::Float(f) => Some(*f),
            _ => None,
        }
    }
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Double(f) => Some(*f),
            Value::Float(f) => Some(*f as f64),
            _ => None,
        }
    }
    pub fn as_i32(&self) -> Option<i32> {
        match self {
            Value::Int(i) => i32::try_from(*i).ok(),
            _ => None,
        }
    }
    pub fn as_name(&self) -> Option<&str> {
        match self {
            Value::Name(s) => Some(s),
            _ => None,
        }
    }
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(s) | Value::Name(s) | Value::Text(s) => Some(s),
            _ => None,
        }
    }
    pub fn as_object(&self) -> Option<i32> {
        match self {
            Value::Object(i) => Some(*i),
            _ => None,
        }
    }
    pub fn as_vector(&self) -> Option<[f32; 3]> {
        match self {
            Value::Vector(v) => Some(*v),
            _ => None,
        }
    }
    pub fn as_rotator(&self) -> Option<[f32; 3]> {
        match self {
            Value::Rotator(v) => Some(*v),
            _ => None,
        }
    }
    pub fn as_soft(&self) -> Option<&str> {
        match self {
            Value::SoftObject { path, .. } => Some(path),
            _ => None,
        }
    }
    pub fn as_struct(&self) -> Option<&Properties> {
        match self {
            Value::Struct { props, .. } => Some(props),
            _ => None,
        }
    }
    pub fn as_array(&self) -> Option<&[Value]> {
        match self {
            Value::Array(a) => Some(a),
            _ => None,
        }
    }
    pub fn as_linear_color(&self) -> Option<[f32; 4]> {
        match self {
            Value::LinearColor(c) => Some(*c),
            _ => None,
        }
    }
    pub fn as_color(&self) -> Option<[u8; 4]> {
        match self {
            Value::Color(c) => Some(*c),
            _ => None,
        }
    }
}

/// Type information carried by a tag.
#[derive(Clone, Debug, Default)]
struct TagData {
    ty: String,
    struct_name: Option<String>,
    bool_val: bool,
    enum_name: Option<String>,
    inner: Option<String>,
    value: Option<String>,
    /// A map's value struct, when known by the property's name ([`MAP_VALUE_STRUCTS`]).
    value_struct: Option<String>,
}

/// Map properties whose value is a native-layout struct. A tagged map tag names only the value
/// *property type* (`StructProperty`), not the struct, so a binary struct (e.g. `FLinearColor`)
/// can't be told from a tagged one; these are known by property name instead (as hlconv
/// registers them in CUE4Parse's `MapStructTypes`). Without the hint the map reads as `Raw`.
/// - `VectorOverrides`: HL's `TMap<FName, FLinearColor>` in avatar presets / gear appearances
///   (`AvatarPresetDefinition.CharacterItems`, `GearAppearanceItemDefinition.OutfitItems`).
const MAP_VALUE_STRUCTS: &[(&str, &str)] = &[("VectorOverrides", "LinearColor")];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Normal,
    Array,
    Map,
}

pub fn read_fname(r: &mut Reader, names: &[String]) -> Result<String> {
    let idx = r.i32()?;
    let num = r.i32()?;
    let base = names.get(usize::try_from(idx).unwrap_or(usize::MAX)).with_context(|| format!("name index {idx} out of range ({})", names.len()))?;
    ensure!(num >= 0, "bad FName number {num}");
    Ok(if num == 0 { base.clone() } else { format!("{base}_{}", num - 1) })
}

/// Reads tagged properties until `None`.
pub fn read_tagged(r: &mut Reader, names: &[String]) -> Result<Properties> {
    let mut out = vec![];
    loop {
        let name = read_fname(r, names)?;
        if name == "None" {
            break;
        }
        let (mut td, size, array_index) = read_tag_rest(r, names)?;
        if td.ty == "MapProperty" {
            td.value_struct = MAP_VALUE_STRUCTS.iter().find(|(n, _)| n.eq_ignore_ascii_case(&name)).map(|(_, s)| (*s).to_owned());
        }
        let start = r.pos;
        ensure!(size >= 0 && start + size as usize <= r.len(), "property {name}: bad size {size}");
        let end = start + size as usize;
        let value = match read_value(r, names, &td, Mode::Normal, Some(size as usize)) {
            Ok(v) if r.pos == end => v,
            Ok(v) => {
                // Mis-sized read: trust the tag's size, keep what we understood only if it covered everything.
                if r.pos > end {
                    Value::Raw { ty: td.ty.clone(), bytes: size as usize, error: format!("overread by {}", r.pos - end) }
                } else {
                    match v {
                        v @ (Value::Struct { .. } | Value::Array(_)) => v,
                        _ => Value::Raw { ty: td.ty.clone(), bytes: size as usize, error: format!("underread by {}", end - r.pos) },
                    }
                }
            }
            Err(e) => Value::Raw { ty: tag_label(&td), bytes: size as usize, error: format!("{e:#}") },
        };
        r.seek(end)?;
        out.push(Property { name, array_index, value });
    }
    Ok(Properties(out))
}

fn tag_label(td: &TagData) -> String {
    match (&td.struct_name, &td.inner) {
        (Some(s), _) => format!("{}<{s}>", td.ty),
        (None, Some(i)) => format!("{}<{i}>", td.ty),
        _ => td.ty.clone(),
    }
}

/// The part of an `FPropertyTag` after its name: type, size, array index, type data, guid.
fn read_tag_rest(r: &mut Reader, names: &[String]) -> Result<(TagData, i32, i32)> {
    let ty = read_fname(r, names)?;
    let size = r.i32()?;
    let array_index = r.i32()?;
    let mut td = TagData { ty: ty.clone(), ..Default::default() };
    match ty.as_str() {
        "StructProperty" => {
            td.struct_name = Some(read_fname(r, names)?);
            r.skip(16)?;
        }
        "BoolProperty" => td.bool_val = r.u8()? != 0,
        "ByteProperty" | "EnumProperty" => td.enum_name = Some(read_fname(r, names)?),
        "ArrayProperty" | "SetProperty" | "OptionalProperty" => td.inner = Some(read_fname(r, names)?),
        "MapProperty" => {
            td.inner = Some(read_fname(r, names)?);
            td.value = Some(read_fname(r, names)?);
        }
        _ => {}
    }
    if r.u8()? != 0 {
        r.skip(16)?; // property guid
    }
    Ok((td, size, array_index))
}

fn read_value(r: &mut Reader, names: &[String], td: &TagData, mode: Mode, size: Option<usize>) -> Result<Value> {
    Ok(match td.ty.as_str() {
        "BoolProperty" => match mode {
            Mode::Normal => Value::Bool(td.bool_val),
            _ => Value::Bool(r.u8()? != 0),
        },
        "ByteProperty" => {
            let is_enum = td.enum_name.as_deref().is_some_and(|e| !e.eq_ignore_ascii_case("None"));
            if is_enum { Value::Name(read_fname(r, names)?) } else { Value::Byte(r.u8()?) }
        }
        "EnumProperty" => Value::Name(read_fname(r, names)?),
        "Int8Property" => Value::Int(r.i8()? as i64),
        "Int16Property" => Value::Int(r.i16()? as i64),
        "IntProperty" => Value::Int(r.i32()? as i64),
        "Int64Property" => Value::Int(r.i64()?),
        "UInt16Property" => Value::UInt(r.u16()? as u64),
        "UInt32Property" => Value::UInt(r.u32()? as u64),
        "UInt64Property" => Value::UInt(r.u64()?),
        "FloatProperty" => Value::Float(r.f32()?),
        "DoubleProperty" => Value::Double(r.f64()?),
        "NameProperty" => Value::Name(read_fname(r, names)?),
        "StrProperty" => Value::Str(r.fstring()?),
        "TextProperty" => Value::Text(read_text(r, names)?),
        "ObjectProperty" | "ClassProperty" | "WeakObjectProperty" | "InterfaceProperty" => Value::Object(r.i32()?),
        "LazyObjectProperty" => {
            r.skip(16)?;
            Value::Opaque("LazyObjectProperty")
        }
        "SoftObjectProperty" | "SoftClassProperty" => read_soft_path(r, names)?,
        "AssetObjectProperty" | "AssetClassProperty" => Value::Str(r.fstring()?),
        "DelegateProperty" => {
            r.i32()?;
            read_fname(r, names)?;
            Value::Opaque("DelegateProperty")
        }
        "MulticastDelegateProperty" | "MulticastInlineDelegateProperty" | "MulticastSparseDelegateProperty" => {
            let n = r.count(12)?;
            for _ in 0..n {
                r.i32()?;
                read_fname(r, names)?;
            }
            Value::Opaque("MulticastDelegateProperty")
        }
        "FieldPathProperty" => {
            let n = r.count(8)?;
            for _ in 0..n {
                read_fname(r, names)?;
            }
            r.i32()?;
            Value::Opaque("FieldPathProperty")
        }
        "StructProperty" => read_struct(r, names, td.struct_name.as_deref().unwrap_or(""), size)?,
        "ArrayProperty" => read_array(r, names, td, size)?,
        "SetProperty" => {
            let inner = td.inner.clone().context("set without inner type")?;
            let itd = TagData { ty: inner, ..Default::default() };
            let removed = r.count(0)?;
            for _ in 0..removed {
                read_value(r, names, &itd, Mode::Array, None)?;
            }
            let n = r.count(0)?;
            let mut v = Vec::with_capacity(n.min(4096));
            for _ in 0..n {
                v.push(read_value(r, names, &itd, Mode::Array, None)?);
            }
            Value::Array(v)
        }
        "MapProperty" => {
            let mut ktd = TagData { ty: td.inner.clone().context("map without key type")?, ..Default::default() };
            let vtd = TagData { ty: td.value.clone().context("map without value type")?, struct_name: td.value_struct.clone(), ..Default::default() };
            let read_map = |r: &mut Reader, ktd: &TagData| -> Result<Value> {
                let removed = r.count(0)?;
                for _ in 0..removed {
                    read_value(r, names, ktd, Mode::Map, None)?;
                }
                let n = r.count(0)?;
                let mut v = Vec::with_capacity(n.min(4096));
                for _ in 0..n {
                    let k = read_value(r, names, ktd, Mode::Map, None)?;
                    let val = read_value(r, names, &vtd, Mode::Map, None)?;
                    v.push((k, val));
                }
                Ok(Value::Map(v))
            };
            // A `ByteProperty` key's tag doesn't say whether it is an enum: enum keys are FNames
            // (e.g. HL's `BP_HW_Armor_Kit.ArmorPoseMap`, `E_ArmorPose` → pose animations). Try
            // that first when the tag's size is known, else plain bytes.
            if ktd.ty == "ByteProperty"
                && let Some(sz) = size
            {
                let start = r.pos;
                ktd.enum_name = Some("?".into());
                if let Ok(v) = read_map(r, &ktd)
                    && r.pos == start + sz
                {
                    return Ok(v);
                }
                r.pos = start;
                ktd.enum_name = None;
            }
            read_map(r, &ktd)?
        }
        other => bail!("unsupported property type {other}"),
    })
}

fn read_soft_path(r: &mut Reader, names: &[String]) -> Result<Value> {
    let path = read_fname(r, names)?;
    let sub = r.fstring()?;
    Ok(Value::SoftObject { path, sub })
}

/// `FText`: only the histories that occur in cooked data we read (none/base/string table).
fn read_text(r: &mut Reader, names: &[String]) -> Result<String> {
    let _flags = r.u32()?;
    let history = r.i8()?;
    match history {
        -1 => {
            if r.u32()? != 0 {
                r.fstring()
            } else {
                Ok(String::new())
            }
        }
        0 => {
            let _ns = r.fstring()?;
            let _key = r.fstring()?;
            r.fstring()
        }
        11 => {
            let table = read_fname(r, names)?;
            let key = r.fstring()?;
            Ok(format!("{table}:{key}"))
        }
        h => bail!("unsupported FText history {h}"),
    }
}

fn read_array(r: &mut Reader, names: &[String], td: &TagData, size: Option<usize>) -> Result<Value> {
    let inner = td.inner.clone().context("array without inner type")?;
    let n = r.count(0)?;
    if inner == "StructProperty" {
        // UE4 writes one inner tag describing the element struct.
        let _name = read_fname(r, names)?;
        let (itd, _isize, _) = read_tag_rest(r, names)?;
        let sname = itd.struct_name.unwrap_or_default();
        let mut v = Vec::with_capacity(n.min(65536));
        for _ in 0..n {
            v.push(read_struct(r, names, &sname, None)?);
        }
        return Ok(Value::Array(v));
    }
    let mut itd = TagData { ty: inner.clone(), ..Default::default() };
    if inner == "ByteProperty" && n > 0 {
        // Enum-as-byte arrays are serialized as FNames: element size tells.
        if let Some(sz) = size
            && (sz.saturating_sub(4)) / n > 1
        {
            itd.enum_name = Some("?".into());
        }
    }
    let mut v = Vec::with_capacity(n.min(65536));
    for _ in 0..n {
        v.push(read_value(r, names, &itd, Mode::Array, None)?);
    }
    Ok(Value::Array(v))
}

/// Struct value by name: native (binary) layouts for the engine structs we know,
/// tagged properties otherwise.
fn read_struct(r: &mut Reader, names: &[String], name: &str, size: Option<usize>) -> Result<Value> {
    Ok(match name {
        "Vector" | "Vector_NetQuantize" | "Vector_NetQuantize10" | "Vector_NetQuantize100" | "Vector_NetQuantizeNormal" => Value::Vector(r.vec3()?),
        "Vector2D" => Value::Vector2D([r.f32()?, r.f32()?]),
        "Vector4" | "Plane" | "Sphere" => Value::Vector4(r.vec4()?),
        "Rotator" => Value::Rotator(r.vec3()?),
        "Quat" => Value::Quat(r.vec4()?),
        "Color" => {
            let b = r.arr::<4>()?;
            Value::Color([b[2], b[1], b[0], b[3]])
        }
        "LinearColor" => Value::LinearColor(r.vec4()?),
        "Box" => {
            let min = r.vec3()?;
            let max = r.vec3()?;
            let valid = r.u8()? != 0;
            Value::Box { min, max, valid }
        }
        "Box2D" => {
            let v = r.vec4()?;
            r.u8()?;
            Value::Vector4(v)
        }
        "Guid" => Value::Guid(r.arr()?),
        // `FFontData` (UE4.27 `FFontData::Serialize`, cooked): bIsCooked · FontFaceAsset ·
        // [FontFilename · Hinting · LoadingPolicy when there is no face asset] · SubFaceIndex.
        "FontData" => {
            let _cooked = r.bool32()?;
            let face = r.i32()?;
            let mut props = vec![Property { name: "FontFaceAsset".into(), array_index: 0, value: Value::Object(face) }];
            if face == 0 {
                props.push(Property { name: "FontFilename".into(), array_index: 0, value: Value::Str(r.fstring()?) });
                r.skip(2)?;
            }
            props.push(Property { name: "SubFaceIndex".into(), array_index: 0, value: Value::Int(r.i32()? as i64) });
            Value::Struct { ty: "FontData".into(), props: Properties(props) }
        }
        "IntPoint" => Value::IntPoint([r.i32()?, r.i32()?]),
        "IntVector" => Value::IntVector([r.i32()?, r.i32()?, r.i32()?]),
        "Matrix" => {
            let mut m = [0f32; 16];
            for x in &mut m {
                *x = r.f32()?;
            }
            Value::Matrix(m)
        }
        "TwoVectors" => {
            let a = r.vec3()?;
            let _b = r.vec3()?;
            Value::Vector(a)
        }
        "SoftObjectPath" | "SoftClassPath" | "StringAssetReference" | "StringClassReference" => read_soft_path(r, names)?,
        "DateTime" | "Timespan" => Value::Int(r.i64()?),
        "FrameNumber" => Value::Int(r.i32()? as i64),
        "NavAgentSelector" => Value::UInt(r.u32()? as u64),
        "PerPlatformFloat" => {
            let cooked = r.bool32()?;
            let v = r.f32()?;
            if !cooked {
                skip_per_platform_map(r, names, 4)?;
            }
            Value::Float(v)
        }
        "PerPlatformInt" => {
            let cooked = r.bool32()?;
            let v = r.i32()?;
            if !cooked {
                skip_per_platform_map(r, names, 4)?;
            }
            Value::Int(v as i64)
        }
        "PerPlatformBool" => {
            let cooked = r.bool32()?;
            let v = r.bool32()?;
            if !cooked {
                skip_per_platform_map(r, names, 4)?;
            }
            Value::Bool(v)
        }
        "PerQualityLevelInt" => {
            let _cooked = r.bool32()?;
            let v = r.i32()?;
            let n = r.count(8)?;
            r.skip(n * 8)?;
            Value::Int(v as i64)
        }
        "PerQualityLevelFloat" => {
            let _cooked = r.bool32()?;
            let v = r.f32()?;
            let n = r.count(8)?;
            r.skip(n * 8)?;
            Value::Float(v)
        }
        "GameplayTagContainer" => {
            let n = r.count(8)?;
            let mut v = Vec::with_capacity(n);
            for _ in 0..n {
                v.push(read_fname(r, names)?);
            }
            Value::Names(v)
        }
        "SmartName" => Value::Name(read_fname(r, names)?),
        // `TRange<FFrameNumber>` (UMG/Sequencer section and playback ranges): per bound a
        // `ERangeBoundTypes` byte (0 exclusive, 1 inclusive, 2 open) then the frame number.
        "MovieSceneFrameRange" => {
            let lo_ty = r.u8()?;
            let lo = r.i32()?;
            let hi_ty = r.u8()?;
            let hi = r.i32()?;
            let bound = |n: &str, ty: u8, v: i32| Property {
                name: n.into(),
                array_index: 0,
                value: Value::Struct {
                    ty: "RangeBound".into(),
                    props: Properties(vec![
                        Property { name: "Type".into(), array_index: 0, value: Value::Byte(ty) },
                        Property { name: "Value".into(), array_index: 0, value: Value::Int(v as i64) },
                    ]),
                },
            };
            Value::Struct { ty: name.to_owned(), props: Properties(vec![bound("LowerBound", lo_ty, lo), bound("UpperBound", hi_ty, hi)]) }
        }
        // `FMovieSceneFloatChannel::Serialize` (UE 4.27): Pre/PostInfinityExtrap bytes, Times
        // (bulk `FFrameNumber`), Values (bulk `FMovieSceneFloatValue`: Value, tangent data,
        // InterpMode, TangentMode), DefaultValue, bHasDefaultValue, TickResolution.
        "MovieSceneFloatChannel" => {
            let pre = r.u8()?;
            let post = r.u8()?;
            let (tsz, tn, times) = r.bulk_array()?;
            ensure!(tsz == 4 || tn == 0, "frame number size {tsz}");
            let times: Vec<Value> = times.as_chunks::<4>().0.iter().map(|c| Value::Int(i32::from_le_bytes(*c) as i64)).collect();
            let (vsz, vn, vals) = r.bulk_array()?;
            ensure!(vsz >= 22 || vn == 0, "float value size {vsz}");
            let mut values = Vec::with_capacity(vn);
            let mut interp = Vec::with_capacity(vn);
            let mut tangents = Vec::with_capacity(vn);
            for i in 0..vn {
                let mut v = Reader::new(&vals[i * vsz..(i + 1) * vsz]);
                values.push(Value::Float(v.f32()?));
                let arrive = v.f32()?;
                let leave = v.f32()?;
                tangents.push(Value::Vector2D([arrive, leave]));
                v.skip(12)?; // weights + weight mode (+pad)
                interp.push(Value::Byte(v.u8()?));
            }
            let default = r.f32()?;
            let has_default = r.bool32()?;
            let num = r.i32()?;
            let den = r.i32()?;
            let p = |n: &str, value: Value| Property { name: n.into(), array_index: 0, value };
            let mut props = vec![
                p("PreInfinityExtrap", Value::Byte(pre)),
                p("PostInfinityExtrap", Value::Byte(post)),
                p("Times", Value::Array(times)),
                p("Values", Value::Array(values)),
                p("InterpModes", Value::Array(interp)),
                p("Tangents", Value::Array(tangents)),
                p("TickResolution", Value::IntPoint([num, den])),
            ];
            if has_default {
                props.push(p("DefaultValue", Value::Float(default)));
            }
            Value::Struct { ty: name.to_owned(), props: Properties(props) }
        }
        // Material graph edges (editor packages only — the Creator Kit's uncooked masters, read
        // by dev tools to understand HL's materials): `FExpressionInput::Serialize` =
        // Expression · OutputIndex · InputName · Mask×5, and the `F*MaterialInput` variants add
        // bUseConstant + a constant.
        "ExpressionInput" | "ColorMaterialInput" | "ScalarMaterialInput" | "VectorMaterialInput" | "Vector2MaterialInput" | "MaterialAttributesInput" | "ShadingModelMaterialInput" => {
            let expr = r.i32()?;
            let out = r.i32()?;
            // InputName is an FName from FFrameworkObjectVersion::PinsStoreFName, an FString before
            // (e.g. the kit's ue4-504 engine functions: 32-byte inputs with an empty FString). We
            // have no custom-version plumbing here, so infer it from the tag size: the bytes left
            // for the name after OutputIndex, Mask x5 and any constant.
            let const_bytes = match name {
                "ColorMaterialInput" | "ShadingModelMaterialInput" | "ScalarMaterialInput" => 8,
                "VectorMaterialInput" => 16,
                "Vector2MaterialInput" => 12,
                _ => 0,
            };
            let name_bytes = size.map(|s| s as isize - 8 - 20 - const_bytes);
            let fname_shaped = match name_bytes {
                None => true,
                Some(8) => r.remaining() >= 8 && i32::from_le_bytes(r.buf()[r.pos + 4..r.pos + 8].try_into().unwrap()) < 0x1_0000,
                Some(_) => false,
            };
            let input_name = if fname_shaped { read_fname(r, names)? } else { r.fstring()? };
            let mut props = vec![
                Property { name: "Expression".into(), array_index: 0, value: Value::Object(expr) },
                Property { name: "OutputIndex".into(), array_index: 0, value: Value::Int(out as i64) },
                Property { name: "InputName".into(), array_index: 0, value: Value::Name(input_name) },
            ];
            let mask: Vec<Value> = (0..5).map(|_| r.i32().map(|m| Value::Int(m as i64))).collect::<Result<_>>()?;
            props.push(Property { name: "Mask".into(), array_index: 0, value: Value::Array(mask) });
            let constant = match name {
                "ColorMaterialInput" => Some(Value::Color({
                    let _use = r.bool32()?;
                    let b = r.arr::<4>()?;
                    [b[2], b[1], b[0], b[3]]
                })),
                "ScalarMaterialInput" => {
                    let _use = r.bool32()?;
                    Some(Value::Float(r.f32()?))
                }
                "VectorMaterialInput" => {
                    let _use = r.bool32()?;
                    Some(Value::Vector(r.vec3()?))
                }
                "Vector2MaterialInput" => {
                    let _use = r.bool32()?;
                    Some(Value::Vector2D([r.f32()?, r.f32()?]))
                }
                "ShadingModelMaterialInput" => {
                    let _use = r.bool32()?;
                    Some(Value::UInt(r.u32()? as u64))
                }
                // `FMaterialAttributesInput` serialises exactly like `FExpressionInput` (36 bytes):
                // `PropertyConnectedBitmask` is NOT serialised, so no extra read here.
                _ => None,
            };
            if let Some(c) = constant {
                props.push(Property { name: "Constant".into(), array_index: 0, value: c });
            }
            Value::Struct { ty: name.to_owned(), props: Properties(props) }
        }
        // Niagara (UE4.27 `FNiagaraVariableBase::Serialize`): FName · tagged `FNiagaraTypeDefinition`
        // [· `TArray<uint8> VarData` for `FNiagaraVariable`] [· int32 `Offset` for `...WithOffset`].
        "NiagaraVariable" | "NiagaraVariableBase" | "NiagaraVariableWithOffset" => {
            let var = read_fname(r, names)?;
            let ty = read_tagged(r, names)?;
            let mut props = vec![
                Property { name: "Name".into(), array_index: 0, value: Value::Name(var) },
                Property { name: "TypeDef".into(), array_index: 0, value: Value::Struct { ty: "NiagaraTypeDefinition".into(), props: ty } },
            ];
            match name {
                "NiagaraVariable" => {
                    let n = r.count(1)?;
                    let data = r.take(n)?.iter().map(|b| Value::Byte(*b)).collect();
                    props.push(Property { name: "VarData".into(), array_index: 0, value: Value::Array(data) });
                }
                "NiagaraVariableWithOffset" => props.push(Property { name: "Offset".into(), array_index: 0, value: Value::Int(r.i32()? as i64) }),
                _ => {}
            }
            Value::Struct { ty: name.to_owned(), props: Properties(props) }
        }
        // FRichCurveKey (WithSerializer): 3 enum bytes + 6 floats.
        "RichCurveKey" => {
            let (interp, tangent_mode, weight_mode) = (r.u8()?, r.u8()?, r.u8()?);
            let f = |n: &str, v: f32| Property { name: n.into(), array_index: 0, value: Value::Float(v) };
            let (time, value, arrive, arrive_w, leave, leave_w) = (r.f32()?, r.f32()?, r.f32()?, r.f32()?, r.f32()?, r.f32()?);
            let interp = ["RCIM_Linear", "RCIM_Constant", "RCIM_Cubic", "RCIM_None"].get(interp as usize).copied().unwrap_or("RCIM_Cubic");
            Value::Struct {
                ty: name.to_owned(),
                props: Properties(vec![
                    Property { name: "InterpMode".into(), array_index: 0, value: Value::Name(format!("ERichCurveInterpMode::{interp}")) },
                    Property { name: "TangentMode".into(), array_index: 0, value: Value::Byte(tangent_mode) },
                    Property { name: "TangentWeightMode".into(), array_index: 0, value: Value::Byte(weight_mode) },
                    f("Time", time),
                    f("Value", value),
                    f("ArriveTangent", arrive),
                    f("ArriveTangentWeight", arrive_w),
                    f("LeaveTangent", leave),
                    f("LeaveTangentWeight", leave_w),
                ]),
            }
        }
        // `FClothLODDataCommon::Serialize` (UE4.27, Chaos clothing): its tagged properties, then the
        // native LOD-transition skinning (`TransitionUpSkinData` / `TransitionDownSkinData`, arrays of
        // 64-byte `FMeshToMeshVertData`), which nothing here needs (`decode::cloth`).
        "ClothLODDataCommon" => {
            let props = read_tagged(r, names)?;
            for _ in 0..2 {
                let n = r.count(64)?;
                r.skip(n * 64)?;
            }
            Value::Struct { ty: name.to_owned(), props }
        }
        _ => Value::Struct { ty: name.to_owned(), props: read_tagged(r, names)? },
    })
}

fn skip_per_platform_map(r: &mut Reader, names: &[String], value_size: usize) -> Result<()> {
    let n = r.count(8 + value_size)?;
    for _ in 0..n {
        read_fname(r, names)?;
        r.skip(value_size)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(buf: &mut Vec<u8>, idx: i32) {
        buf.extend_from_slice(&idx.to_le_bytes());
        buf.extend_from_slice(&0i32.to_le_bytes());
    }

    #[test]
    fn float_bool_vector_array() {
        let names: Vec<String> =
            ["None", "Intensity", "FloatProperty", "bVisible", "BoolProperty", "RelativeLocation", "StructProperty", "Vector", "Arr", "ArrayProperty", "IntProperty"]
                .iter()
                .map(|s| s.to_string())
                .collect();
        let mut b = vec![];
        // Intensity = 2.5
        name(&mut b, 1);
        name(&mut b, 2);
        b.extend_from_slice(&4i32.to_le_bytes());
        b.extend_from_slice(&0i32.to_le_bytes());
        b.push(0);
        b.extend_from_slice(&2.5f32.to_le_bytes());
        // bVisible = true
        name(&mut b, 3);
        name(&mut b, 4);
        b.extend_from_slice(&0i32.to_le_bytes());
        b.extend_from_slice(&0i32.to_le_bytes());
        b.push(1);
        b.push(0);
        // RelativeLocation = (1,2,3)
        name(&mut b, 5);
        name(&mut b, 6);
        b.extend_from_slice(&12i32.to_le_bytes());
        b.extend_from_slice(&0i32.to_le_bytes());
        name(&mut b, 7);
        b.extend_from_slice(&[0u8; 16]);
        b.push(0);
        for f in [1f32, 2., 3.] {
            b.extend_from_slice(&f.to_le_bytes());
        }
        // Arr = [7, 8]
        name(&mut b, 8);
        name(&mut b, 9);
        b.extend_from_slice(&12i32.to_le_bytes());
        b.extend_from_slice(&0i32.to_le_bytes());
        name(&mut b, 10);
        b.push(0);
        b.extend_from_slice(&2i32.to_le_bytes());
        b.extend_from_slice(&7i32.to_le_bytes());
        b.extend_from_slice(&8i32.to_le_bytes());
        name(&mut b, 0);
        let mut r = Reader::new(&b);
        let p = read_tagged(&mut r, &names).unwrap();
        assert_eq!(p.f32("intensity"), Some(2.5));
        assert_eq!(p.bool("bVisible"), Some(true));
        assert_eq!(p.vector("RelativeLocation"), Some([1., 2., 3.]));
        assert_eq!(p.array("Arr").unwrap(), &[Value::Int(7), Value::Int(8)]);
        assert_eq!(p.i32("Intensity"), None, "strict typing");
        assert_eq!(r.remaining(), 0);
    }

    /// UE4.27 `FMaterialAttributesInput` is 36 bytes, same as `FExpressionInput` (no connected
    /// bitmask on disk): the Creator Kit's `lit`/`IceChunks` roots tag it with size 36.
    #[test]
    fn material_attributes_input_is_36_bytes() {
        let names: Vec<String> = ["None", "MaterialAttributes", "StructProperty", "MaterialAttributesInput"].iter().map(|s| s.to_string()).collect();
        let mut b = vec![];
        name(&mut b, 1);
        name(&mut b, 2);
        b.extend_from_slice(&36i32.to_le_bytes());
        b.extend_from_slice(&0i32.to_le_bytes());
        name(&mut b, 3);
        b.extend_from_slice(&[0u8; 16]);
        b.push(0);
        b.extend_from_slice(&13i32.to_le_bytes()); // Expression
        b.extend_from_slice(&0i32.to_le_bytes()); // OutputIndex
        name(&mut b, 0); // InputName
        b.extend_from_slice(&[0u8; 20]); // Mask + MaskR/G/B/A
        name(&mut b, 0);
        let mut r = Reader::new(&b);
        let p = read_tagged(&mut r, &names).unwrap();
        let Some(Value::Struct { props, .. }) = p.get("MaterialAttributes") else { panic!("{p:?}") };
        assert_eq!(props.object("Expression"), Some(13));
        assert_eq!(r.remaining(), 0);
    }

    /// Pre-`PinsStoreFName` packages (kit engine functions at ue4 504) store InputName as an
    /// FString: an empty one makes a 32-byte `ExpressionInput`.
    #[test]
    fn legacy_expression_input_fstring_name() {
        let names: Vec<String> = ["None", "A", "StructProperty", "ExpressionInput"].iter().map(|s| s.to_string()).collect();
        let mut b = vec![];
        name(&mut b, 1);
        name(&mut b, 2);
        b.extend_from_slice(&32i32.to_le_bytes());
        b.extend_from_slice(&0i32.to_le_bytes());
        name(&mut b, 3);
        b.extend_from_slice(&[0u8; 16]);
        b.push(0);
        b.extend_from_slice(&5i32.to_le_bytes());
        b.extend_from_slice(&1i32.to_le_bytes());
        b.extend_from_slice(&0i32.to_le_bytes()); // empty FString
        for m in [1i32, 1, 0, 0, 0] {
            b.extend_from_slice(&m.to_le_bytes());
        }
        name(&mut b, 0);
        let mut r = Reader::new(&b);
        let p = read_tagged(&mut r, &names).unwrap();
        let Some(Value::Struct { props, .. }) = p.get("A") else { panic!("{p:?}") };
        assert_eq!(props.object("Expression"), Some(5));
        assert_eq!(props.i32("OutputIndex"), Some(1));
        assert_eq!(props.array("Mask").unwrap()[1], Value::Int(1));
    }
}
