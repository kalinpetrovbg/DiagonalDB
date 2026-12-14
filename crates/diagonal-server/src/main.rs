//! Local TCP service. One authenticated principal per connection.
mod agents;
mod query;

use diagonal_store::agents::{AgentBook, Identity};

use diagonal_store::exchanges::ExchangeBook;
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

#[derive(Clone, Eq, PartialEq, Ord, PartialOrd)]
enum Principal {
    Site(String),
    Agent(Identity),
}

enum Backend {
    Deliveries(Box<ExchangeBook>),
    Agents(Box<AgentBook>),
}

type Keys = BTreeMap<Principal, String>;
const MAX_LINE: u64 = 1024;
const MAX_CONNECTIONS: usize = 32;
const USAGE: &str =
    "diagonal-server --data DIRECTORY --keys FILE [--agents] [--listen 127.0.0.1:7654]";

struct Server {
    keys: Keys,
    book: Mutex<Backend>,
    changed: Condvar,
    _lock: File,
}

fn token(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit())
}

fn principal(path: &[&str]) -> Option<Principal> {
    match path {
        [site] if query::identifier(site) => Some(Principal::Site(site.to_string())),
        [tenant, agent] => Identity::new(tenant, agent).ok().map(Principal::Agent),
        _ => None,
    }
}

fn keys(text: &str, agent_mode: bool) -> Result<Keys, &'static str> {
    let mut keys = Keys::new();
    let mut used = std::collections::BTreeSet::new();
    for line in text.lines().filter(|s| !s.trim().is_empty()) {
        let fields: Vec<_> = line.split_ascii_whitespace().collect();
        let (key, path) = fields.split_last().ok_or("invalid key file")?;
        let name = principal(path).ok_or("invalid principal")?;
        if matches!(name, Principal::Agent(_)) != agent_mode
            || !token(key)
            || !used.insert(*key)
            || keys.insert(name, key.to_string()).is_some()
        {
            return Err("invalid or duplicate principal or key");
        }
    }
    if keys.is_empty() {
        return Err("empty key file");
    }
    Ok(keys)
}

fn authenticate<'a>(keys: &'a Keys, request: &str) -> Option<&'a Principal> {
    let words: Vec<_> = request.split_ascii_whitespace().collect();
    let ["AUTH", path @ .., key] = words.as_slice() else {
        return None;
    };
    if !token(key) {
        return None;
    }
    let (name, expected) = keys.get_key_value(&principal(path)?)?;
    let diff = key
        .bytes()
        .zip(expected.bytes())
        .fold(0u8, |d, (a, b)| d | (a ^ b));
    (diff == 0).then_some(name)
}

// Never execute a partial last line after a disconnected write.
fn receive(reader: &mut impl BufRead) -> io::Result<Option<String>> {
    let mut bytes = Vec::new();
    let n = reader.take(MAX_LINE + 1).read_until(b'\n', &mut bytes)?;
    if n == 0 {
        return Ok(None);
    }
    if n as u64 > MAX_LINE || bytes.last() != Some(&b'\n') || !bytes.is_ascii() {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid line"));
    }
    Ok(Some(String::from_utf8(bytes).unwrap()))
}

fn dispatch(server: &Server, principal: &Principal, line: &str) -> Result<String, &'static str> {
    if let Principal::Agent(who) = principal {
        if line.split_ascii_whitespace().next() == Some("WATCH") {
            return agents::watch(server, who, line);
        }
    }
    let mut book = server.book.lock().map_err(|_| "STORAGE")?;
    match (&mut *book, principal) {
        (Backend::Deliveries(db), Principal::Site(site)) => query::execute(db, site, line),
        (Backend::Agents(db), Principal::Agent(who)) => {
            let before = db.revision(who);
            let result = agents::execute(db, who, line);
            if before != db.revision(who) {
                server.changed.notify_all();
            }
            result
        }
        _ => Err("AUTH"),
    }
}

fn serve(server: &Server, mut stream: TcpStream) -> io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;
    stream.set_nodelay(true)?;
    let mut input = BufReader::new(stream.try_clone()?);
    let Some(principal) = receive(&mut input)?.and_then(|line| authenticate(&server.keys, &line))
    else {
        return stream.write_all(b"ERR AUTH\n");
    };
    stream.write_all(b"OK 0 0 0\n")?;
    stream.set_read_timeout(Some(Duration::from_secs(60)))?;
    while let Some(line) = receive(&mut input)? {
        let result = dispatch(server, principal, &line);
        match result {
            Ok(response) => stream.write_all(response.as_bytes())?,
            Err(kind) => writeln!(stream, "ERR {kind}")?,
        }
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let (mut data, mut path) = (None, None);
    let mut agent_mode = false;
    let mut addr: SocketAddr = "127.0.0.1:7654".parse()?;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--version" | "-V" => {
                println!("diagonal-server {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            "--agents" => agent_mode = true,
            "--data" => data = Some(PathBuf::from(args.next().ok_or(USAGE)?)),
            "--keys" => path = Some(PathBuf::from(args.next().ok_or(USAGE)?)),
            "--listen" => addr = args.next().ok_or(USAGE)?.parse()?,
            "--help" => {
                println!("{USAGE}");
                return Ok(());
            }
            _ => return Err(USAGE.into()),
        }
    }
    if agent_mode && !addr.ip().is_loopback() {
        return Err("agent mode requires a loopback listener".into());
    }
    let keys = keys(&fs::read_to_string(path.ok_or(USAGE)?)?, agent_mode)?;
    let data = data.ok_or(USAGE)?;
    fs::create_dir_all(&data)?;
    let lock = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(data.join("server.lock"))?;
    lock.try_lock()
        .map_err(|_| "could not lock server directory")?;
    let listener = TcpListener::bind(addr)?;
    let backend = if agent_mode {
        let mut book = AgentBook::open(data)?;
        book.reconcile_access(keys.keys().filter_map(|p| match p {
            Principal::Agent(who) => Some(who),
            Principal::Site(_) => None,
        }))?;
        Backend::Agents(Box::new(book))
    } else {
        Backend::Deliveries(Box::new(ExchangeBook::open(data)?))
    };
    let server = Arc::new(Server {
        keys,
        book: Mutex::new(backend),
        changed: Condvar::new(),
        _lock: lock,
    });
    println!("LISTEN {}", listener.local_addr()?);
    io::stdout().flush()?;
    for socket in listener.incoming() {
        let Ok(socket) = socket else { continue };
        if Arc::strong_count(&server) > MAX_CONNECTIONS {
            continue;
        }
        let shared = Arc::clone(&server);
        std::thread::Builder::new().spawn(move || {
            let _ = serve(&shared, socket);
        })?;
    }
    Ok(())
}
