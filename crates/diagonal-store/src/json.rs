//! A small JSON implementation, field paths, and the flattening of JSON
//! documents into Entity Matrix cells.
//!
//! A document stored under the field `ticket` becomes one cell per leaf:
//! `ticket.status`, `ticket.items[0].sku`, ... Reading it back rebuilds the
//! tree from those cells. Object keys that contain `.`, `[`, `]` or `\` are
//! escaped with `\` inside paths.

use std::collections::BTreeMap;
use std::fmt::{self, Write as _};

use crate::error::{Error, Result};
use crate::value::Value;

#[derive(Clone, Debug, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Array(Vec<Json>),
    Object(BTreeMap<String, Json>),
}

const MAX_DEPTH: usize = 128;
/// Largest array index a path may name, so a path cannot make a huge array.
pub const MAX_INDEX: usize = 1 << 20;

impl Json {
    pub fn parse(text: &str) -> Result<Json> {
        let mut p = Parser {
            b: text.as_bytes(),
            pos: 0,
        };
        p.ws();
        let v = p.value(0)?;
        p.ws();
        if p.pos != p.b.len() {
            return Err(p.err("trailing characters"));
        }
        Ok(v)
    }

    /// The member `key` of an object.
    pub fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Object(m) => m.get(key),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Json::Int(i) => Some(*i),
            Json::Float(f) if f.fract() == 0.0 && f.abs() < 9.0e15 => Some(*f as i64),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Json::Int(i) => Some(*i as f64),
            Json::Float(f) => Some(*f),
            _ => None,
        }
    }

    /// An object built from `(key, value)` pairs.
    pub fn object<'a>(pairs: impl IntoIterator<Item = (&'a str, Json)>) -> Json {
        Json::Object(pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
    }

    pub fn as_array(&self) -> Option<&[Json]> {
        match self {
            Json::Array(a) => Some(a),
            _ => None,
        }
    }
}

struct Parser<'a> {
    b: &'a [u8],
    pos: usize,
}

