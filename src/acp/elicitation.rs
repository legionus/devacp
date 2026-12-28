// SPDX-License-Identifier: GPL-2.0-or-later

//! ACP Elicitation (`form` and `url` modes) domain types, strict schema parsing,
//! validation helpers, and wire outcome encoding.

use crate::sanitize::{sanitize_single_line, sanitize_terminal_text};
use crate::util::{truncate_chars, truncate_utf8_bytes};
use serde_json::{Map, Number, Value, json};
use std::collections::{BTreeMap, HashSet};

pub(crate) const MAX_ELICITATION_FIELDS: usize = 32;
pub(crate) const MAX_ELICITATION_ENUM_OPTIONS: usize = 64;
pub(crate) const MAX_ELICITATION_MESSAGE_CHARS: usize = 2048;
pub(crate) const MAX_ELICITATION_FIELD_LABEL_CHARS: usize = 128;
pub(crate) const MAX_ELICITATION_FIELD_DESC_CHARS: usize = 512;
pub(crate) const MAX_ELICITATION_STRING_VALUE_BYTES: usize = 8192;
pub(crate) const MAX_ELICITATION_URL_CHARS: usize = 2048;
pub(crate) const MAX_ELICITATION_ID_CHARS: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ElicitationOption {
    pub value: String,
    pub label: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ElicitationStringFormat {
    Email,
    Uri,
    Date,
    DateTime,
}

impl ElicitationStringFormat {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Email => "email",
            Self::Uri => "uri",
            Self::Date => "date",
            Self::DateTime => "date-time",
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "email" => Some(Self::Email),
            "uri" => Some(Self::Uri),
            "date" => Some(Self::Date),
            "date-time" => Some(Self::DateTime),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ElicitationFieldKind {
    Text {
        format: Option<ElicitationStringFormat>,
        min_length: Option<usize>,
        max_length: Option<usize>,
        default: Option<String>,
    },
    SingleSelect {
        options: Vec<ElicitationOption>,
        default: Option<String>,
    },
    Number {
        integer_only: bool,
        minimum: Option<f64>,
        maximum: Option<f64>,
        default: Option<f64>,
    },
    Boolean {
        default: Option<bool>,
    },
    MultiSelect {
        options: Vec<ElicitationOption>,
        min_items: Option<usize>,
        max_items: Option<usize>,
        default: Vec<String>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ElicitationField {
    pub name: String,
    pub title: String,
    pub description: Option<String>,
    pub required: bool,
    pub kind: ElicitationFieldKind,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ElicitationMode {
    Form {
        fields: Vec<ElicitationField>,
    },
    Url {
        elicitation_id: String,
        url: String,
        host_display: String,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ElicitationRequest {
    pub session_id: Option<String>,
    pub tool_call_id: Option<String>,
    pub request_id: Option<Value>,
    pub message: String,
    pub mode: ElicitationMode,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ElicitationValue {
    String(String),
    Number(f64),
    Integer(i64),
    Bool(bool),
    StringArray(Vec<String>),
}

impl ElicitationValue {
    pub(crate) fn to_json_value(&self) -> Value {
        match self {
            Self::String(s) => Value::String(s.clone()),
            Self::Number(n) => Number::from_f64(*n)
                .map(Value::Number)
                .unwrap_or(Value::Null),
            Self::Integer(i) => Value::Number((*i).into()),
            Self::Bool(b) => Value::Bool(*b),
            Self::StringArray(items) => {
                Value::Array(items.iter().cloned().map(Value::String).collect())
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ElicitationOutcome {
    Accept {
        content: Option<BTreeMap<String, ElicitationValue>>,
    },
    Decline,
    Cancel,
}

pub(crate) fn encode_elicitation_outcome(outcome: &ElicitationOutcome) -> Value {
    match outcome {
        ElicitationOutcome::Accept { content: Some(map) } => {
            let mut obj = Map::with_capacity(map.len());
            for (k, v) in map {
                obj.insert(k.clone(), v.to_json_value());
            }
            json!({
                "action": "accept",
                "content": Value::Object(obj),
            })
        }
        ElicitationOutcome::Accept { content: None } => json!({ "action": "accept" }),
        ElicitationOutcome::Decline => json!({ "action": "decline" }),
        ElicitationOutcome::Cancel => json!({ "action": "cancel" }),
    }
}

pub(crate) fn sanitize_elicitation_id(raw: &str) -> String {
    truncate_chars(sanitize_single_line(raw).trim(), MAX_ELICITATION_ID_CHARS)
}

fn parse_optional_scoped_id(obj: &Map<String, Value>, key: &str) -> Result<Option<String>, String> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let clean = sanitize_elicitation_id(s);
            Ok((!clean.is_empty()).then_some(clean))
        }
        Some(_) => Err(format!("'{key}' must be a string")),
    }
}

pub(crate) fn parse_elicitation_request(params: Value) -> Result<ElicitationRequest, String> {
    let obj = params
        .as_object()
        .ok_or_else(|| "params must be a JSON object".to_string())?;

    let mode_str = obj
        .get("mode")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing or non-string 'mode' (expected 'form' or 'url')".to_string())?;

    let raw_message = obj
        .get("message")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing or non-string 'message'".to_string())?;
    let message = truncate_chars(
        sanitize_terminal_text(raw_message).trim(),
        MAX_ELICITATION_MESSAGE_CHARS,
    );
    if message.is_empty() {
        return Err("'message' must not be empty".to_string());
    }

    let session_id = parse_optional_scoped_id(obj, "sessionId")?;
    let tool_call_id = parse_optional_scoped_id(obj, "toolCallId")?;
    let request_id = obj.get("requestId").filter(|v| !v.is_null()).cloned();

    let mode = match mode_str {
        "form" => {
            let schema = obj
                .get("requestedSchema")
                .and_then(Value::as_object)
                .ok_or_else(|| "form elicitation requires object 'requestedSchema'".to_string())?;
            let fields = parse_requested_schema(schema)?;
            ElicitationMode::Form { fields }
        }
        "url" => {
            let raw_id = obj
                .get("elicitationId")
                .and_then(Value::as_str)
                .ok_or_else(|| "url elicitation requires string 'elicitationId'".to_string())?;
            if raw_id.chars().any(char::is_control) {
                return Err("'elicitationId' must not contain control characters".to_string());
            }
            let raw_id_trim = raw_id.trim();
            if raw_id_trim.is_empty() {
                return Err("'elicitationId' must not be empty".to_string());
            }
            if raw_id_trim.chars().count() > MAX_ELICITATION_ID_CHARS {
                return Err(format!(
                    "'elicitationId' exceeds max length of {MAX_ELICITATION_ID_CHARS} characters"
                ));
            }
            let elicitation_id = sanitize_elicitation_id(raw_id_trim);

            let raw_url = obj
                .get("url")
                .and_then(Value::as_str)
                .ok_or_else(|| "url elicitation requires string 'url'".to_string())?;
            let host_display = validate_elicitation_url(raw_url)?;
            ElicitationMode::Url {
                elicitation_id,
                url: sanitize_single_line(raw_url),
                host_display,
            }
        }
        other => {
            let clean = truncate_chars(&sanitize_single_line(other), 32);
            return Err(format!(
                "unsupported elicitation mode '{clean}' (expected 'form' or 'url')"
            ));
        }
    };

    Ok(ElicitationRequest {
        session_id,
        tool_call_id,
        request_id,
        message,
        mode,
    })
}

pub(crate) fn validate_elicitation_url(raw: &str) -> Result<String, String> {
    if raw.is_empty() {
        return Err("'url' must not be empty".to_string());
    }
    if raw.chars().count() > MAX_ELICITATION_URL_CHARS {
        return Err(format!(
            "'url' exceeds max length of {MAX_ELICITATION_URL_CHARS} characters"
        ));
    }
    if raw.chars().any(|c| {
        c.is_control() || c.is_whitespace() || crate::sanitize::is_stripped_control_or_bidi(c)
    }) {
        return Err("'url' must not contain whitespace or control characters".to_string());
    }

    let rest = if let Some((scheme, after)) = raw.split_at_checked(8)
        && scheme.eq_ignore_ascii_case("https://")
    {
        after
    } else if let Some((scheme, after)) = raw.split_at_checked(7)
        && scheme.eq_ignore_ascii_case("http://")
    {
        after
    } else {
        return Err("'url' must use http:// or https:// scheme".to_string());
    };

    let authority = match rest.split_once(['/', '?', '#']) {
        Some((auth, _)) => auth,
        None => rest,
    };
    if authority.is_empty() {
        return Err("'url' must include a non-empty host".to_string());
    }
    if authority.contains('@') {
        return Err("'url' must not contain userinfo (@) in authority".to_string());
    }
    if authority.contains('\\') {
        return Err("'url' must not contain backslash ('\\') in authority".to_string());
    }

    let host_display = parse_authority_host_display(authority)?;
    Ok(sanitize_single_line(&host_display))
}

fn parse_authority_host_display(authority: &str) -> Result<String, String> {
    if let Some(after_open) = authority.strip_prefix('[') {
        let Some((ipv6, tail)) = after_open.split_once(']') else {
            return Err("'url' has unclosed IPv6 host bracket".to_string());
        };
        if ipv6.is_empty() {
            return Err("'url' has empty IPv6 host".to_string());
        }
        if tail.is_empty() {
            return Ok(format!("[{ipv6}]"));
        }
        let Some(port_str) = tail.strip_prefix(':') else {
            return Err("'url' has invalid authority suffix after IPv6 host".to_string());
        };
        validate_port(port_str)?;
        return Ok(format!("[{ipv6}]:{port_str}"));
    }

    if let Some((host, port_str)) = authority.split_once(':') {
        if host.is_empty() {
            return Err("'url' must include a non-empty host".to_string());
        }
        validate_port(port_str)?;
        if port_str.is_empty() {
            Ok(host.to_string())
        } else {
            Ok(format!("{host}:{port_str}"))
        }
    } else {
        Ok(authority.to_string())
    }
}

fn validate_port(port_str: &str) -> Result<(), String> {
    if port_str.is_empty() {
        return Ok(());
    }
    if !port_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err("'url' has non-numeric port".to_string());
    }
    let port: u16 = port_str
        .parse()
        .map_err(|_| "'url' has out-of-range port".to_string())?;
    if port == 0 {
        return Err("'url' port must be greater than 0".to_string());
    }
    Ok(())
}

fn parse_requested_schema(schema: &Map<String, Value>) -> Result<Vec<ElicitationField>, String> {
    if let Some(ty) = schema.get("type")
        && ty.as_str() != Some("object")
    {
        return Err("'requestedSchema.type' must be 'object'".to_string());
    }

    let props = match schema.get("properties") {
        None => return Ok(Vec::new()),
        Some(Value::Object(m)) => m,
        Some(_) => return Err("'requestedSchema.properties' must be an object".to_string()),
    };

    if props.len() > MAX_ELICITATION_FIELDS {
        return Err(format!(
            "form elicitation exceeds max field count ({MAX_ELICITATION_FIELDS})"
        ));
    }

    let mut required_set = HashSet::new();
    if let Some(req_val) = schema.get("required") {
        let arr = req_val
            .as_array()
            .ok_or_else(|| "'requestedSchema.required' must be an array of strings".to_string())?;
        for item in arr {
            let name = item
                .as_str()
                .ok_or_else(|| "'requestedSchema.required' entries must be strings".to_string())?;
            required_set.insert(name.to_string());
        }
    }

    let mut fields = Vec::with_capacity(props.len());
    for (name, prop_val) in props {
        if name.is_empty() || name.chars().count() > MAX_ELICITATION_FIELD_LABEL_CHARS {
            return Err(format!(
                "invalid form property name (must be 1..={MAX_ELICITATION_FIELD_LABEL_CHARS} chars)"
            ));
        }
        let prop = prop_val
            .as_object()
            .ok_or_else(|| format!("property '{name}' schema must be an object"))?;
        fields.push(parse_field(name, prop, required_set.contains(name))?);
    }
    Ok(fields)
}

fn parse_opt_usize(
    obj: &Map<String, Value>,
    key: &str,
    field: &str,
) -> Result<Option<usize>, String> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .map(Some)
            .ok_or_else(|| format!("field '{field}': '{key}' must be a non-negative integer")),
    }
}

fn parse_opt_finite_f64(
    obj: &Map<String, Value>,
    key: &str,
    field: &str,
) -> Result<Option<f64>, String> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let n = v
                .as_f64()
                .ok_or_else(|| format!("field '{field}': '{key}' must be a number"))?;
            if !n.is_finite() {
                return Err(format!("field '{field}': '{key}' must be finite"));
            }
            Ok(Some(n))
        }
    }
}

fn parse_titled_options(
    arr: &[Value],
    field: &str,
    keyword: &str,
) -> Result<Vec<ElicitationOption>, String> {
    if arr.is_empty() {
        return Err(format!("field '{field}': '{keyword}' must not be empty"));
    }
    if arr.len() > MAX_ELICITATION_ENUM_OPTIONS {
        return Err(format!(
            "field '{field}': '{keyword}' exceeds max options ({MAX_ELICITATION_ENUM_OPTIONS})"
        ));
    }
    let mut options = Vec::with_capacity(arr.len());
    for entry in arr {
        let obj = entry.as_object().ok_or_else(|| {
            format!("field '{field}': '{keyword}' entries must be objects with string 'const'")
        })?;
        let val = obj.get("const").and_then(Value::as_str).ok_or_else(|| {
            format!("field '{field}': '{keyword}' entries require string 'const'")
        })?;
        let raw_label = obj
            .get("title")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(val);
        let label = truncate_chars(
            sanitize_single_line(raw_label).trim(),
            MAX_ELICITATION_FIELD_LABEL_CHARS,
        );
        options.push(ElicitationOption {
            value: val.to_string(),
            label: if label.is_empty() {
                sanitize_single_line(val)
            } else {
                label
            },
        });
    }
    Ok(options)
}

fn parse_untitled_enum(
    arr: &[Value],
    enum_names: Option<&Value>,
    field: &str,
) -> Result<Vec<ElicitationOption>, String> {
    if arr.is_empty() {
        return Err(format!("field '{field}': 'enum' must not be empty"));
    }
    if arr.len() > MAX_ELICITATION_ENUM_OPTIONS {
        return Err(format!(
            "field '{field}': 'enum' exceeds max options ({MAX_ELICITATION_ENUM_OPTIONS})"
        ));
    }
    let labels_opt = match enum_names {
        None | Some(Value::Null) => None,
        Some(Value::Array(names)) if names.len() == arr.len() => {
            let mut parsed = Vec::with_capacity(names.len());
            for n in names {
                let s = n.as_str().ok_or_else(|| {
                    format!("field '{field}': 'enumNames' entries must be strings")
                })?;
                parsed.push(s);
            }
            Some(parsed)
        }
        Some(_) => None,
    };

    let mut options = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        let val = item
            .as_str()
            .ok_or_else(|| format!("field '{field}': 'enum' entries must be strings"))?;
        let raw_label = labels_opt
            .as_ref()
            .and_then(|l| l.get(idx).copied())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(val);
        let label = truncate_chars(
            sanitize_single_line(raw_label).trim(),
            MAX_ELICITATION_FIELD_LABEL_CHARS,
        );
        options.push(ElicitationOption {
            value: val.to_string(),
            label: if label.is_empty() {
                sanitize_single_line(val)
            } else {
                label
            },
        });
    }
    Ok(options)
}

fn parse_field(
    name: &str,
    prop: &Map<String, Value>,
    required: bool,
) -> Result<ElicitationField, String> {
    let raw_title = prop
        .get("title")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(name);
    let title = truncate_chars(
        sanitize_single_line(raw_title).trim(),
        MAX_ELICITATION_FIELD_LABEL_CHARS,
    );
    let title = if title.is_empty() {
        truncate_chars(
            &sanitize_single_line(name),
            MAX_ELICITATION_FIELD_LABEL_CHARS,
        )
    } else {
        title
    };

    let description = prop
        .get("description")
        .and_then(Value::as_str)
        .map(|s| {
            truncate_chars(
                sanitize_single_line(s).trim(),
                MAX_ELICITATION_FIELD_DESC_CHARS,
            )
        })
        .filter(|s| !s.is_empty());

    let ty = prop
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("field '{name}' is missing string 'type'"))?;

    let kind = match ty {
        "string" => parse_string_field(name, prop)?,
        "number" | "integer" => parse_number_field(name, prop, ty == "integer")?,
        "boolean" => ElicitationFieldKind::Boolean {
            default: prop.get("default").and_then(Value::as_bool),
        },
        "array" => parse_array_field(name, prop)?,
        other => {
            let clean = truncate_chars(&sanitize_single_line(other), 32);
            return Err(format!("field '{name}': unsupported schema type '{clean}'"));
        }
    };

    Ok(ElicitationField {
        name: name.to_string(),
        title,
        description,
        required,
        kind,
    })
}

fn parse_string_field(
    name: &str,
    prop: &Map<String, Value>,
) -> Result<ElicitationFieldKind, String> {
    if let Some(one_of) = prop.get("oneOf") {
        let arr = one_of
            .as_array()
            .ok_or_else(|| format!("field '{name}': 'oneOf' must be an array"))?;
        let options = parse_titled_options(arr, name, "oneOf")?;
        let default = prop
            .get("default")
            .and_then(Value::as_str)
            .filter(|d| options.iter().any(|o| o.value == *d))
            .map(ToOwned::to_owned);
        return Ok(ElicitationFieldKind::SingleSelect { options, default });
    }

    if let Some(enum_val) = prop.get("enum") {
        let arr = enum_val
            .as_array()
            .ok_or_else(|| format!("field '{name}': 'enum' must be an array"))?;
        let options = parse_untitled_enum(arr, prop.get("enumNames"), name)?;
        let default = prop
            .get("default")
            .and_then(Value::as_str)
            .filter(|d| options.iter().any(|o| o.value == *d))
            .map(ToOwned::to_owned);
        return Ok(ElicitationFieldKind::SingleSelect { options, default });
    }

    let format = prop
        .get("format")
        .and_then(Value::as_str)
        .and_then(ElicitationStringFormat::parse);
    let min_length = parse_opt_usize(prop, "minLength", name)?;
    let max_length = parse_opt_usize(prop, "maxLength", name)?;
    if let (Some(min), Some(max)) = (min_length, max_length)
        && min > max
    {
        return Err(format!(
            "field '{name}': minLength ({min}) exceeds maxLength ({max})"
        ));
    }
    let default = prop.get("default").and_then(Value::as_str).map(|s| {
        truncate_utf8_bytes(&sanitize_single_line(s), MAX_ELICITATION_STRING_VALUE_BYTES)
            .to_string()
    });
    Ok(ElicitationFieldKind::Text {
        format,
        min_length,
        max_length,
        default,
    })
}

fn parse_number_field(
    name: &str,
    prop: &Map<String, Value>,
    integer_only: bool,
) -> Result<ElicitationFieldKind, String> {
    let minimum = parse_opt_finite_f64(prop, "minimum", name)?;
    let maximum = parse_opt_finite_f64(prop, "maximum", name)?;
    if let (Some(min), Some(max)) = (minimum, maximum)
        && min > max
    {
        return Err(format!(
            "field '{name}': minimum ({min}) exceeds maximum ({max})"
        ));
    }
    let default = prop
        .get("default")
        .and_then(Value::as_f64)
        .filter(|n| n.is_finite());
    Ok(ElicitationFieldKind::Number {
        integer_only,
        minimum,
        maximum,
        default,
    })
}

fn parse_array_field(
    name: &str,
    prop: &Map<String, Value>,
) -> Result<ElicitationFieldKind, String> {
    let items = prop
        .get("items")
        .and_then(Value::as_object)
        .ok_or_else(|| format!("field '{name}': array field requires object 'items'"))?;

    let options = if let Some(any_of) = items.get("anyOf") {
        let arr = any_of
            .as_array()
            .ok_or_else(|| format!("field '{name}': 'items.anyOf' must be an array"))?;
        parse_titled_options(arr, name, "items.anyOf")?
    } else if let Some(enum_val) = items.get("enum") {
        let arr = enum_val
            .as_array()
            .ok_or_else(|| format!("field '{name}': 'items.enum' must be an array"))?;
        parse_untitled_enum(arr, items.get("enumNames"), name)?
    } else {
        return Err(format!(
            "field '{name}': array 'items' must define 'anyOf' or 'enum' of strings"
        ));
    };

    let min_items = parse_opt_usize(prop, "minItems", name)?;
    let max_items = parse_opt_usize(prop, "maxItems", name)?;
    if let (Some(min), Some(max)) = (min_items, max_items)
        && min > max
    {
        return Err(format!(
            "field '{name}': minItems ({min}) exceeds maxItems ({max})"
        ));
    }

    let valid_vals: HashSet<&str> = options.iter().map(|o| o.value.as_str()).collect();
    let default = prop
        .get("default")
        .and_then(Value::as_array)
        .map(|arr| {
            let mut seen = HashSet::new();
            arr.iter()
                .filter_map(Value::as_str)
                .filter(|v| valid_vals.contains(*v) && seen.insert(*v))
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default();

    Ok(ElicitationFieldKind::MultiSelect {
        options,
        min_items,
        max_items,
        default,
    })
}

fn is_leap_year(year: u32) -> bool {
    (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400)
}

fn parse_iso_date(s: &str) -> bool {
    let &[y0, y1, y2, y3, b'-', m0, m1, b'-', d0, d1] = s.as_bytes() else {
        return false;
    };
    let parse2 = |a: u8, b: u8| -> Option<u32> {
        Some((a as char).to_digit(10)? * 10 + (b as char).to_digit(10)?)
    };
    let Some(year) = parse2(y0, y1).and_then(|hi| Some(hi * 100 + parse2(y2, y3)?)) else {
        return false;
    };
    let (Some(month), Some(day)) = (parse2(m0, m1), parse2(d0, d1)) else {
        return false;
    };
    if !(1..=12).contains(&month) || day == 0 {
        return false;
    }
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => return false,
    };
    day <= max_day
}

fn parse_iso_datetime(s: &str) -> bool {
    let Some((date_part, rest)) = s.split_at_checked(10) else {
        return false;
    };
    if !parse_iso_date(date_part) {
        return false;
    }
    let Some(after_sep) = rest.strip_prefix('T').or_else(|| rest.strip_prefix('t')) else {
        return false;
    };
    let Some((time_core, mut tail)) = after_sep.split_at_checked(8) else {
        return false;
    };
    let &[h0, h1, b':', m0, m1, b':', s0, s1] = time_core.as_bytes() else {
        return false;
    };
    let parse2 = |a: u8, b: u8| -> Option<u32> {
        Some((a as char).to_digit(10)? * 10 + (b as char).to_digit(10)?)
    };
    let (Some(hh), Some(mm), Some(ss)) = (parse2(h0, h1), parse2(m0, m1), parse2(s0, s1)) else {
        return false;
    };
    if hh > 23 || mm > 59 || ss > 60 {
        return false;
    }
    if let Some(frac) = tail.strip_prefix('.') {
        let digits = frac.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digits == 0 {
            return false;
        }
        let Some(after_frac) = frac.get(digits..) else {
            return false;
        };
        tail = after_frac;
    }
    if tail == "Z" || tail == "z" {
        return true;
    }
    if let Some(tz) = tail.strip_prefix('+').or_else(|| tail.strip_prefix('-')) {
        let &[th0, th1, b':', tm0, tm1] = tz.as_bytes() else {
            return false;
        };
        let (Some(th), Some(tm)) = (parse2(th0, th1), parse2(tm0, tm1)) else {
            return false;
        };
        return th <= 23 && tm <= 59;
    }
    false
}

pub(crate) fn validate_string_format(
    format: ElicitationStringFormat,
    value: &str,
) -> Result<(), String> {
    match format {
        ElicitationStringFormat::Email => {
            if value.chars().any(char::is_whitespace) {
                return Err("must be a valid email address".to_string());
            }
            let Some((local, domain)) = value.split_once('@') else {
                return Err("must be a valid email address".to_string());
            };
            if local.is_empty()
                || domain.is_empty()
                || domain.contains('@')
                || !domain.contains('.')
                || domain.starts_with('.')
                || domain.ends_with('.')
            {
                return Err("must be a valid email address".to_string());
            }
            Ok(())
        }
        ElicitationStringFormat::Uri => {
            if value
                .chars()
                .any(|c| c.is_control() || c.is_ascii_whitespace())
            {
                return Err("must be a valid URI".to_string());
            }
            let Some((scheme, rest)) = value.split_once(':') else {
                return Err("must be a valid URI with a scheme".to_string());
            };
            let valid_scheme = scheme
                .bytes()
                .next()
                .is_some_and(|b| b.is_ascii_alphabetic())
                && scheme
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'));
            if !valid_scheme || rest.is_empty() {
                return Err("must be a valid URI".to_string());
            }
            Ok(())
        }
        ElicitationStringFormat::Date => {
            if parse_iso_date(value) {
                Ok(())
            } else {
                Err("must be a valid date (YYYY-MM-DD)".to_string())
            }
        }
        ElicitationStringFormat::DateTime => {
            if parse_iso_datetime(value) {
                Ok(())
            } else {
                Err("must be a valid ISO-8601 date-time (e.g. 2026-01-15T12:30:00Z)".to_string())
            }
        }
    }
}

pub(crate) fn validate_text_input(
    field: &ElicitationField,
    raw: &str,
) -> Result<Option<ElicitationValue>, String> {
    match &field.kind {
        ElicitationFieldKind::Text {
            format,
            min_length,
            max_length,
            ..
        } => {
            if raw.is_empty() {
                return if field.required {
                    Err(format!("'{}' is required", field.title))
                } else {
                    Ok(None)
                };
            }
            if raw.len() > MAX_ELICITATION_STRING_VALUE_BYTES {
                return Err(format!(
                    "'{}' exceeds max size of {MAX_ELICITATION_STRING_VALUE_BYTES} bytes",
                    field.title
                ));
            }
            let char_len = raw.chars().count();
            if let Some(min) = min_length
                && char_len < *min
            {
                return Err(format!(
                    "'{}' must be at least {min} characters",
                    field.title
                ));
            }
            if let Some(max) = max_length
                && char_len > *max
            {
                return Err(format!(
                    "'{}' must be at most {max} characters",
                    field.title
                ));
            }
            if let Some(fmt) = format {
                validate_string_format(*fmt, raw)
                    .map_err(|msg| format!("'{}' {msg}", field.title))?;
            }
            Ok(Some(ElicitationValue::String(raw.to_string())))
        }
        ElicitationFieldKind::Number {
            integer_only,
            minimum,
            maximum,
            ..
        } => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return if field.required {
                    Err(format!("'{}' is required", field.title))
                } else {
                    Ok(None)
                };
            }
            if *integer_only {
                let parsed: i64 = trimmed
                    .parse()
                    .map_err(|_| format!("'{}' must be a valid integer", field.title))?;
                let as_f64 = parsed as f64;
                if let Some(min) = minimum
                    && as_f64 < *min
                {
                    return Err(format!("'{}' must be >= {min}", field.title));
                }
                if let Some(max) = maximum
                    && as_f64 > *max
                {
                    return Err(format!("'{}' must be <= {max}", field.title));
                }
                Ok(Some(ElicitationValue::Integer(parsed)))
            } else {
                let parsed: f64 = trimmed
                    .parse()
                    .map_err(|_| format!("'{}' must be a valid number", field.title))?;
                if !parsed.is_finite() {
                    return Err(format!("'{}' must be a finite number", field.title));
                }
                if let Some(min) = minimum
                    && parsed < *min
                {
                    return Err(format!("'{}' must be >= {min}", field.title));
                }
                if let Some(max) = maximum
                    && parsed > *max
                {
                    return Err(format!("'{}' must be <= {max}", field.title));
                }
                Ok(Some(ElicitationValue::Number(parsed)))
            }
        }
        _ => Err(format!("'{}' is not a text or number field", field.title)),
    }
}

