//! Loopback-only scalar adapter for matched standard benchmarks.
//! No authentication: run only in a disposable, network-isolated container.
use diagonal_store::{Durability, Options, Placement, Store, Tx, Value};
use std::io::{self, BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;

fn serve(db: &Store, mut socket: TcpStream) -> io::Result<()> {
    socket.set_nodelay(true)?;
    let reader = BufReader::new(socket.try_clone()?);
    for line in reader.lines() {
        let line = line?;
        let words: Vec<_> = line.split_ascii_whitespace().collect();
        let reply = match words.as_slice() {
            ["COMMAND"] => "READY".into(),
            ["GET", key] => match db.get(key, "value").map_err(io::Error::other)? {
                Some(Value::Int(v)) => v.to_string(),
                None => "MISSING".into(),
                _ => return Err(io::Error::other("unexpected value")),
            },
            ["SET", rest @ ..] if !rest.is_empty() && rest.len() % 2 == 0 => {
                let mut tx = Tx::new();
                for pair in rest.chunks_exact(2) {
                    let value: i64 = pair[1].parse().map_err(io::Error::other)?;
                    tx.set(pair[0], "value", value);
                }
                db.commit(tx).map_err(io::Error::other)?;
                "OK".into()
            }
            _ => return Err(io::Error::other("invalid benchmark command")),
        };
        writeln!(socket, "{reply}")?;
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.len() != 2 {
        return Err("usage: standard_wire DATA_DIR sync|write".into());
    }
    let durability = match args[1].as_str() {
        "sync" => Durability::Sync,
        "write" => Durability::Write,
        _ => return Err("unknown durability".into()),
    };
    let db = Arc::new(Store::open(
        &args[0],
        Options { lanes: 16, placement: Placement::Diagonal, durability, ..Options::default() },
    )?);
    let listener = TcpListener::bind(("127.0.0.1", 7658))?;
    for socket in listener.incoming() {
        let socket = socket?;
        let db = Arc::clone(&db);
        std::thread::spawn(move || {
            if let Err(e) = serve(&db, socket) {
                eprintln!("benchmark client failed: {e}");
            }
        });
    }
    Ok(())
}
