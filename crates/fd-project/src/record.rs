//! The records of `annotations.jsonl`: one JSON object per line, one subject (what it is about,
//! by a stable identity) and its properties. `docs/reference/PROJECT.md` has the schema; this module reads
//! a line into a [`Record`] (reporting every mistake with its column) and writes a record back in
//! the canonical form `compact` and `annotate` use.

use std::fmt;

use crate::json::{self, Json};

/// What a record is about. Functions, instructions and globals by address; a parameter by its
/// function and position; a stack local by its function and frame offset; a structure field by
/// the structure's name and the offset.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Subject {
    Func(u64),
    /// A machine instruction: its comment prints above the statement that carries its address.
    Line(u64),
    Global(u64),
    /// Parameter `index` (1-based, the `a<index>` of the text) of the function at `func`.
    Param {
        func: u64,
        index: u32,
    },
    /// The stack object at `offset` from the stack pointer at entry (`local_18` is -0x18).
    Frame {
        func: u64,
        offset: i64,
    },
    Field {
        record: String,
        offset: u64,
    },
}

impl Subject {
    /// The function whose identity the subject depends on (for fingerprints).
    pub fn function(&self) -> Option<u64> {
        match *self {
            Subject::Func(f) | Subject::Param { func: f, .. } | Subject::Frame { func: f, .. } => Some(f),
            _ => None,
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Subject::Func(_) => "func",
            Subject::Line(_) => "line",
            Subject::Global(_) => "global",
            Subject::Param { .. } | Subject::Frame { .. } => "local",
            Subject::Field { .. } => "field",
        }
    }

    /// The properties a subject of this kind takes.
    pub fn props(&self) -> &'static [Prop] {
        match self {
            Subject::Func(_) => &[Prop::Name, Prop::Sig, Prop::Comment],
            Subject::Line(_) => &[Prop::Comment],
            Subject::Global(_) => &[Prop::Name, Prop::Type, Prop::Comment],
            Subject::Param { .. } => &[Prop::Name, Prop::Type],
            Subject::Frame { .. } => &[Prop::Name],
            Subject::Field { .. } => &[Prop::Name, Prop::Type, Prop::Comment],
        }
    }
}

impl fmt::Display for Subject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Subject::Func(a) => write!(f, "function {a:#x}"),
            Subject::Line(a) => write!(f, "instruction {a:#x}"),
            Subject::Global(a) => write!(f, "global {a:#x}"),
            Subject::Param { func, index } => write!(f, "parameter {index} (a{index}) of function {func:#x}"),
            Subject::Frame { func, offset } => {
                write!(f, "stack object {} of function {func:#x}", signed_hex(*offset))
            }
            Subject::Field { record, offset } => write!(f, "field {offset:#x} of struct {record}"),
        }
    }
}

/// A property of a subject.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Prop {
    Name,
    Sig,
    Type,
    Comment,
}

impl Prop {
    pub const ALL: [Prop; 4] = [Prop::Name, Prop::Sig, Prop::Type, Prop::Comment];

    pub fn key(self) -> &'static str {
        match self {
            Prop::Name => "name",
            Prop::Sig => "sig",
            Prop::Type => "type",
            Prop::Comment => "comment",
        }
    }
}

/// One line of `annotations.jsonl`, read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub subject: Subject,
    /// The properties it sets (or, with `delete`, retracts), in [`Prop`] order.
    pub props: Vec<(Prop, String)>,
    /// Retracts the properties it names (every property of the subject when it names none).
    pub delete: bool,
    /// Who wrote it, and why (kept, never interpreted).
    pub by: Option<String>,
    pub note: Option<String>,
    /// The fingerprint and size (bytes) of the function the subject depends on, when the tool
    /// wrote the record.
    pub fp: Option<String>,
    pub size: Option<u64>,
}

/// Why a line is not a record: the column (1-based, in characters) and what to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineError {
    pub column: u32,
    pub code: &'static str,
    pub message: String,
}

