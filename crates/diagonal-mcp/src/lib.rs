//! A Model Context Protocol server over the DiagonalDB store.
//!
//! An AI agent (Claude, or any MCP client) starts `diagonaldb-mcp` and talks
//! to it with JSON-RPC 2.0 messages, one per line, over stdin and stdout. The
//! server offers the store's operations as tools: `row` and `column` (the
//! two directions of the Entity Matrix), `shape`, `get`, `write`,
//! `in_edges`, `out_edges`, `aggregate`, `nearest`, `history` and `stats`.

use std::collections::BTreeMap;

use diagonal_store::{Json, Key, Shape, Store, Tx, Value};

const TOOLS: &str = include_str!("tools.json");
const DEFAULT_PROTOCOL: &str = "2025-06-18";
const INSTRUCTIONS: &str = "DiagonalDB keeps every entity's table fields, JSON documents, \
graph edges, embeddings and history in one matrix. Read one entity whole with `row`; read one \
field or one shape across all entities with `column` or `shape`; follow relationships with \
`in_edges` and `out_edges`; find similar entities with `nearest`; write with `write` (atomic). \
Entity ids are free-form strings such as \"customer/42\".";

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

fn floats(args: &Json, key: &str) -> Result<Vec<f32>, String> {
    args.get(key)
        .and_then(Json::as_array)
        .ok_or_else(|| format!("`{key}` must be an array of numbers"))?
        .iter()
        .map(|x| {
            x.as_f64()
                .map(|f| f as f32)
                .ok_or_else(|| format!("`{key}` must contain only numbers"))
        })
        .collect()
}

/// A JSON value as a single cell value; objects and arrays become their text.
fn scalar(v: &Json) -> Value {
    match v {
        Json::Null => Value::Null,
        Json::Bool(b) => Value::Bool(*b),
        Json::Int(i) => Value::Int(*i),
        Json::Float(f) => Value::Float(*f),
        Json::Str(t) => Value::Str(t.clone()),
        other => Value::Str(other.to_string()),
    }
}

fn add_op(tx: &mut Tx, op: &Json) -> Result<(), String> {
    let kind = req_str(op, "op")?;
    let entity = req_str(op, "entity")?;
    match kind {
        "set" => {
            let path = req_str(op, "path")?;
            match op.get("value").ok_or("missing `value`")? {
                doc @ (Json::Object(_) | Json::Array(_)) => tx.set_doc(entity, path, doc.clone()),
                v => tx.set(entity, path, scalar(v)),
            };
        }
        "remove" => {
            tx.remove(entity, req_str(op, "path")?);
        }
        "link" => {
            let (label, target) = (req_str(op, "label")?, req_str(op, "target")?);
            match op.get("value") {
                Some(v) => tx.link_with(entity, label, target, scalar(v)),
                None => tx.link(entity, label, target),
            };
        }
        "unlink" => {
            tx.unlink(entity, req_str(op, "label")?, req_str(op, "target")?);
        }
        "set_vector" => {
            tx.set_vector(entity, req_str(op, "name")?, floats(op, "values")?);
        }
        "record" => {
            let bucket = op
                .get("bucket")
                .and_then(Json::as_i64)
                .ok_or("missing integer `bucket`")?;
            let value = op.get("value").ok_or("missing `value`")?;
            tx.record(entity, req_str(op, "name")?, bucket, scalar(value));
        }
        _ => return Err(format!("unknown op {kind:?}")),
    }
    Ok(())
}