impl Parser<'_> {
    fn err(&self, msg: &str) -> Error {
        Error::Json(format!("{msg} at byte {}", self.pos))
    }

    fn ws(&mut self) {
        while let Some(b' ' | b'\t' | b'\n' | b'\r') = self.b.get(self.pos) {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.b.get(self.pos).copied()
    }

    fn literal(&mut self, lit: &str, value: Json) -> Result<Json> {
        if self.b[self.pos..].starts_with(lit.as_bytes()) {
            self.pos += lit.len();
            Ok(value)
        } else {
            Err(self.err("invalid literal"))
        }
    }

    fn value(&mut self, depth: usize) -> Result<Json> {
        if depth > MAX_DEPTH {
            return Err(self.err("nesting too deep"));
        }
        match self.peek() {
            Some(b'n') => self.literal("null", Json::Null),
            Some(b't') => self.literal("true", Json::Bool(true)),
            Some(b'f') => self.literal("false", Json::Bool(false)),
            Some(b'"') => Ok(Json::Str(self.string()?)),
            Some(b'[') => {
                self.pos += 1;
                let mut items = Vec::new();
                self.ws();
                if self.peek() == Some(b']') {
                    self.pos += 1;
                    return Ok(Json::Array(items));
                }
                loop {
                    self.ws();
                    items.push(self.value(depth + 1)?);
                    self.ws();
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b']') => {
                            self.pos += 1;
                            return Ok(Json::Array(items));
                        }
                        _ => return Err(self.err("expected ',' or ']'")),
                    }
                }
            }
            Some(b'{') => {
                self.pos += 1;
                let mut map = BTreeMap::new();
                self.ws();
                if self.peek() == Some(b'}') {
                    self.pos += 1;
                    return Ok(Json::Object(map));
                }
                loop {
                    self.ws();
                    if self.peek() != Some(b'"') {
                        return Err(self.err("expected a string key"));
                    }
                    let key = self.string()?;
                    self.ws();
                    if self.peek() != Some(b':') {
                        return Err(self.err("expected ':'"));
                    }
                    self.pos += 1;
                    self.ws();
                    let v = self.value(depth + 1)?;
                    map.insert(key, v);
                    self.ws();
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b'}') => {
                            self.pos += 1;
                            return Ok(Json::Object(map));
                        }
                        _ => return Err(self.err("expected ',' or '}'")),
                    }
                }
            }
            Some(b'-' | b'0'..=b'9') => self.number(),
            Some(_) => Err(self.err("unexpected character")),
            None => Err(self.err("unexpected end")),
        }
    }

    fn digits(&mut self) -> usize {
        let start = self.pos;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
        self.pos - start
    }

    fn number(&mut self) -> Result<Json> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        if self.digits() == 0 {
            return Err(self.err("expected digits"));
        }
        let mut float = false;
        if self.peek() == Some(b'.') {
            self.pos += 1;
            float = true;
            if self.digits() == 0 {
                return Err(self.err("expected digits"));
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            float = true;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if self.digits() == 0 {
                return Err(self.err("expected digits"));
            }
        }
        let text = std::str::from_utf8(&self.b[start..self.pos]).expect("ASCII");
        if !float {
            if let Ok(i) = text.parse::<i64>() {
                return Ok(Json::Int(i));
            }
        }
        text.parse::<f64>()
            .map(Json::Float)
            .map_err(|_| self.err("invalid number"))
    }

    fn hex4(&mut self) -> Result<u32> {
        let digits = self
            .b
            .get(self.pos..self.pos + 4)
            .filter(|d| d.iter().all(u8::is_ascii_hexdigit))
            .ok_or_else(|| self.err("invalid \\u escape"))?;
        let v = u32::from_str_radix(std::str::from_utf8(digits).expect("ASCII"), 16)
            .expect("hex digits");
        self.pos += 4;
        Ok(v)
    }

    fn string(&mut self) -> Result<String> {
        self.pos += 1;
        let mut out = String::new();
        loop {
            let start = self.pos;
            while let Some(&c) = self.b.get(self.pos) {
                if c == b'"' || c == b'\\' || c < 0x20 {
                    break;
                }
                self.pos += 1;
            }
            // Stops only at ASCII bytes, so the slice is whole UTF-8 characters.
            out.push_str(std::str::from_utf8(&self.b[start..self.pos]).expect("UTF-8"));
            match self.peek() {
                Some(b'"') => {
                    self.pos += 1;
                    return Ok(out);
                }
                Some(b'\\') => {
                    self.pos += 1;
                    let e = self.peek().ok_or_else(|| self.err("unterminated string"))?;
                    self.pos += 1;
                    match e {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{8}'),
                        b'f' => out.push('\u{c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let hi = self.hex4()?;
                            let code = if (0xD800..0xDC00).contains(&hi) {
                                if !self.b[self.pos..].starts_with(b"\\u") {
                                    return Err(self.err("lone surrogate"));
                                }
                                self.pos += 2;
                                let lo = self.hex4()?;
                                if !(0xDC00..0xE000).contains(&lo) {
                                    return Err(self.err("invalid surrogate pair"));
                                }
                                0x10000 + ((hi - 0xD800) << 10) + (lo - 0xDC00)
                            } else {
                                hi
                            };
                            out.push(
                                char::from_u32(code)
                                    .ok_or_else(|| self.err("invalid code point"))?,
                            );
                        }
                        _ => return Err(self.err("invalid escape")),
                    }
                }
                Some(_) => return Err(self.err("control character in string")),
                None => return Err(self.err("unterminated string")),
            }
        }
    }
}

fn write_json_str(f: &mut impl fmt::Write, s: &str) -> fmt::Result {
    f.write_char('"')?;
    for c in s.chars() {
        match c {
            '"' => f.write_str("\\\"")?,
            '\\' => f.write_str("\\\\")?,
            '\n' => f.write_str("\\n")?,
            '\r' => f.write_str("\\r")?,
            '\t' => f.write_str("\\t")?,
            c if (c as u32) < 0x20 => write!(f, "\\u{:04x}", c as u32)?,
            c => f.write_char(c)?,
        }
    }
    f.write_char('"')
}

impl fmt::Display for Json {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Json::Null => f.write_str("null"),
            Json::Bool(b) => write!(f, "{b}"),
            Json::Int(i) => write!(f, "{i}"),
            Json::Float(x) => write_float(f, *x),
            Json::Str(s) => write_json_str(f, s),
            Json::Array(items) => {
                f.write_char('[')?;
                for (i, v) in items.iter().enumerate() {
                    if i > 0 {
                        f.write_char(',')?;
                    }
                    write!(f, "{v}")?;
                }
                f.write_char(']')
            }
            Json::Object(map) => {
                f.write_char('{')?;
                for (i, (k, v)) in map.iter().enumerate() {
                    if i > 0 {
                        f.write_char(',')?;
                    }
                    write_json_str(f, k)?;
                    write!(f, ":{v}")?;
                }
                f.write_char('}')
            }
        }
    }
}