/// Keys of analysis assertions a later version will take (they change discovery or the IR and
/// need their own validity rules): refused with "not supported yet".
pub const RESERVED_KEYS: &[&str] = &[
    "noreturn",
    "returns",
    "function_start",
    "start",
    "code",
    "not_code",
    "data",
    "jump_table",
    "switch",
    "bound",
];

const SUBJECT_KEYS: &[&str] = &["func", "line", "global", "local", "field"];
const META_KEYS: &[&str] = &["delete", "by", "note", "fp", "size"];

fn column_of(text: &str, offset: usize) -> u32 {
    text.get(..offset.min(text.len())).map_or(1, |s| s.chars().count() as u32 + 1)
}

/// The closest of `known` to `word` (edit distance at most 2), for "did you mean".
pub fn suggest<'a>(word: &str, known: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    let mut best: Option<(usize, &str)> = None;
    for k in known {
        let d = distance(word, k);
        if d <= 2 && best.is_none_or(|(b, _)| d < b) {
            best = Some((d, k));
        }
    }
    best.map(|b| b.1)
}

fn distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.len().abs_diff(b.len()) > 2 || a.len() > 64 || b.len() > 64 {
        return usize::MAX;
    }
    // Optimal string alignment: a transposition (`nmae`) is one edit.
    let mut d = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    for (i, row) in d.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, cell) in d[0].iter_mut().enumerate() {
        *cell = j;
    }
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut v = (d[i - 1][j - 1] + cost).min(d[i - 1][j] + 1).min(d[i][j - 1] + 1);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                v = v.min(d[i - 2][j - 2] + 1);
            }
            d[i][j] = v;
        }
    }
    d[a.len()][b.len()]
}

/// An address: a string `"0x…"` (hexadecimal, at most 16 digits).
pub fn parse_address(value: &Json) -> Result<u64, String> {
    match value {
        Json::String(s) => {
            let digits = s
                .strip_prefix("0x")
                .or_else(|| s.strip_prefix("0X"))
                .ok_or_else(|| format!("an address is a hexadecimal string like \"0x1a2b\", not \"{s}\""))?;
            if digits.is_empty() || digits.len() > 16 || !digits.chars().all(|c| c.is_ascii_hexdigit()) {
                return Err(format!("\"{s}\" is not a hexadecimal address"));
            }
            u64::from_str_radix(digits, 16).map_err(|_| format!("\"{s}\" is not a hexadecimal address"))
        }
        Json::Number(n) => Err(format!(
            "write the address as a hexadecimal string, \"{:#x}\", not the number {n}",
            n.parse::<u64>().unwrap_or(0)
        )),
        other => Err(format!("an address is a hexadecimal string like \"0x1a2b\", not {}", other.describe())),
    }
}

/// A frame offset: `"-0x18"` or `"0x8"` (or a JSON integer).
fn parse_offset(value: &Json) -> Result<i64, String> {
    match value {
        Json::String(s) => {
            let (neg, rest) = match s.strip_prefix('-') {
                Some(r) => (true, r),
                None => (false, s.as_str()),
            };
            let digits = rest.strip_prefix("0x").or_else(|| rest.strip_prefix("0X"));
            let v = match digits {
                Some(d) if !d.is_empty() && d.len() <= 8 => i64::from_str_radix(d, 16).ok(),
                None if !rest.is_empty() && rest.len() <= 10 => rest.parse::<i64>().ok(),
                _ => None,
            }
            .ok_or_else(|| format!("\"{s}\" is not a frame offset (like \"-0x18\")"))?;
            Ok(if neg { -v } else { v })
        }
        Json::Number(_) => value
            .as_i64()
            .filter(|v| v.abs() < 1 << 32)
            .ok_or_else(|| "the frame offset is too large".to_string()),
        other => Err(format!("a frame offset is a string like \"-0x18\", not {}", other.describe())),
    }
}