impl Server {
    pub fn new(db: Store) -> Server {
        Server {
            db,
            tools: Json::parse(TOOLS).expect("tools.json is valid JSON"),
        }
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
            ("instructions", s(INSTRUCTIONS)),
        ])
    }

    fn call(&mut self, params: &Json) -> Json {
        let name = params.get("name").and_then(Json::as_str).unwrap_or("");
        let no_args = empty();
        let args = params.get("arguments").unwrap_or(&no_args);
        let result = if name == "row" {
            // Written straight from the cells, without a JSON tree.
            req_str(args, "entity").map(|e| self.db.row_json(e).unwrap_or_else(|| "null".into()))
        } else {
            self.tool(name, args).map(|v| v.to_string())
        };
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
            "column" => {
                let col = db.column(req_str(a, "path")?).map_err(err)?;
                let limit = opt_usize(a, "limit", 100);
                Ok(Json::object([
                    ("count", int(col.len())),
                    (
                        "values",
                        Json::Array(
                            col.into_iter()
                                .take(limit)
                                .map(|(e, v)| {
                                    Json::object([
                                        ("entity", Json::Str(e)),
                                        ("value", Json::from(v)),
                                    ])
                                })
                                .collect(),
                        ),
                    ),
                ]))
            }
            "shape" => {
                let name = req_str(a, "shape")?;
                let shape = Shape::parse(name).ok_or_else(|| {
                    format!("unknown shape {name:?}; use table, json, graph, vector or history")
                })?;
                let views = db.shape(shape);
                let limit = opt_usize(a, "limit", 20);
                Ok(Json::object([
                    ("count", int(views.len())),
                    (
                        "entities",
                        Json::Array(views.iter().take(limit).map(|v| v.to_json()).collect()),
                    ),
                ]))
            }
            "get" => Ok(db
                .get(req_str(a, "entity")?, req_str(a, "path")?)
                .map_err(err)?
                .map(Json::from)
                .unwrap_or(Json::Null)),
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
            "in_edges" => {
                let sources = db.in_edges(req_str(a, "entity")?, req_str(a, "label")?);
                let limit = opt_usize(a, "limit", 100);
                Ok(Json::object([
                    ("count", int(sources.len())),
                    (
                        "entities",
                        Json::Array(sources.into_iter().take(limit).map(Json::Str).collect()),
                    ),
                ]))
            }
            "out_edges" => {
                let label = a.get("label").and_then(Json::as_str);
                Ok(Json::Array(
                    db.out_edges(req_str(a, "entity")?, label)
                        .into_iter()
                        .map(|(l, t, v)| {
                            Json::object([
                                ("label", Json::Str(l)),
                                ("target", Json::Str(t)),
                                ("value", Json::from(v)),
                            ])
                        })
                        .collect(),
                ))
            }
            "aggregate" => {
                let agg = match a.get("path").and_then(Json::as_str) {
                    Some(path) => db.aggregate(path).map_err(err)?,
                    None => {
                        let series = req_str(a, "series")
                            .map_err(|_| "give `path`, or `series` and `bucket`".to_string())?;
                        let bucket = a
                            .get("bucket")
                            .and_then(Json::as_i64)
                            .ok_or("missing integer `bucket`")?;
                        db.aggregate_of(&Key::Series {
                            name: series.to_string(),
                            bucket,
                        })
                    }
                };
                let num = |x: Option<f64>| x.map_or(Json::Null, Json::Float);
                Ok(Json::object([
                    ("count", Json::Int(agg.count as i64)),
                    ("sum", Json::Float(agg.sum)),
                    ("min", num(agg.min)),
                    ("max", num(agg.max)),
                    ("mean", num(agg.mean())),
                ]))
            }
            "nearest" => {
                let hits = db.nearest(
                    req_str(a, "name")?,
                    &floats(a, "vector")?,
                    opt_usize(a, "k", 5),
                );
                Ok(Json::Array(
                    hits.into_iter()
                        .map(|(e, score)| {
                            Json::object([
                                ("entity", Json::Str(e)),
                                ("score", Json::Float(f64::from(score))),
                            ])
                        })
                        .collect(),
                ))
            }
            "history" => Ok(Json::Array(
                db.history(req_str(a, "entity")?, req_str(a, "name")?)
                    .into_iter()
                    .map(|(bucket, v)| {
                        Json::object([("bucket", Json::Int(bucket)), ("value", Json::from(v))])
                    })
                    .collect(),
            )),
            "stats" => {
                let st = db.stats();
                Ok(Json::object([
                    ("entities", int(st.entities)),
                    ("keys", int(st.keys)),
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
            placement: Placement::Shapes(1),
            durability: Durability::Write,
            ..Options::default()
        };
        (Server::new(Store::open(&dir, opts).unwrap()), TempDir(dir))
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
        assert_eq!(tools.as_array().unwrap().len(), 11);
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
    fn an_agent_writes_and_reads_all_shapes() {
        let (mut srv, _dir) = server("tools");
        let (text, is_err) = call(
            &mut srv,
            1,
            "write",
            r#"{"ops":[
                {"op":"set","entity":"customer/42","path":"plan","value":"pro"},
                {"op":"set","entity":"customer/42","path":"balance","value":120},
                {"op":"set","entity":"customer/42","path":"ticket","value":{"status":"open","items":[{"sku":"A7"}]}},
                {"op":"link","entity":"customer/42","label":"bought","target":"product/9"},
                {"op":"link","entity":"customer/7","label":"bought","target":"product/9"},
                {"op":"set_vector","entity":"customer/42","name":"embedding","values":[0.1,0.9]},
                {"op":"set_vector","entity":"customer/7","name":"embedding","values":[0.9,0.1]},
                {"op":"record","entity":"customer/42","name":"usage","bucket":20431,"value":340}
            ]}"#,
        );
        assert!(!is_err, "{text}");
        assert_eq!(text, r#"{"committed":8}"#);

        let (row, _) = call(&mut srv, 2, "row", r#"{"entity":"customer/42"}"#);
        assert!(row.contains(r#""plan":"pro""#), "{row}");
        assert!(
            row.contains(r#""ticket":{"items":[{"sku":"A7"}],"status":"open"}"#),
            "{row}"
        );
        assert!(row.contains(r#""bought":["product/9"]"#));
        assert!(row.contains(r#""usage":{"20431":340}"#));
        assert!(row.contains(r#""embedding":[0.1,0.9]"#), "{row}");

        let (col, _) = call(&mut srv, 3, "column", r#"{"path":"plan"}"#);
        assert_eq!(
            col,
            r#"{"count":1,"values":[{"entity":"customer/42","value":"pro"}]}"#
        );
        let (buyers, _) = call(
            &mut srv,
            4,
            "in_edges",
            r#"{"entity":"product/9","label":"bought"}"#,
        );
        assert_eq!(
            buyers,
            r#"{"count":2,"entities":["customer/42","customer/7"]}"#
        );
        let (near, _) = call(
            &mut srv,
            5,
            "nearest",
            r#"{"name":"embedding","vector":[1,0],"k":1}"#,
        );
        assert!(near.starts_with(r#"[{"entity":"customer/7""#), "{near}");
        let (agg, _) = call(&mut srv, 6, "aggregate", r#"{"path":"balance"}"#);
        assert!(
            agg.contains(r#""count":1,"#) && agg.contains(r#""sum":120.0"#),
            "{agg}"
        );
        let (day, _) = call(
            &mut srv,
            7,
            "aggregate",
            r#"{"series":"usage","bucket":20431}"#,
        );
        assert!(day.contains(r#""sum":340.0"#), "{day}");
        let (graph, _) = call(&mut srv, 8, "shape", r#"{"shape":"graph"}"#);
        assert!(graph.starts_with(r#"{"count":2,"#), "{graph}");
        let (stats, _) = call(&mut srv, 9, "stats", "{}");
        assert!(stats.contains(r#""placement":"shapes w=1""#), "{stats}");
        let (hist, _) = call(
            &mut srv,
            10,
            "history",
            r#"{"entity":"customer/42","name":"usage"}"#,
        );
        assert_eq!(hist, r#"[{"bucket":20431,"value":340}]"#);
    }

    #[test]
    fn mistakes_come_back_as_tool_errors() {
        let (mut srv, _dir) = server("errors");
        let (text, is_err) = call(&mut srv, 1, "nope", "{}");
        assert!(is_err && text.contains("unknown tool"));
        let (text, is_err) = call(&mut srv, 2, "row", "{}");
        assert!(is_err && text.contains("`entity`"));
        let (text, is_err) = call(
            &mut srv,
            3,
            "write",
            r#"{"ops":[{"op":"set","entity":"a","path":"ok","value":1},{"op":"set","entity":"a","path":"bad[","value":2}]}"#,
        );
        assert!(is_err && text.contains("invalid path"), "{text}");
        let (row, _) = call(&mut srv, 4, "row", r#"{"entity":"a"}"#);
        assert_eq!(row, "null", "nothing was written");
        let (text, is_err) = call(&mut srv, 5, "shape", r#"{"shape":"cube"}"#);
        assert!(is_err && text.contains("unknown shape"));
    }
}
