//! Stdio MCP server for scalar matrices. The wire format stays in this crate.
mod wire;

use diagonal_store::{Mirror, Store, Tx, Value};
use std::collections::BTreeMap;
pub use wire::Json;

const TOOLS: &str = include_str!("tools.json");
const DEFAULT_PROTOCOL: &str = "2025-06-18";
const INSTRUCTIONS: &str =
    "Each cell holds a scalar. Names are literal. Use write for atomic edits.";
const PAIRED_INSTRUCTIONS: &str =
    "Each cell holds a scalar. Names are literal. Use write for atomic edits. \
In this matrix the axes share names. The diagonal is a read-only count of differences. \
Use mirror for both directions and diagonal to list the differences for one name.";

pub struct Server {
    db: Store,
    tools: Json,
}

fn s(text: &str) -> Json {
    Json::Str(text.to_string())
}

fn empty() -> Json {
    Json::Object(BTreeMap::new())
}

fn int(n: usize) -> Json {
    Json::Int(i64::try_from(n).unwrap_or(i64::MAX))
}

fn error_response(id: Json, code: i64, message: &str) -> Json {
    Json::object([
        ("jsonrpc", s("2.0")),
        ("id", id),
        (
            "error",
            Json::object([("code", Json::Int(code)), ("message", s(message))]),
        ),
    ])
}

fn req_str<'a>(args: &'a Json, key: &str) -> Result<&'a str, String> {
    args.get(key)
        .and_then(Json::as_str)
        .ok_or_else(|| format!("missing string argument `{key}`"))
}

fn opt_usize(args: &Json, key: &str, default: usize) -> usize {
    args.get(key)
        .and_then(Json::as_i64)
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(default)
}

fn add_op(tx: &mut Tx, op: &Json) -> Result<(), String> {
    let row = req_str(op, "row")?;
    let column = req_str(op, "column")?;
    match req_str(op, "op")? {
        "set" => {
            let value = match op.get("value").ok_or("missing value")? {
                Json::Null => Value::Null,
                Json::Bool(b) => Value::Bool(*b),
                Json::Int(i) => Value::Int(*i),
                Json::Float(f) => Value::Float(*f),
                Json::Str(t) => Value::Str(t.clone()),
                _ => return Err("a cell must be a scalar".into()),
            };
            tx.set(row, column, value);
        }
        "remove" => {
            tx.remove(row, column);
        }
        kind => return Err(format!("unknown op {kind:?}")),
    }
    Ok(())
}

// Keep a stored null distinguishable from an absent statement.
fn cell(value: Option<Value>) -> Json {
    match value {
        Some(v) => Json::object([("present", Json::Bool(true)), ("value", v.into())]),
        None => Json::object([("present", Json::Bool(false))]),
    }
}

fn pair(values: Mirror) -> Json {
    Json::object([
        ("forward", cell(values.forward)),
        ("reverse", cell(values.reverse)),
    ])
}

impl Server {
    pub fn new(db: Store) -> Server {
        let mut tools = Json::parse(TOOLS).expect("tools.json is valid JSON");
        if !db.is_paired() {
            if let Json::Array(list) = &mut tools {
                list.retain(|t| {
                    !matches!(
                        t.get("name").and_then(Json::as_str),
                        Some("mirror" | "diagonal")
                    )
                });
            }
        }
        Server { db, tools }
    }

    pub fn store(&self) -> &Store {
        &self.db
    }

    /// Handles one line of input; returns the line to send back, if any.
    pub fn handle_line(&mut self, line: &str) -> Option<String> {
        // Some shells put a byte-order mark before the first line.
        let line = line.trim_start_matches('\u{feff}');
        match Json::parse(line) {
            Ok(msg) => self.handle(&msg).map(|r| r.to_string()),
            Err(e) => {
                Some(error_response(Json::Null, -32700, &format!("parse error: {e}")).to_string())
            }
        }
    }

    /// Handles one JSON-RPC message. Notifications (no `id`) and responses
    /// from the client get no answer.
    pub fn handle(&mut self, msg: &Json) -> Option<Json> {
        let method = msg.get("method").and_then(Json::as_str)?;
        let id = msg.get("id")?.clone();
        let params = msg.get("params").cloned().unwrap_or_else(empty);
        let result = match method {
            "initialize" => Ok(self.initialize(&params)),
            "ping" => Ok(empty()),
            "tools/list" => Ok(Json::object([("tools", self.tools.clone())])),
            "tools/call" => Ok(self.call(&params)),
            _ => Err(format!("method not found: {method}")),
        };
        Some(match result {
            Ok(r) => Json::object([("jsonrpc", s("2.0")), ("id", id), ("result", r)]),
            Err(m) => error_response(id, -32601, &m),
        })
    }