pub(crate) fn validate_single_select(
    field: &ElicitationField,
    selected: Option<usize>,
) -> Result<Option<ElicitationValue>, String> {
    let ElicitationFieldKind::SingleSelect { options, .. } = &field.kind else {
        return Err(format!("'{}' is not a single-select field", field.title));
    };
    match selected {
        None => {
            if field.required {
                Err(format!("'{}' requires a selection", field.title))
            } else {
                Ok(None)
            }
        }
        Some(idx) => {
            let opt = options
                .get(idx)
                .ok_or_else(|| format!("'{}' has invalid selection", field.title))?;
            Ok(Some(ElicitationValue::String(opt.value.clone())))
        }
    }
}

pub(crate) fn validate_multi_select(
    field: &ElicitationField,
    checked: &[bool],
) -> Result<Option<ElicitationValue>, String> {
    let ElicitationFieldKind::MultiSelect {
        options,
        min_items,
        max_items,
        ..
    } = &field.kind
    else {
        return Err(format!("'{}' is not a multi-select field", field.title));
    };
    let values: Vec<String> = options
        .iter()
        .enumerate()
        .filter(|(idx, _)| checked.get(*idx).copied().unwrap_or(false))
        .map(|(_, o)| o.value.clone())
        .collect();
    if values.is_empty() && !field.required && min_items.unwrap_or(0) == 0 {
        return Ok(None);
    }
    if let Some(min) = min_items
        && values.len() < *min
    {
        return Err(format!(
            "'{}' requires at least {min} selected item(s)",
            field.title
        ));
    }
    if field.required && values.is_empty() {
        return Err(format!(
            "'{}' requires at least 1 selected item",
            field.title
        ));
    }
    if let Some(max) = max_items
        && values.len() > *max
    {
        return Err(format!(
            "'{}' allows at most {max} selected item(s)",
            field.title
        ));
    }
    Ok(Some(ElicitationValue::StringArray(values)))
}

#[cfg(test)]
#[path = "../../tests/unit/acp_elicitation.rs"]
mod tests;