/// A structure offset: `"0x10"` or a JSON integer, below 2^32.
fn parse_field_offset(value: &Json) -> Result<u64, String> {
    let v = match value {
        Json::String(_) => parse_address(value)?,
        Json::Number(_) => {
            value.as_u64().ok_or_else(|| "a field offset is a non-negative integer".to_string())?
        }
        other => return Err(format!("a field offset is a string like \"0x10\", not {}", other.describe())),
    };
    if v > u64::from(u32::MAX) {
        return Err(format!("the offset {v:#x} is beyond 4 GiB"));
    }
    Ok(v)
}

/// Text that fits one record: at most 64 KiB, no NUL.
fn text_value(key: &str, value: &Json) -> Result<String, String> {
    match value {
        Json::String(s) if s.len() > 65_536 => Err(format!("`{key}` is longer than 64 KiB")),
        Json::String(s) if s.contains('\0') => Err(format!("`{key}` contains a NUL character")),
        Json::String(s) => Ok(s.clone()),
        other => Err(format!("`{key}` is a string, not {}", other.describe())),
    }
}

/// Reads one line of `annotations.jsonl`. `text` is the line without its end.
pub fn parse_line(text: &str) -> Result<Record, LineError> {
    let value = json::parse(text).map_err(|e| LineError {
        column: column_of(text, e.offset),
        code: "json",
        message: format!("not JSON: {}", e.message),
    })?;
    let Json::Object(members) = &value else {
        return Err(LineError {
            column: 1,
            code: "schema",
            message: "a record is a JSON object `{...}`".to_string(),
        });
    };
    // Columns of the keys, for messages.
    let key_column = |key: &str| -> u32 {
        let needle = format!("\"{key}\"");
        text.find(&needle).map_or(1, |at| column_of(text, at))
    };
    let fail =
        |key: &str, code: &'static str, message: String| LineError { column: key_column(key), code, message };
    for (key, _) in members {
        if RESERVED_KEYS.contains(&key.as_str()) {
            return Err(fail(
                key,
                "not-supported",
                format!(
                    "`{key}` is an analysis assertion (it would change discovery or the IR): not supported yet; record it as a `comment` for now"
                ),
            ));
        }
        let known = SUBJECT_KEYS.iter().chain(META_KEYS).copied().chain(Prop::ALL.iter().map(|p| p.key()));
        if !known.clone().any(|k| k == key) {
            let hint = suggest(key, known).map(|k| format!(": did you mean `{k}`?")).unwrap_or_default();
            return Err(fail(key, "unknown-key", format!("unknown key `{key}`{hint}")));
        }
    }
    let subjects: Vec<&(String, Json)> =
        members.iter().filter(|(k, _)| SUBJECT_KEYS.contains(&k.as_str())).collect();
    let (key, subject_value) = match subjects.as_slice() {
        [one] => (one.0.as_str(), &one.1),
        [] => {
            return Err(LineError {
                column: 1,
                code: "schema",
                message: "a record names its subject: one of `func`, `line`, `global`, `local`, `field`"
                    .to_string(),
            });
        }
        [_, second, ..] => {
            return Err(fail(&second.0, "schema", "a record has one subject (`func`, `line`, `global`, `local` or `field`); write one line per subject".to_string()));
        }
    };
    let subject = match key {
        "func" => Subject::Func(parse_address(subject_value).map_err(|m| fail(key, "address", m))?),
        "line" => Subject::Line(parse_address(subject_value).map_err(|m| fail(key, "address", m))?),
        "global" => Subject::Global(parse_address(subject_value).map_err(|m| fail(key, "address", m))?),
        "local" => {
            let Json::Object(local) = subject_value else {
                return Err(fail(key, "schema", "`local` is an object: {\"func\": \"0x…\", \"param\": 2} or {\"func\": \"0x…\", \"frame\": \"-0x18\"}".to_string()));
            };
            let get = |k: &str| local.iter().find(|(n, _)| n == k).map(|(_, v)| v);
            if let Some((other, _)) =
                local.iter().find(|(k, _)| !matches!(k.as_str(), "func" | "param" | "frame"))
            {
                return Err(fail(
                    key,
                    "unknown-key",
                    format!("unknown key `{other}` in `local` (it takes `func` and `param` or `frame`)"),
                ));
            }
            let func = get("func")
                .ok_or_else(|| {
                    fail(key, "schema", "`local` needs `func`, the function's address".to_string())
                })
                .and_then(|v| parse_address(v).map_err(|m| fail(key, "address", m)))?;
            match (get("param"), get("frame")) {
                (Some(p), None) => {
                    let index = p.as_u64().filter(|&i| (1..=64).contains(&i)).ok_or_else(|| {
                        fail(
                            key,
                            "schema",
                            format!(
                                "`param` is the parameter's position, 1 for `a1` (1 to 64), not {}",
                                p.describe()
                            ),
                        )
                    })?;
                    Subject::Param { func, index: index as u32 }
                }
                (None, Some(f)) => {
                    Subject::Frame { func, offset: parse_offset(f).map_err(|m| fail(key, "schema", m))? }
                }
                _ => {
                    return Err(fail(key, "schema", "`local` takes either `param` (a position, 1 for `a1`) or `frame` (an offset like \"-0x18\")".to_string()));
                }
            }
        }
        _ => {
            let Json::Object(field) = subject_value else {
                return Err(fail(
                    key,
                    "schema",
                    "`field` is an object: {\"struct\": \"Player\", \"offset\": \"0x10\"}".to_string(),
                ));
            };
            let get = |k: &str| field.iter().find(|(n, _)| n == k).map(|(_, v)| v);
            if let Some((other, _)) = field.iter().find(|(k, _)| !matches!(k.as_str(), "struct" | "offset")) {
                return Err(fail(
                    key,
                    "unknown-key",
                    format!("unknown key `{other}` in `field` (it takes `struct` and `offset`)"),
                ));
            }
            let record = get("struct").and_then(Json::as_str).ok_or_else(|| {
                fail(key, "schema", "`field` needs `struct`, the structure's name".to_string())
            })?;
            if record.is_empty() || !record.split("::").all(crate::ctype::parse::is_c_identifier) {
                return Err(fail(key, "name", format!("`{record}` is not a structure name")));
            }
            let offset = get("offset")
                .ok_or_else(|| fail(key, "schema", "`field` needs `offset` (\"0x10\")".to_string()))
                .and_then(|v| parse_field_offset(v).map_err(|m| fail(key, "schema", m)))?;
            Subject::Field { record: record.to_string(), offset }
        }
    };
    let delete = match value.get("delete") {
        None => false,
        Some(Json::Bool(b)) => *b,
        Some(other) => {
            return Err(fail(
                "delete",
                "schema",
                format!("`delete` is true or false, not {}", other.describe()),
            ));
        }
    };
    let mut props = Vec::new();
    for prop in Prop::ALL {
        let Some(v) = value.get(prop.key()) else { continue };
        if !subject.props().contains(&prop) {
            let takes: Vec<&str> = subject.props().iter().map(|p| p.key()).collect();
            let more = match (&subject, prop) {
                (Subject::Frame { .. }, Prop::Type) => {
                    " (types of stack objects are not supported yet)".to_string()
                }
                (Subject::Param { .. }, Prop::Comment) | (Subject::Frame { .. }, Prop::Comment) => {
                    " (comment the function instead)".to_string()
                }
                _ => String::new(),
            };
            return Err(fail(
                prop.key(),
                "schema",
                format!(
                    "a `{}` record takes {}, not `{}`{more}",
                    subject.kind(),
                    takes.join(", "),
                    prop.key()
                ),
            ));
        }
        let text = text_value(prop.key(), v).map_err(|m| fail(prop.key(), "schema", m))?;
        if !delete && text.trim().is_empty() {
            return Err(fail(
                prop.key(),
                "schema",
                format!("`{}` is empty (to retract it, add \"delete\": true)", prop.key()),
            ));
        }
        if !delete && prop == Prop::Name && !valid_name(&subject, &text) {
            let what = match subject {
                Subject::Func(_) => {
                    "a C identifier or a C++ qualified name (`Player::take_damage`, `Player::~Player`)"
                }
                Subject::Global(_) => "a C identifier or a qualified name (`ns::g_count`)",
                _ => "a C identifier",
            };
            return Err(fail(prop.key(), "name", format!("`{text}` is not a name: a name is {what}")));
        }
        props.push((prop, text));
    }
    if props.is_empty() && !delete {
        let takes: Vec<&str> = subject.props().iter().map(|p| p.key()).collect();
        return Err(LineError {
            column: 1,
            code: "schema",
            message: format!(
                "the record says nothing about its {}: give {}",
                subject.kind(),
                takes.join(", ")
            ),
        });
    }
    if let Subject::Field { .. } = subject
        && !delete
        && props.iter().any(|p| p.0 == Prop::Name) != props.iter().any(|p| p.0 == Prop::Type)
    {
        return Err(LineError {
            column: 1,
            code: "schema",
            message: "a field record gives both `name` and `type` (its width comes from the type)"
                .to_string(),
        });
    }
    let meta_text = |k: &str| -> Result<Option<String>, LineError> {
        value.get(k).map(|v| text_value(k, v).map_err(|m| fail(k, "schema", m))).transpose()
    };
    let by = meta_text("by")?;
    let note = meta_text("note")?;
    let fp = meta_text("fp")?;
    if let Some(f) = &fp
        && !(f.len() == 16 && f.chars().all(|c| c.is_ascii_hexdigit()))
    {
        return Err(fail(
            "fp",
            "schema",
            "`fp` is the tool's fingerprint (16 hexadecimal digits): leave it out when writing by hand"
                .to_string(),
        ));
    }
    let size = match value.get("size") {
        None => None,
        Some(v) => Some(v.as_u64().ok_or_else(|| {
            fail("size", "schema", format!("`size` is a byte count, not {}", v.describe()))
        })?),
    };
    Ok(Record { subject, props, delete, by, note, fp, size })
}