    fn initialize(&self, params: &Json) -> Json {
        let version = params
            .get("protocolVersion")
            .and_then(Json::as_str)
            .unwrap_or(DEFAULT_PROTOCOL);
        Json::object([
            ("protocolVersion", s(version)),
            (
                "capabilities",
                Json::object([("tools", Json::object([("listChanged", Json::Bool(false))]))]),
            ),
            (
                "serverInfo",
                Json::object([
                    ("name", s("diagonaldb")),
                    ("version", s(env!("CARGO_PKG_VERSION"))),
                ]),
            ),
            (
                "instructions",
                s(if self.db.is_paired() {
                    PAIRED_INSTRUCTIONS
                } else {
                    INSTRUCTIONS
                }),
            ),
        ])
    }

    fn call(&mut self, params: &Json) -> Json {
        let name = params.get("name").and_then(Json::as_str).unwrap_or("");
        let no_args = empty();
        let args = params.get("arguments").unwrap_or(&no_args);
        let result = self.tool(name, args).map(|v| v.to_string());
        let (text, is_error) = match result {
            Ok(text) => (text, false),
            Err(e) => (e, true),
        };
        Json::object([
            (
                "content",
                Json::Array(vec![Json::object([
                    ("type", s("text")),
                    ("text", Json::Str(text)),
                ])]),
            ),
            ("isError", Json::Bool(is_error)),
        ])
    }

