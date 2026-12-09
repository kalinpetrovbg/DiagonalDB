use std::fmt;

use crate::codec::{corrupt, put_str, put_varint, unzigzag, zigzag, Reader};
use crate::error::Result;

/// The value of one cell of the Entity Matrix.
///
/// `EmptyObject` and `EmptyArray` keep `{}` and `[]` inside JSON documents,
/// which have no leaves of their own.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    EmptyObject,
    EmptyArray,
    /// An embedding, stored as one cell.
    Vector(Vec<f32>),
}

/// Cell tag of a deleted cell (a tombstone) in the log and in tiles.
const TOMBSTONE: u8 = 0xFF;

impl Value {
    /// The value as a number, if it is one.
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Int(i) => Some(*i as f64),
            Value::Float(f) => Some(*f),
            _ => None,
        }
    }

    pub fn as_vector(&self) -> Option<&[f32]> {
        match self {
            Value::Vector(v) => Some(v),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(s) => Some(s),
            _ => None,
        }
    }

    pub(crate) fn encode(&self, buf: &mut Vec<u8>) {
        match self {
            Value::Null => buf.push(0),
            Value::Bool(false) => buf.push(1),
            Value::Bool(true) => buf.push(2),
            Value::Int(i) => {
                buf.push(3);
                put_varint(buf, zigzag(*i));
            }
            Value::Float(f) => {
                buf.push(4);
                buf.extend_from_slice(&f.to_le_bytes());
            }
            Value::Str(s) => {
                buf.push(5);
                put_str(buf, s);
            }
            Value::EmptyObject => buf.push(6),
            Value::EmptyArray => buf.push(7),
            Value::Vector(v) => {
                buf.push(8);
                put_varint(buf, v.len() as u64);
                for x in v {
                    buf.extend_from_slice(&x.to_le_bytes());
                }
            }
        }
    }

    fn decode_tagged(tag: u8, r: &mut Reader) -> Result<Value> {
        Ok(match tag {
            0 => Value::Null,
            1 => Value::Bool(false),
            2 => Value::Bool(true),
            3 => Value::Int(unzigzag(r.varint()?)),
            4 => Value::Float(r.f64()?),
            5 => Value::Str(r.str()?),
            6 => Value::EmptyObject,
            7 => Value::EmptyArray,
            8 => {
                let n = r.usize()?;
                let bytes = r.bytes(n.checked_mul(4).ok_or_else(|| corrupt("vector too long"))?)?;
                Value::Vector(
                    bytes
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .map(|b| f32::from_le_bytes(*b))
                        .collect(),
                )
            }
            _ => return Err(corrupt("unknown value tag")),
        })
    }
}

/// Encodes a cell: a value, or `None` for a deleted cell.
pub(crate) fn encode_cell(cell: &Option<Value>, buf: &mut Vec<u8>) {
    match cell {
        None => buf.push(TOMBSTONE),
        Some(v) => v.encode(buf),
    }
}

pub(crate) fn decode_cell(r: &mut Reader) -> Result<Option<Value>> {
    match r.u8()? {
        TOMBSTONE => Ok(None),
        tag => Value::decode_tagged(tag, r).map(Some),
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", crate::json::Json::from(self.clone()))
    }
}

impl From<&str> for Value {
    fn from(s: &str) -> Self {
        Value::Str(s.to_string())
    }
}

impl From<String> for Value {
    fn from(s: String) -> Self {
        Value::Str(s)
    }
}

impl From<i64> for Value {
    fn from(i: i64) -> Self {
        Value::Int(i)
    }
}

impl From<i32> for Value {
    fn from(i: i32) -> Self {
        Value::Int(i64::from(i))
    }
}

impl From<f64> for Value {
    fn from(f: f64) -> Self {
        Value::Float(f)
    }
}

impl From<Vec<f32>> for Value {
    fn from(v: Vec<f32>) -> Self {
        Value::Vector(v)
    }
}

impl From<bool> for Value {
    fn from(b: bool) -> Self {
        Value::Bool(b)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cells_round_trip() {
        let cells = [
            Some(Value::Null),
            Some(Value::Bool(true)),
            Some(Value::Bool(false)),
            Some(Value::Int(-42)),
            Some(Value::Float(2.5)),
            Some(Value::Str("héllo".into())),
            Some(Value::EmptyObject),
            Some(Value::EmptyArray),
            Some(Value::Vector(vec![0.5, -1.25, 3.0])),
            None,
        ];
        let mut buf = Vec::new();
        for c in &cells {
            encode_cell(c, &mut buf);
        }
        let mut r = Reader::new(&buf);
        for c in &cells {
            assert_eq!(&decode_cell(&mut r).unwrap(), c);
        }
        assert!(r.is_empty());
    }
}