fn write_float(f: &mut impl fmt::Write, x: f64) -> fmt::Result {
    if !x.is_finite() {
        f.write_str("null")
    } else if x.fract() == 0.0 && x.abs() < 1e15 {
        write!(f, "{x:.1}")
    } else {
        write!(f, "{x}")
    }
}

/// A vector component as JSON prints it: through its shortest decimal
/// text, so 0.2f32 prints as 0.2.
fn widen(x: f32) -> f64 {
    x.to_string().parse().unwrap_or(f64::from(x))
}

/// Appends `s` as a JSON string.
pub fn write_str(out: &mut String, s: &str) {
    let _ = write_json_str(out, s);
}

/// Appends a value as JSON, exactly as `Json::from(value)` prints.
pub fn write_value(out: &mut String, v: &Value) {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Int(i) => {
            let _ = write!(out, "{i}");
        }
        Value::Float(x) => {
            let _ = write_float(out, *x);
        }
        Value::Str(s) => write_str(out, s),
        Value::EmptyObject => out.push_str("{}"),
        Value::EmptyArray => out.push_str("[]"),
        Value::Vector(xs) => {
            out.push('[');
            for (i, x) in xs.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                let _ = write_float(out, widen(*x));
            }
            out.push(']');
        }
    }
}

struct Open {
    array: bool,
    first: bool,
    next: usize,
}

fn entry(out: &mut String, o: &mut Open, seg: &Seg) {
    match seg {
        Seg::Key(k) => {
            if !o.first {
                out.push(',');
            }
            write_str(out, k);
            out.push(':');
        }
        Seg::Index(i) => {
            // Missing elements read as null, as `unflatten` fills them.
            while o.next < *i {
                if !o.first {
                    out.push(',');
                }
                out.push_str("null");
                o.first = false;
                o.next += 1;
            }
            if !o.first {
                out.push(',');
            }
            o.next = i + 1;
        }
    }
    o.first = false;
}

/// Appends the object that `unflatten` would build from `leaves`, without
/// building it: containers are opened and closed as the sorted paths
/// enter and leave them. Sorts `leaves` by path.
pub fn write_tree(out: &mut String, leaves: &mut [(&[Seg], &Value)]) {
    leaves.sort_unstable_by(|a, b| a.0.cmp(b.0));
    out.push('{');
    let mut stack = vec![Open {
        array: false,
        first: true,
        next: 0,
    }];
    let mut open: Vec<&Seg> = Vec::new();
    for (segs, v) in leaves.iter() {
        let Some((last, parent)) = segs.split_last() else {
            continue;
        };
        let common = open
            .iter()
            .zip(parent)
            .take_while(|(a, b)| **a == *b)
            .count();
        while open.len() > common {
            open.pop();
            let o = stack.pop().expect("an open container");
            out.push(if o.array { ']' } else { '}' });
        }
        for (i, seg) in parent.iter().enumerate().skip(common) {
            entry(out, stack.last_mut().expect("the root"), seg);
            let child = parent.get(i + 1).unwrap_or(last);
            let array = matches!(child, Seg::Index(_));
            out.push(if array { '[' } else { '{' });
            stack.push(Open {
                array,
                first: true,
                next: 0,
            });
            open.push(seg);
        }
        entry(out, stack.last_mut().expect("the root"), last);
        write_value(out, v);
    }
    while let Some(o) = stack.pop() {
        out.push(if o.array { ']' } else { '}' });
    }
}

impl From<Value> for Json {
    fn from(v: Value) -> Self {
        match v {
            Value::Null => Json::Null,
            Value::Bool(b) => Json::Bool(b),
            Value::Int(i) => Json::Int(i),
            Value::Float(f) => Json::Float(f),
            Value::Str(s) => Json::Str(s),
            Value::EmptyObject => Json::Object(BTreeMap::new()),
            Value::EmptyArray => Json::Array(Vec::new()),
            Value::Vector(v) => Json::Array(v.into_iter().map(|x| Json::Float(widen(x))).collect()),
        }
    }
}

/// One step of a field path: an object key or an array index. Paths sort
/// as their documents print: keys by text, indexes by number.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Seg {
    Key(String),
    Index(usize),
}

