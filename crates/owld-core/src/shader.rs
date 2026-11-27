//! Shader-pack loading and validation (P5).
//!
//! This module is deliberately pure: it reads `shader.toml`, validates every
//! declared parameter, and computes the WGSL uniform layout. It never touches
//! wgpu, a GPU, or a daemon. Unknown keys and unknown parameter types are hard
//! errors, matching the configuration rules in [`crate::config`].

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Shader-pack schema version supported by this build.
pub const SHADER_SCHEMA: u32 = 1;

/// Maximum number of user parameters in one pack.
pub const MAX_PARAMS: usize = 16;

/// Maximum length of a pack id.
pub const MAX_ID_LEN: usize = 64;

/// Maximum length of a parameter name.
pub const MAX_PARAM_NAME_LEN: usize = 64;

/// Inclusive bounds for an optional `fps_hint`.
pub const FPS_HINT_RANGE: std::ops::RangeInclusive<u32> = 1..=240;

/// Errors produced while loading or validating a shader pack.
///
/// Every variant is written to be shown verbatim: it names the file, field, or
/// parameter at fault.
#[derive(Debug, Error)]
pub enum ShaderError {
    /// `shader.toml` could not be read.
    #[error("cannot read shader pack `{path}`: {source}")]
    Io {
        /// Path that could not be read.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// The file is not valid TOML, or does not match the declared field types.
    #[error("invalid shader pack TOML: {0}")]
    Toml(String),

    /// The pack declares a schema version this build does not support.
    #[error(
        "unsupported shader schema {found}: this build supports schema {supported} \
         (see assets/shaders/aurora/shader.toml for the format)"
    )]
    UnsupportedSchema {
        /// Version found in the file.
        found: u32,
        /// Version supported by this build.
        supported: u32,
    },

    /// One or more validation rules failed. All problems are listed at once.
    #[error("shader pack validation failed ({} problem(s)):\n{}", .0.len(), format_problems(.0))]
    Invalid(Vec<String>),
}