    fn tool(&mut self, name: &str, a: &Json) -> Result<Json, String> {
        let err = |e: diagonal_store::Error| e.to_string();
        let db = &self.db;
        match name {
            "row" => Ok(match db.row(req_str(a, "row")?) {
                Some(r) => Json::Object(r.fields.into_iter().map(|(k, v)| (k, v.into())).collect()),
                None => Json::Null,
            }),
            "get" => Ok(cell(
                db.get(req_str(a, "row")?, req_str(a, "column")?)
                    .map_err(err)?,
            )),
            "mirror" => Ok(pair(
                db.mirror(req_str(a, "row")?, req_str(a, "column")?)
                    .map_err(err)?,
            )),
            "diagonal" => {
                let diffs = db.diagonal(req_str(a, "row")?).map_err(err)?;
                let limit = opt_usize(a, "limit", 100);
                Ok(Json::object([
                    ("count", int(diffs.len())),
                    (
                        "differences",
                        Json::Array(
                            diffs
                                .into_iter()
                                .take(limit)
                                .map(|d| {
                                    Json::object([
                                        ("peer", Json::Str(d.peer)),
                                        ("values", pair(d.values)),
                                    ])
                                })
                                .collect(),
                        ),
                    ),
                ]))
            }
            "column" => {
                let col = db.column(req_str(a, "column")?).map_err(err)?;
                let limit = opt_usize(a, "limit", 100);
                Ok(Json::object([
                    ("count", int(col.len())),
                    (
                        "values",
                        Json::Array(
                            col.into_iter()
                                .take(limit)
                                .map(|(e, v)| {
                                    Json::object([("row", Json::Str(e)), ("value", Json::from(v))])
                                })
                                .collect(),
                        ),
                    ),
                ]))
            }
            "write" => {
                let ops = a
                    .get("ops")
                    .and_then(Json::as_array)
                    .ok_or("`ops` must be an array")?;
                let mut tx = Tx::new();
                for (i, op) in ops.iter().enumerate() {
                    add_op(&mut tx, op).map_err(|e| format!("op {i}: {e}"))?;
                }
                let n = tx.len();
                db.commit(tx).map_err(err)?;
                Ok(Json::object([("committed", int(n))]))
            }
            "aggregate" => {
                let agg = db.aggregate(req_str(a, "column")?).map_err(err)?;
                let num = |x: Option<f64>| x.map_or(Json::Null, Json::Float);
                Ok(Json::object([
                    ("count", Json::Int(agg.count as i64)),
                    ("sum", Json::Float(agg.sum)),
                    ("min", num(agg.min)),
                    ("max", num(agg.max)),
                    ("mean", num(agg.mean())),
                ]))
            }
            "stats" => {
                let st = db.stats();
                Ok(Json::object([
                    ("rows", int(st.entities)),
                    ("columns", int(st.keys)),
                    ("cells", int(st.cells())),
                    ("lanes", int(st.lanes.len())),
                    ("placement", Json::Str(db.placement().to_string())),
                    ("lane_imbalance", Json::Float(st.imbalance())),
                    ("wal_bytes", Json::Int(st.wal_bytes as i64)),
                ]))
            }
            _ => Err(format!("unknown tool {name:?}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use diagonal_store::{Durability, Options, Placement};

    struct TempDir(std::path::PathBuf);

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn server(name: &str) -> (Server, TempDir) {
        let dir =
            std::env::temp_dir().join(format!("diagonaldb-mcp-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let opts = Options {
            lanes: 5,
            placement: Placement::Diagonal,
            durability: Durability::Write,
            ..Options::default()
        };
        (
            Server::new(Store::open_paired(&dir, opts).unwrap()),
            TempDir(dir),
        )
    }

    fn call(srv: &mut Server, id: i64, tool: &str, args: &str) -> (String, bool) {
        let line = format!(
            r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/call","params":{{"name":"{tool}","arguments":{args}}}}}"#
        );
        let resp = Json::parse(&srv.handle_line(&line).unwrap()).unwrap();
        let result = resp.get("result").unwrap();
        let text = result.get("content").unwrap().as_array().unwrap()[0]
            .get("text")
            .unwrap()
            .as_str()
            .unwrap()
            .to_string();
        (text, result.get("isError") == Some(&Json::Bool(true)))
    }

    #[test]
    fn speaks_the_protocol() {
        let (mut srv, _dir) = server("protocol");
        let init = srv
            .handle_line(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}"#)
            .unwrap();
        assert!(init.contains(r#""protocolVersion":"2025-03-26""#));
        assert!(init.contains(r#""name":"diagonaldb""#));
        assert_eq!(
            srv.handle_line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#),
            None
        );
        let list = Json::parse(
            &srv.handle_line(r#"{"jsonrpc":"2.0","id":"a","method":"tools/list"}"#)
                .unwrap(),
        )
        .unwrap();
        let tools = list.get("result").unwrap().get("tools").unwrap();
        assert_eq!(tools.as_array().unwrap().len(), 8);
        assert_eq!(list.get("id"), Some(&Json::Str("a".into())));
        assert!(srv
            .handle_line(r#"{"jsonrpc":"2.0","id":3,"method":"nope"}"#)
            .unwrap()
            .contains("-32601"));
        assert!(srv.handle_line("{oops").unwrap().contains("-32700"));
        assert!(srv
            .handle_line("\u{feff}{\"jsonrpc\":\"2.0\",\"id\":9,\"method\":\"ping\"}")
            .unwrap()
            .contains("\"id\":9"));
        assert!(srv
            .handle_line(r#"{"jsonrpc":"2.0","id":4,"method":"ping"}"#)
            .unwrap()
            .contains(r#""result":{}"#));
    }

    #[test]
    fn resolves_a_difference_and_distinguishes_null_from_missing() {
        let (mut srv, _dir) = server("pairs");
        let (_, failed) = call(
            &mut srv,
            1,
            "write",
            r#"{"ops":[{"op":"set","row":"A","column":"B","value":null}]}"#,
        );
        assert!(!failed);
        let (text, failed) = call(&mut srv, 2, "mirror", r#"{"row":"A","column":"B"}"#);
        assert!(!failed);
        assert_eq!(
            text,
            r#"{"forward":{"present":true,"value":null},"reverse":{"present":false}}"#
        );
        let (text, _) = call(&mut srv, 3, "diagonal", r#"{"row":"A"}"#);
        assert!(text.contains(r#""peer":"B""#));
        let (_, failed) = call(
            &mut srv,
            4,
            "write",
            r#"{"ops":[{"op":"set","row":"B","column":"A","value":null}]}"#,
        );
        assert!(!failed);
        assert_eq!(
            call(&mut srv, 5, "diagonal", r#"{"row":"A"}"#).0,
            r#"{"count":0,"differences":[]}"#
        );
        assert_eq!(
            call(&mut srv, 6, "row", r#"{"row":"A"}"#).0,
            r#"{"A":0,"B":null}"#
        );
    }

    #[test]
    fn rejects_invalid_batches_atomically() {
        let (mut srv, _dir) = server("errors");
        let (_, failed) = call(
            &mut srv,
            1,
            "write",
            r#"{"ops":[{"op":"set","row":"A","column":"B","value":2},{"op":"set","row":"B","column":"A","value":{}}]}"#,
        );
        assert!(failed);
        assert_eq!(srv.store().row_id("A"), None);
        assert!(
            call(
                &mut srv,
                2,
                "write",
                r#"{"ops":[{"op":"set","row":"A","column":"A","value":0}]}"#
            )
            .1
        );
        assert!(call(&mut srv, 3, "unknown", "{}").1);
        assert!(call(&mut srv, 4, "row", "{}").1);
    }
}