fn path_err(path: &str, msg: &str) -> Error {
    Error::Path(format!("{msg} in {path:?}"))
}

/// Parses `a.b[2].c` into segments. `\` escapes the next character in a key.
pub fn parse_path(path: &str) -> Result<Vec<Seg>> {
    if path.is_empty() {
        return Err(path_err(path, "empty path"));
    }
    let mut segs = Vec::new();
    let mut chars = path.chars().peekable();
    let mut expect_key = true;
    loop {
        if expect_key {
            let mut key = String::new();
            while let Some(&c) = chars.peek() {
                match c {
                    '.' | '[' => break,
                    ']' => return Err(path_err(path, "unexpected ']'")),
                    '\\' => {
                        chars.next();
                        key.push(
                            chars
                                .next()
                                .ok_or_else(|| path_err(path, "dangling escape"))?,
                        );
                    }
                    _ => {
                        key.push(c);
                        chars.next();
                    }
                }
            }
            segs.push(Seg::Key(key));
        }
        match chars.next() {
            None => return Ok(segs),
            Some('.') => expect_key = true,
            Some('[') => {
                let mut digits = String::new();
                loop {
                    match chars.next() {
                        Some(']') => break,
                        Some(c) if c.is_ascii_digit() => digits.push(c),
                        _ => return Err(path_err(path, "invalid array index")),
                    }
                }
                let index: usize = digits
                    .parse()
                    .map_err(|_| path_err(path, "invalid array index"))?;
                if index > MAX_INDEX {
                    return Err(path_err(path, "array index too large"));
                }
                segs.push(Seg::Index(index));
                expect_key = false;
            }
            Some(_) => return Err(path_err(path, "expected '.' or '['")),
        }
    }
}

fn escape_into(path: &mut String, key: &str) {
    for c in key.chars() {
        if matches!(c, '.' | '[' | ']' | '\\') {
            path.push('\\');
        }
        path.push(c);
    }
}

/// The canonical text of a path, the inverse of [`parse_path`].
pub fn path_to_string(segs: &[Seg]) -> String {
    let mut out = String::new();
    for (i, seg) in segs.iter().enumerate() {
        match seg {
            Seg::Key(k) => {
                if i > 0 {
                    out.push('.');
                }
                escape_into(&mut out, k);
            }
            Seg::Index(n) => {
                let _ = write!(out, "[{n}]");
            }
        }
    }
    out
}

/// True if `path` is `root` itself or inside it (`root.x`, `root[3]`).
pub fn is_within(path: &str, root: &str) -> bool {
    path.strip_prefix(root)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('.') || rest.starts_with('['))
}

/// Turns a document stored at `root` into one `(path, value)` per leaf.
pub fn flatten(root: &str, json: &Json, out: &mut Vec<(String, Value)>) {
    match json {
        Json::Object(map) if map.is_empty() => out.push((root.to_string(), Value::EmptyObject)),
        Json::Object(map) => {
            for (k, v) in map {
                let mut path = root.to_string();
                path.push('.');
                escape_into(&mut path, k);
                flatten(&path, v, out);
            }
        }
        Json::Array(items) if items.is_empty() => out.push((root.to_string(), Value::EmptyArray)),
        Json::Array(items) => {
            for (i, v) in items.iter().enumerate() {
                flatten(&format!("{root}[{i}]"), v, out);
            }
        }
        Json::Null => out.push((root.to_string(), Value::Null)),
        Json::Bool(b) => out.push((root.to_string(), Value::Bool(*b))),
        Json::Int(i) => out.push((root.to_string(), Value::Int(*i))),
        Json::Float(f) => out.push((root.to_string(), Value::Float(*f))),
        Json::Str(s) => out.push((root.to_string(), Value::Str(s.clone()))),
    }
}

/// Rebuilds a tree from `(path segments, value)` leaves.
pub fn unflatten(leaves: impl IntoIterator<Item = (Vec<Seg>, Value)>) -> Json {
    let mut root = Json::Null;
    for (segs, v) in leaves {
        insert(&mut root, &segs, v);
    }
    root
}