fn format_problems(problems: &[String]) -> String {
    problems
        .iter()
        .map(|p| format!("  - {p}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// A validated shader pack.
#[derive(Debug, Clone, PartialEq)]
pub struct ShaderPack {
    /// Stable pack id, matching `[a-z0-9-]+`.
    pub id: String,
    /// Human-readable display name.
    pub name: String,
    /// Pack version string (free-form, e.g. `1.2.0`).
    pub version: String,
    /// Pack author.
    pub author: String,
    /// SPDX license expression or license name.
    pub license: String,
    /// WGSL fragment entry point, e.g. `fs_main`.
    pub entrypoint: String,
    /// Declared parameters, in declaration order (the uniform order).
    pub params: Vec<Param>,
    /// Default values keyed by parameter name, derived from [`Param::default`].
    pub defaults: BTreeMap<String, ParamValue>,
    /// Optional preferred frame rate for previews and defaults.
    pub fps_hint: Option<u32>,
    /// Optional preview image filename, relative to the pack directory.
    pub preview: Option<String>,
}

/// One declared shader parameter.
#[derive(Debug, Clone, PartialEq)]
pub struct Param {
    /// WGSL-safe parameter name, `[A-Za-z_][A-Za-z0-9_]*`.
    pub name: String,
    /// Declared type and validation range.
    pub ty: ParamType,
    /// Default value; always inside the declared range.
    pub default: ParamValue,
}

/// Supported parameter types and their validation ranges.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ParamType {
    /// Finite `f32` in the inclusive `min..=max` range.
    Float {
        /// Inclusive lower bound.
        min: f32,
        /// Inclusive upper bound.
        max: f32,
    },
    /// `i32` in the inclusive `min..=max` range.
    Int {
        /// Inclusive lower bound.
        min: i32,
        /// Inclusive upper bound.
        max: i32,
    },
    /// Boolean, stored as `u32` (0 or 1) in the uniform buffer.
    Bool,
    /// RGBA colour, four `f32` channels in `0.0..=1.0`.
    Color,
    /// Two `f32` components with optional per-component bounds.
    Vec2 {
        /// Optional inclusive per-component lower bounds.
        min: Option<[f32; 2]>,
        /// Optional inclusive per-component upper bounds.
        max: Option<[f32; 2]>,
    },
}

impl ParamType {
    /// Size in bytes when placed in a WGSL uniform struct.
    pub fn size(self) -> u32 {
        match self {
            Self::Float { .. } | Self::Int { .. } | Self::Bool => 4,
            Self::Vec2 { .. } => 8,
            Self::Color => 16,
        }
    }

    /// Required alignment in bytes for a WGSL uniform struct.
    pub fn alignment(self) -> u32 {
        match self {
            Self::Float { .. } | Self::Int { .. } | Self::Bool => 4,
            Self::Vec2 { .. } => 8,
            Self::Color => 16,
        }
    }
}

/// A parameter's default value, normalised to its uniform representation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "lowercase")]
pub enum ParamValue {
    /// `f32` parameter.
    Float(f32),
    /// `i32` parameter.
    Int(i32),
    /// Boolean parameter (`true` becomes `1u`, `false` `0u`).
    Bool(bool),
    /// RGBA colour parameter.
    Color([f32; 4]),
    /// Two-component vector parameter.
    Vec2([f32; 2]),
}

/// One field in a generated WGSL uniform struct.
#[derive(Debug, Clone, PartialEq)]
pub struct UniformField {
    /// Parameter name, used as the struct member name.
    pub name: String,
    /// Declared type and validation range.
    pub ty: ParamType,
    /// Byte offset from the start of the struct.
    pub offset: u32,
    /// Field size in bytes.
    pub size: u32,
}

/// Generated WGSL uniform layout for a pack's parameters.
#[derive(Debug, Clone, PartialEq)]
pub struct UniformLayout {
    /// Fields in declaration order.
    pub fields: Vec<UniformField>,
    /// Total struct size, padded to 16 bytes (0 for a pack with no parameters).
    pub size: u32,
}

impl ShaderPack {
    /// Parse and validate a pack from `shader.toml` text.
    ///
    /// The schema is validated first (an unsupported schema is its own error);
    /// then every field is validated, with all problems returned together as
    /// [`ShaderError::Invalid`].
    pub fn from_toml_str(text: &str) -> Result<Self, ShaderError> {
        let raw: RawPack = toml::from_str(text).map_err(|e| ShaderError::Toml(e.to_string()))?;

        if raw.schema != SHADER_SCHEMA {
            return Err(ShaderError::UnsupportedSchema {
                found: raw.schema,
                supported: SHADER_SCHEMA,
            });
        }

        let mut problems = Vec::new();

        validate_id(&raw.id, &mut problems);
        validate_text("name", &raw.name, &mut problems);
        validate_text("version", &raw.version, &mut problems);
        validate_text("author", &raw.author, &mut problems);
        validate_text("license", &raw.license, &mut problems);
        validate_text("entrypoint", &raw.entrypoint, &mut problems);

        if let Some(fps) = raw.fps_hint {
            if !FPS_HINT_RANGE.contains(&fps) {
                problems.push(format!(
                    "`fps_hint` must be in {}..={} (got {fps})",
                    FPS_HINT_RANGE.start(),
                    FPS_HINT_RANGE.end()
                ));
            }
        }
        if let Some(preview) = &raw.preview {
            if preview.trim().is_empty() {
                problems.push("`preview` must not be empty when present".to_string());
            }
        }
        if raw.params.len() > MAX_PARAMS {
            problems.push(format!(
                "a pack may declare at most {MAX_PARAMS} parameters (found {})",
                raw.params.len()
            ));
        }

        let mut params = Vec::with_capacity(raw.params.len());
        let mut names = BTreeSet::new();
        for (index, raw_param) in raw.params.iter().enumerate() {
            let label = if raw_param.name.is_empty() {
                format!("params[{index}]")
            } else {
                format!("param `{}`", raw_param.name)
            };
            validate_param_name(&raw_param.name, &label, &mut problems);
            if !raw_param.name.is_empty() && !names.insert(raw_param.name.clone()) {
                problems.push(format!("duplicate parameter name `{}`", raw_param.name));
            }
            if let Some(param) = convert_param(raw_param, &label, &mut problems) {
                params.push(param);
            }
        }

        if !problems.is_empty() {
            return Err(ShaderError::Invalid(problems));
        }

        let defaults = params
            .iter()
            .map(|p| (p.name.clone(), p.default.clone()))
            .collect();

        Ok(Self {
            id: raw.id,
            name: raw.name,
            version: raw.version,
            author: raw.author,
            license: raw.license,
            entrypoint: raw.entrypoint,
            params,
            defaults,
            fps_hint: raw.fps_hint,
            preview: raw.preview,
        })
    }

    /// Load `path/shader.toml` from a pack directory.
    pub fn load_dir(path: &Path) -> Result<Self, ShaderError> {
        let file = path.join("shader.toml");
        let text = std::fs::read_to_string(&file)
            .map_err(|source| ShaderError::Io { path: file, source })?;
        Self::from_toml_str(&text)
    }

    /// Compute the WGSL uniform layout for this pack's parameters.
    ///
    /// Offsets follow std140-style rules: `f32`/`i32`/`bool` are 4-byte
    /// aligned, `vec2` is 8-byte aligned, and `vec4`/colour is 16-byte aligned.
    /// The total size is rounded up to a multiple of 16.
    pub fn uniform_layout(&self) -> UniformLayout {
        let mut fields = Vec::with_capacity(self.params.len());
        let mut offset = 0u32;
        for param in &self.params {
            let alignment = param.ty.alignment();
            offset = align_up(offset, alignment);
            fields.push(UniformField {
                name: param.name.clone(),
                ty: param.ty,
                offset,
                size: param.ty.size(),
            });
            offset += param.ty.size();
        }
        UniformLayout {
            fields,
            size: align_up(offset, 16),
        }
    }

    /// Look up a declared parameter by name.
    pub fn param(&self, name: &str) -> Option<&Param> {
        self.params.iter().find(|param| param.name == name)
    }

    /// Validate a complete set of values against this pack's declarations.
    ///
    /// Every declared parameter must be present, no undeclared names are
    /// allowed, and each value must have the declared type and be in range.
    /// This is the same check the renderer performs before uploading, exposed
    /// so the daemon can reject bad IPC input without compiling a pipeline.
    pub fn validate_values(
        &self,
        values: &BTreeMap<String, ParamValue>,
    ) -> Result<(), ShaderError> {
        let mut problems = Vec::new();
        for param in &self.params {
            match values.get(&param.name) {
                Some(value) => validate_param_value(param, value, &mut problems),
                None => problems.push(format!("`{}`: missing value", param.name)),
            }
        }
        for name in values.keys() {
            if !self.params.iter().any(|param| param.name == *name) {
                problems.push(format!("`{name}`: unknown parameter"));
            }
        }
        if problems.is_empty() {
            Ok(())
        } else {
            Err(ShaderError::Invalid(problems))
        }
    }
}

fn validate_param_value(param: &Param, value: &ParamValue, problems: &mut Vec<String>) {
    let name = &param.name;
    match (param.ty, value) {
        (ParamType::Float { min, max }, ParamValue::Float(v)) => {
            if !v.is_finite() || *v < min || *v > max {
                problems.push(format!(
                    "`{name}`: {v} is outside {min}..={max} or not finite"
                ));
            }
        }
        (ParamType::Int { min, max }, ParamValue::Int(v)) => {
            if *v < min || *v > max {
                problems.push(format!("`{name}`: {v} is outside {min}..={max}"));
            }
        }
        (ParamType::Bool, ParamValue::Bool(_)) => {}
        (ParamType::Color, ParamValue::Color(rgba)) => {
            if rgba
                .iter()
                .any(|c| !c.is_finite() || !(0.0..=1.0).contains(c))
            {
                problems.push(format!(
                    "`{name}`: colour channels must be finite and within 0.0..=1.0"
                ));
            }
        }
        (ParamType::Vec2 { min, max }, ParamValue::Vec2(v)) => {
            for i in 0..2 {
                if !v[i].is_finite() {
                    problems.push(format!("`{name}`: component {i} must be finite"));
                } else if min.is_some_and(|min| v[i] < min[i])
                    || max.is_some_and(|max| v[i] > max[i])
                {
                    problems.push(format!("`{name}`: component {i} is out of range"));
                }
            }
        }
        _ => problems.push(format!("`{name}`: value has the wrong type")),
    }
}

fn align_up(value: u32, alignment: u32) -> u32 {
    debug_assert!(alignment.is_power_of_two());
    (value + alignment - 1) & !(alignment - 1)
}

fn validate_id(id: &str, problems: &mut Vec<String>) {
    if id.is_empty() {
        problems.push("`id` must not be empty".to_string());
        return;
    }
    if id.len() > MAX_ID_LEN {
        problems.push(format!(
            "`id` must be at most {MAX_ID_LEN} bytes (found {})",
            id.len()
        ));
    }
    if !id
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        problems.push(format!(
            "`id` must match [a-z0-9-]+ (found `{id}`) — use lowercase letters, digits, or `-`"
        ));
    }
}

fn validate_text(field: &str, value: &str, problems: &mut Vec<String>) {
    if value.trim().is_empty() {
        problems.push(format!("`{field}` must not be empty"));
    }
}

fn validate_param_name(name: &str, label: &str, problems: &mut Vec<String>) {
    if name.is_empty() {
        problems.push(format!("{label}: `name` must not be empty"));
        return;
    }
    if name.len() > MAX_PARAM_NAME_LEN {
        problems.push(format!(
            "{label}: `name` must be at most {MAX_PARAM_NAME_LEN} bytes"
        ));
    }
    let mut chars = name.chars();
    let first_ok = chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
    let rest_ok = chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !first_ok || !rest_ok {
        problems.push(format!("{label}: `name` must match [A-Za-z_][A-Za-z0-9_]*"));
    }
}

fn convert_param(raw: &RawParam, label: &str, problems: &mut Vec<String>) -> Option<Param> {
    let (ty, default) = match raw.ty.as_str() {
        "float" => convert_float(raw, label, problems)?,
        "int" => convert_int(raw, label, problems)?,
        "bool" => convert_bool(raw, label, problems)?,
        "color" => convert_color(raw, label, problems)?,
        "vec2" => convert_vec2(raw, label, problems)?,
        other => {
            problems.push(format!(
                "{label}: unknown type `{other}` (expected float, int, bool, color, or vec2)"
            ));
            return None;
        }
    };
    Some(Param {
        name: raw.name.clone(),
        ty,
        default,
    })
}

fn number_f32(value: &toml::Value, label: &str, problems: &mut Vec<String>) -> Option<f32> {
    let number = match value {
        toml::Value::Integer(i) => *i as f64,
        toml::Value::Float(f) => *f,
        _ => {
            problems.push(format!("{label} must be a number"));
            return None;
        }
    };
    let number = number as f32;
    if !number.is_finite() {
        problems.push(format!("{label} must be finite"));
        return None;
    }
    Some(number)
}

fn integer_i32(value: &toml::Value, label: &str, problems: &mut Vec<String>) -> Option<i32> {
    let Some(value) = value.as_integer() else {
        problems.push(format!("{label} must be an integer"));
        return None;
    };
    i32::try_from(value).ok().or_else(|| {
        problems.push(format!("{label} must fit in a signed 32-bit integer"));
        None
    })
}

fn convert_float(
    raw: &RawParam,
    label: &str,
    problems: &mut Vec<String>,
) -> Option<(ParamType, ParamValue)> {
    let min = match &raw.min {
        Some(v) => number_f32(v, &format!("{label}: `min`"), problems),
        None => {
            problems.push(format!("{label}: float needs `min`"));
            None
        }
    };
    let max = match &raw.max {
        Some(v) => number_f32(v, &format!("{label}: `max`"), problems),
        None => {
            problems.push(format!("{label}: float needs `max`"));
            None
        }
    };
    let default = number_f32(&raw.default, &format!("{label}: `default`"), problems);

    let (Some(min), Some(max), Some(default)) = (min, max, default) else {
        return None;
    };
    if min >= max {
        problems.push(format!(
            "{label}: `min` ({min}) must be less than `max` ({max})"
        ));
        return None;
    }
    if default < min || default > max {
        problems.push(format!(
            "{label}: `default` ({default}) must be within {min}..={max}"
        ));
        return None;
    }
    Some((ParamType::Float { min, max }, ParamValue::Float(default)))
}

fn convert_int(
    raw: &RawParam,
    label: &str,
    problems: &mut Vec<String>,
) -> Option<(ParamType, ParamValue)> {
    let min = match &raw.min {
        Some(v) => integer_i32(v, &format!("{label}: `min`"), problems),
        None => {
            problems.push(format!("{label}: int needs `min`"));
            None
        }
    };
    let max = match &raw.max {
        Some(v) => integer_i32(v, &format!("{label}: `max`"), problems),
        None => {
            problems.push(format!("{label}: int needs `max`"));
            None
        }
    };
    let default = integer_i32(&raw.default, &format!("{label}: `default`"), problems);

    let (Some(min), Some(max), Some(default)) = (min, max, default) else {
        return None;
    };
    if min >= max {
        problems.push(format!(
            "{label}: `min` ({min}) must be less than `max` ({max})"
        ));
        return None;
    }
    if default < min || default > max {
        problems.push(format!(
            "{label}: `default` ({default}) must be within {min}..={max}"
        ));
        return None;
    }
    Some((ParamType::Int { min, max }, ParamValue::Int(default)))
}

fn convert_bool(
    raw: &RawParam,
    label: &str,
    problems: &mut Vec<String>,
) -> Option<(ParamType, ParamValue)> {
    if raw.min.is_some() || raw.max.is_some() {
        problems.push(format!("{label}: bool does not take `min` or `max`"));
        return None;
    }
    let Some(default) = raw.default.as_bool() else {
        problems.push(format!("{label}: `default` must be a boolean"));
        return None;
    };
    Some((ParamType::Bool, ParamValue::Bool(default)))
}

fn convert_color(
    raw: &RawParam,
    label: &str,
    problems: &mut Vec<String>,
) -> Option<(ParamType, ParamValue)> {
    if raw.min.is_some() || raw.max.is_some() {
        problems.push(format!("{label}: color does not take `min` or `max`"));
        return None;
    }
    let value = float_array4(&raw.default, &format!("{label}: `default`"), problems)?;
    if value.iter().any(|c| !(0.0..=1.0).contains(c)) {
        problems.push(format!(
            "{label}: each colour channel must be within 0.0..=1.0"
        ));
        return None;
    }
    Some((ParamType::Color, ParamValue::Color(value)))
}

fn float_array4(value: &toml::Value, label: &str, problems: &mut Vec<String>) -> Option<[f32; 4]> {
    let Some(items) = value.as_array() else {
        problems.push(format!("{label} must be an array of four numbers"));
        return None;
    };
    if items.len() != 4 {
        problems.push(format!(
            "{label} must have exactly four components (found {})",
            items.len()
        ));
        return None;
    }
    let mut out = [0.0f32; 4];
    for (index, item) in items.iter().enumerate() {
        if let Some(number) = number_f32(item, &format!("{label}[{index}]"), problems) {
            out[index] = number;
        }
    }
    Some(out)
}

fn float_array2(value: &toml::Value, label: &str, problems: &mut Vec<String>) -> Option<[f32; 2]> {
    let Some(items) = value.as_array() else {
        problems.push(format!("{label} must be an array of two numbers"));
        return None;
    };
    if items.len() != 2 {
        problems.push(format!(
            "{label} must have exactly two components (found {})",
            items.len()
        ));
        return None;
    }
    let mut out = [0.0f32; 2];
    for (index, item) in items.iter().enumerate() {
        if let Some(number) = number_f32(item, &format!("{label}[{index}]"), problems) {
            out[index] = number;
        }
    }
    Some(out)
}

fn convert_vec2(
    raw: &RawParam,
    label: &str,
    problems: &mut Vec<String>,
) -> Option<(ParamType, ParamValue)> {
    let default = float_array2(&raw.default, &format!("{label}: `default`"), problems)?;
    let min = raw
        .min
        .as_ref()
        .and_then(|v| float_array2(v, &format!("{label}: `min`"), problems));
    let max = raw
        .max
        .as_ref()
        .and_then(|v| float_array2(v, &format!("{label}: `max`"), problems));

    let mut ok = true;
    if let Some(min) = min {
        for (component, bound) in min.iter().enumerate() {
            if default[component] < *bound {
                problems.push(format!(
                    "{label}: component {component} default ({}) is below `min` ({bound})",
                    default[component]
                ));
                ok = false;
            }
        }
        if let Some(max) = max {
            for (component, bound) in max.iter().enumerate() {
                if min[component] > *bound {
                    problems.push(format!(
                        "{label}: component {component} `min` ({}) is above `max` ({bound})",
                        min[component]
                    ));
                    ok = false;
                }
            }
        }
    }
    if let Some(max) = max {
        for (component, bound) in max.iter().enumerate() {
            if default[component] > *bound {
                problems.push(format!(
                    "{label}: component {component} default ({}) is above `max` ({bound})",
                    default[component]
                ));
                ok = false;
            }
        }
    }
    if !ok {
        return None;
    }
    Some((ParamType::Vec2 { min, max }, ParamValue::Vec2(default)))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPack {
    schema: u32,
    id: String,
    name: String,
    version: String,
    author: String,
    license: String,
    entrypoint: String,
    #[serde(default)]
    params: Vec<RawParam>,
    #[serde(default)]
    fps_hint: Option<u32>,
    #[serde(default)]
    preview: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawParam {
    name: String,
    #[serde(rename = "type")]
    ty: String,
    #[serde(default)]
    min: Option<toml::Value>,
    #[serde(default)]
    max: Option<toml::Value>,
    default: toml::Value,
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINIMAL: &str = r#"
schema = 1
id = "aurora"
name = "Aurora"
version = "1.0.0"
author = "OWLD contributors"
license = "MIT"
entrypoint = "fs_main"
"#;

    fn pack_with_param(param: &str) -> String {
        format!("{MINIMAL}\n[[params]]\n{param}\n")
    }

    fn mixed_pack() -> String {
        format!(
            "{MINIMAL}
[[params]]
name = \"speed\"
type = \"float\"
min = 0.0
max = 4.0
default = 1.0

[[params]]
name = \"offset\"
type = \"vec2\"
default = [0.0, 0.0]

[[params]]
name = \"tint\"
type = \"color\"
default = [0.2, 0.4, 0.6, 1.0]

[[params]]
name = \"enabled\"
type = \"bool\"
default = true

[[params]]
name = \"count\"
type = \"int\"
min = 1
max = 8
default = 4
"
        )
    }

    #[test]
    fn a_minimal_pack_loads_and_derives_defaults() {
        let pack = ShaderPack::from_toml_str(MINIMAL).expect("minimal pack");
        assert_eq!(pack.id, "aurora");
        assert_eq!(pack.entrypoint, "fs_main");
        assert!(pack.params.is_empty());
        assert!(pack.defaults.is_empty());
        assert_eq!(pack.uniform_layout().size, 0);
    }

    #[test]
    fn all_parameter_types_load_and_map_to_the_uniform_layout() {
        let pack = ShaderPack::from_toml_str(&mixed_pack()).expect("mixed pack");
        assert_eq!(pack.params.len(), 5);
        assert_eq!(pack.defaults["count"], ParamValue::Int(4));
        assert_eq!(
            pack.defaults["tint"],
            ParamValue::Color([0.2, 0.4, 0.6, 1.0])
        );

        let layout = pack.uniform_layout();
        let offsets: Vec<u32> = layout.fields.iter().map(|f| f.offset).collect();
        assert_eq!(offsets, vec![0, 8, 16, 32, 36]);
        assert_eq!(layout.fields[3].size, 4);
        assert_eq!(layout.size, 48);
    }

    #[test]
    fn defaults_outside_their_range_are_refused() {
        let text = pack_with_param(
            "name = \"speed\"\ntype = \"float\"\nmin = 0.0\nmax = 1.0\ndefault = 2.0",
        );
        let error = ShaderPack::from_toml_str(&text).unwrap_err();
        let ShaderError::Invalid(problems) = error else {
            panic!("expected Invalid");
        };
        assert!(problems.iter().any(|p| p.contains("must be within 0..=1")));

        let text =
            pack_with_param("name = \"count\"\ntype = \"int\"\nmin = 1\nmax = 3\ndefault = 4");
        let error = ShaderPack::from_toml_str(&text).unwrap_err();
        assert!(error.to_string().contains("must be within 1..=3"));
    }

    #[test]
    fn nan_and_infinity_are_refused() {
        for bad in ["nan", "inf", "-inf"] {
            let text = pack_with_param(&format!(
                "name = \"speed\"\ntype = \"float\"\nmin = 0.0\nmax = 1.0\ndefault = {bad}"
            ));
            let error = ShaderPack::from_toml_str(&text).unwrap_err();
            assert!(
                error.to_string().contains("must be finite"),
                "{bad}: {error}"
            );
        }
    }

    #[test]
    fn an_unknown_field_is_a_toml_error() {
        let text = format!("{MINIMAL}\nbogus = true\n");
        assert!(matches!(
            ShaderPack::from_toml_str(&text).unwrap_err(),
            ShaderError::Toml(_)
        ));

        let text = pack_with_param(
            "name = \"speed\"\ntype = \"float\"\nmin = 0.0\nmax = 1.0\ndefault = 0.5\nunit = \"x\"",
        );
        assert!(matches!(
            ShaderPack::from_toml_str(&text).unwrap_err(),
            ShaderError::Toml(_)
        ));
    }

    #[test]
    fn duplicate_parameter_names_are_refused() {
        let text = format!(
            "{MINIMAL}
[[params]]
name = \"speed\"
type = \"bool\"
default = true

[[params]]
name = \"speed\"
type = \"bool\"
default = false
"
        );
        let error = ShaderPack::from_toml_str(&text).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("duplicate parameter name `speed`")
        );
    }

    #[test]
    fn pack_ids_must_match_the_strict_charset() {
        for bad in ["", "Aurora", "aurora_1", "aurora pack", "aurora!"] {
            let text = MINIMAL.replace("id = \"aurora\"", &format!("id = \"{bad}\""));
            let error = ShaderPack::from_toml_str(&text).unwrap_err();
            assert!(
                error.to_string().contains("`id` must"),
                "id {bad:?}: {error}"
            );
        }
    }

    #[test]
    fn missing_files_report_the_shader_toml_path() {
        let dir = tempfile::tempdir().expect("tempdir");
        let error = ShaderPack::load_dir(dir.path()).unwrap_err();
        match error {
            ShaderError::Io { path, .. } => {
                assert_eq!(path, dir.path().join("shader.toml"));
            }
            other => panic!("expected Io, got {other}"),
        }
    }

    #[test]
    fn a_pack_over_the_parameter_limit_is_refused() {
        let mut text = MINIMAL.to_string();
        for index in 0..=MAX_PARAMS {
            text.push_str(&format!(
                "\n[[params]]\nname = \"p{index}\"\ntype = \"bool\"\ndefault = true\n"
            ));
        }
        let error = ShaderPack::from_toml_str(&text).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("at most 16 parameters (found 17)")
        );
    }

    #[test]
    fn an_unsupported_schema_is_its_own_error() {
        let text = MINIMAL.replace("schema = 1", "schema = 2");
        assert!(matches!(
            ShaderPack::from_toml_str(&text).unwrap_err(),
            ShaderError::UnsupportedSchema {
                found: 2,
                supported: SHADER_SCHEMA
            }
        ));
    }

    #[test]
    fn empty_required_text_and_entrypoint_are_refused() {
        let text = MINIMAL.replace("entrypoint = \"fs_main\"", "entrypoint = \"  \"");
        let error = ShaderPack::from_toml_str(&text).unwrap_err();
        assert!(error.to_string().contains("`entrypoint` must not be empty"));

        let text = MINIMAL.replace("author = \"OWLD contributors\"", "author = \"\"");
        let error = ShaderPack::from_toml_str(&text).unwrap_err();
        assert!(error.to_string().contains("`author` must not be empty"));
    }

    #[test]
    fn unknown_parameter_types_are_refused() {
        let text = pack_with_param("name = \"mode\"\ntype = \"select\"\ndefault = 0");
        let error = ShaderPack::from_toml_str(&text).unwrap_err();
        assert!(error.to_string().contains("unknown type `select`"));
    }

    #[test]
    fn colour_channels_are_bounded() {
        let text =
            pack_with_param("name = \"tint\"\ntype = \"color\"\ndefault = [1.2, 0.0, 0.0, 1.0]");
        let error = ShaderPack::from_toml_str(&text).unwrap_err();
        assert!(error.to_string().contains("colour channel"));
    }

    #[test]
    fn vec2_bounds_are_enforced_component_wise() {
        let text = pack_with_param(
            "name = \"offset\"\ntype = \"vec2\"\ndefault = [0.0, 3.0]\nmax = [1.0, 2.0]",
        );
        let error = ShaderPack::from_toml_str(&text).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("component 1 default (3) is above `max` (2)")
        );
    }

    #[test]
    fn sixteen_parameters_fill_the_bounded_struct_exactly() {
        let mut text = MINIMAL.to_string();
        for index in 0..MAX_PARAMS {
            text.push_str(&format!(
                "\n[[params]]\nname = \"p{index}\"\ntype = \"float\"\nmin = 0.0\nmax = 1.0\ndefault = 0.5\n"
            ));
        }
        let pack = ShaderPack::from_toml_str(&text).expect("16 params");
        let layout = pack.uniform_layout();
        assert_eq!(layout.fields.len(), 16);
        assert_eq!(layout.fields[15].offset, 60);
        assert_eq!(layout.size, 64);
    }

    #[test]
    fn booleans_and_colours_reject_range_fields() {
        let bool_text =
            pack_with_param("name = \"enabled\"\ntype = \"bool\"\ndefault = true\nmin = 0");
        let error = ShaderPack::from_toml_str(&bool_text).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("bool does not take `min` or `max`")
        );

        let colour_text = pack_with_param(
            "name = \"tint\"\ntype = \"color\"\ndefault = [1.0, 1.0, 1.0, 1.0]\nmax = [1.0, 1.0, 1.0, 1.0]",
        );
        let error = ShaderPack::from_toml_str(&colour_text).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("color does not take `min` or `max`")
        );
    }

    #[test]
    fn padding_matches_std140_boundaries() {
        for (count, expected) in [(1usize, 16u32), (2, 16), (3, 16), (4, 16), (5, 32)] {
            let mut text = MINIMAL.to_string();
            for index in 0..count {
                text.push_str(&format!(
                    "\n[[params]]\nname = \"f{index}\"\ntype = \"float\"\nmin = 0.0\nmax = 1.0\ndefault = 0.5\n"
                ));
            }
            let pack = ShaderPack::from_toml_str(&text).expect("floats");
            assert_eq!(pack.uniform_layout().size, expected, "{count} floats");
        }
    }
}