/// Whether `name` has the shape of a name for `subject` (identifiers; qualified for functions
/// and globals). Whether it is free and not reserved is the binding's question.
pub fn valid_name(subject: &Subject, name: &str) -> bool {
    use crate::ctype::parse::is_c_identifier;
    if name.len() > 1024 {
        return false;
    }
    match subject {
        Subject::Func(_) => {
            let parts: Vec<&str> = name.split("::").collect();
            let last = parts.len() - 1;
            parts.iter().enumerate().all(|(i, p)| {
                is_c_identifier(p)
                    || i == last && i > 0 && p.strip_prefix('~').is_some_and(is_c_identifier)
                    || i == last
                        && p.starts_with("operator")
                        && p.len() > 8
                        && !p.contains(char::is_whitespace)
            })
        }
        Subject::Global(_) => name.split("::").all(is_c_identifier),
        _ => is_c_identifier(name),
    }
}

/// `-0x18`, `0x8`.
pub fn signed_hex(v: i64) -> String {
    if v < 0 { format!("-{:#x}", v.unsigned_abs()) } else { format!("{v:#x}") }
}

/// The canonical JSON line of a record (keys in a fixed order, addresses as `0x…`).
pub fn write_line(r: &Record) -> String {
    let mut members: Vec<(String, Json)> = Vec::new();
    let hex = |a: u64| Json::String(format!("{a:#x}"));
    match &r.subject {
        Subject::Func(a) => members.push(("func".into(), hex(*a))),
        Subject::Line(a) => members.push(("line".into(), hex(*a))),
        Subject::Global(a) => members.push(("global".into(), hex(*a))),
        Subject::Param { func, index } => members.push((
            "local".into(),
            Json::Object(vec![
                ("func".into(), hex(*func)),
                ("param".into(), Json::Number(index.to_string())),
            ]),
        )),
        Subject::Frame { func, offset } => members.push((
            "local".into(),
            Json::Object(vec![
                ("func".into(), hex(*func)),
                ("frame".into(), Json::String(signed_hex(*offset))),
            ]),
        )),
        Subject::Field { record, offset } => members.push((
            "field".into(),
            Json::Object(vec![
                ("struct".into(), Json::String(record.clone())),
                ("offset".into(), hex(*offset)),
            ]),
        )),
    }
    for (p, v) in &r.props {
        members.push((p.key().into(), Json::String(v.clone())));
    }
    if r.delete {
        members.push(("delete".into(), Json::Bool(true)));
    }
    for (k, v) in [("by", &r.by), ("note", &r.note), ("fp", &r.fp)] {
        if let Some(v) = v {
            members.push((k.into(), Json::String(v.clone())));
        }
    }
    if let Some(size) = r.size {
        members.push(("size".into(), Json::Number(size.to_string())));
    }
    let mut out = String::new();
    json::write(&mut out, &Json::Object(members));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_read_and_write_back() {
        let lines = [
            r#"{"func":"0x14d0","name":"list_sum","sig":"int list_sum(struct node *p)","by":"agent","note":"loop over ->next"}"#,
            r#"{"line":"0x14e2","comment":"walk the list"}"#,
            r#"{"global":"0x4038","name":"g_count","type":"int32_t"}"#,
            r#"{"local":{"func":"0x14d0","param":1},"name":"head"}"#,
            r#"{"local":{"func":"0x14d0","frame":"-0x18"},"name":"buf"}"#,
            r#"{"field":{"struct":"node","offset":"0x8"},"name":"next","type":"struct node *","comment":"singly linked"}"#,
            r#"{"func":"0x14d0","name":"list_sum","delete":true}"#,
            r#"{"func":"0x14d0","name":"Player::~Player","fp":"0123456789abcdef","size":29}"#,
        ];
        for line in lines {
            let r = parse_line(line).unwrap_or_else(|e| panic!("{line}: {e:?}"));
            assert_eq!(write_line(&r), line);
        }
    }

    #[test]
    fn mistakes_are_explained() {
        let cases = [
            (r#"{"func":"0x10","nmae":"x"}"#, "unknown-key", "did you mean `name`"),
            (r#"{"func":4096,"name":"x"}"#, "address", "\"0x1000\""),
            (r#"{"func":"1000","name":"x"}"#, "address", "hexadecimal"),
            (r#"{"func":"0x10","noreturn":true}"#, "not-supported", "not supported yet"),
            (r#"{"func":"0x10"}"#, "schema", "says nothing"),
            (r#"{"func":"0x10","global":"0x20","name":"x"}"#, "schema", "one subject"),
            (r#"{"line":"0x10","name":"x"}"#, "schema", "takes comment"),
            (r#"{"func":"0x10","name":"two words"}"#, "name", "not a name"),
            (r#"{"func":"0x10","name":""}"#, "schema", "empty"),
            (r#"{"field":{"struct":"P","offset":"0x10"},"name":"hp"}"#, "schema", "both"),
            (r#"{"local":{"func":"0x10","param":0},"name":"x"}"#, "schema", "position"),
            (r#"{"local":{"func":"0x10","frame":"-0x18"},"type":"int"}"#, "schema", "not supported yet"),
            (r#"{"func":"0x10","name":"x","fp":"zz"}"#, "schema", "fingerprint"),
            ("[1]", "schema", "object"),
            (r#"{"func":"0x10","name":"x""#, "json", "not JSON"),
        ];
        for (line, code, text) in cases {
            let e = parse_line(line).unwrap_err();
            assert_eq!(e.code, code, "{line}: {e:?}");
            assert!(e.message.contains(text), "{line}: {e:?}");
        }
        assert_eq!(parse_line(r#"{"func":"0x10","nmae":"x"}"#).unwrap_err().column, 16);
    }

    #[test]
    fn names() {
        let f = Subject::Func(0);
        for ok in ["f", "Player::take_damage", "A::B::~B", "Vec::operator==", "_x1"] {
            assert!(valid_name(&f, ok), "{ok}");
        }
        for bad in ["", "1x", "a b", "::f", "f::", "~A", "a-b"] {
            assert!(!valid_name(&f, bad), "{bad}");
        }
        assert!(!valid_name(&Subject::Param { func: 0, index: 1 }, "A::b"));
    }
}