fn insert(node: &mut Json, segs: &[Seg], v: Value) {
    let Some((first, rest)) = segs.split_first() else {
        *node = Json::from(v);
        return;
    };
    match first {
        Seg::Key(k) => {
            if !matches!(node, Json::Object(_)) {
                *node = Json::Object(BTreeMap::new());
            }
            if let Json::Object(map) = node {
                insert(map.entry(k.clone()).or_insert(Json::Null), rest, v);
            }
        }
        Seg::Index(i) => {
            if !matches!(node, Json::Array(_)) {
                *node = Json::Array(Vec::new());
            }
            if let Json::Array(items) = node {
                if items.len() <= *i {
                    items.resize(*i + 1, Json::Null);
                }
                insert(&mut items[*i], rest, v);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_prints_json() {
        let text = r#"{"a":[1,-2.5,true,null,"x\"y\\z\n"],"b":{},"c":[],"d":1e3,"é":"\u00e9\ud83d\ude00"}"#;
        let j = Json::parse(text).unwrap();
        assert_eq!(j.get("d"), Some(&Json::Float(1000.0)));
        assert_eq!(j.get("é"), Some(&Json::Str("é😀".into())));
        let again = Json::parse(&j.to_string()).unwrap();
        assert_eq!(again, j);
    }

    #[test]
    fn writes_trees_as_unflatten_prints_them() {
        let leaves = [
            ("tags[10]", Value::Int(10)),
            ("tags[2]", Value::Str("two".into())),
            ("a.b\\.c", Value::Float(1.0)),
            ("a.z[0].x", Value::Bool(true)),
            ("a.z[0].y", Value::EmptyArray),
            ("a.z[3]", Value::Null),
            ("e", Value::EmptyObject),
            ("v", Value::Vector(vec![0.2, -1.5])),
            ("s", Value::Str("q\"\n".into())),
        ];
        let parsed: Vec<(Vec<Seg>, Value)> = leaves
            .iter()
            .map(|(p, v)| (parse_path(p).unwrap(), v.clone()))
            .collect();
        let expected = unflatten(parsed.iter().cloned()).to_string();
        let mut refs: Vec<(&[Seg], &Value)> =
            parsed.iter().map(|(s, v)| (s.as_slice(), v)).collect();
        let mut out = String::new();
        write_tree(&mut out, &mut refs);
        assert_eq!(out, expected);
        let mut empty = String::new();
        write_tree(&mut empty, &mut []);
        assert_eq!(empty, "{}");
    }

    #[test]
    fn rejects_bad_json() {
        for bad in [
            "",
            "{",
            "[1,]",
            "{\"a\" 1}",
            "tru",
            "\"abc",
            "1 2",
            "\"\\x\"",
            "\"\\ud800\"",
            "-",
            "1.",
            "{1:2}",
        ] {
            assert!(Json::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn paths_round_trip_with_escapes() {
        for path in [
            "a",
            "a.b",
            "a[0]",
            "a[3].b.c[10]",
            "a\\.b.c",
            "x\\[y\\]\\\\",
        ] {
            let segs = parse_path(path).unwrap();
            assert_eq!(path_to_string(&segs), path);
        }
        assert_eq!(
            parse_path("a\\.b[2]").unwrap(),
            vec![Seg::Key("a.b".into()), Seg::Index(2)]
        );
        for bad in ["", "a]", "a[x]", "a[1]b", "a\\", "a[99999999999]"] {
            assert!(parse_path(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn documents_flatten_and_rebuild() {
        let doc = Json::parse(
            r#"{"status":"open","items":[{"sku":"A7","qty":2},{"sku":"B1"}],"tags":[],"meta":{},"a.b":1}"#,
        )
        .unwrap();
        let mut leaves = Vec::new();
        flatten("ticket", &doc, &mut leaves);
        let paths: Vec<&str> = leaves.iter().map(|(p, _)| p.as_str()).collect();
        assert!(paths.contains(&"ticket.items[1].sku"));
        assert!(paths.contains(&"ticket.a\\.b"));
        let rebuilt = unflatten(leaves.into_iter().map(|(p, v)| {
            let segs = parse_path(&p).unwrap();
            (segs[1..].to_vec(), v)
        }));
        assert_eq!(rebuilt, doc);
    }

    #[test]
    fn within_checks_whole_segments() {
        assert!(is_within("ticket", "ticket"));
        assert!(is_within("ticket.a", "ticket"));
        assert!(is_within("ticket[0]", "ticket"));
        assert!(!is_within("tickets", "ticket"));
        assert!(!is_within("ticket\\.a", "ticket"));
    }
}
