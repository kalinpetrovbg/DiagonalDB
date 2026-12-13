use diagonal_store::exchanges::ExchangeBook;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{Shutdown, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

struct Fixture {
    dir: PathBuf,
    child: Option<Child>,
    address: String,
    agents: bool,
}

impl Fixture {
    fn new(name: &str) -> Self {
        Self::with_mode(name, false)
    }

    fn with_mode(name: &str, agents: bool) -> Self {
        let dir = std::env::temp_dir().join(format!("diagonal-net-{}-{name}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let keys = format!(
            "London {}\nParis {}\nBerlin {}\n",
            "a".repeat(64),
            "b".repeat(64),
            "c".repeat(64)
        );
        let keys = if agents {
            [
                "west finance",
                "west accounting",
                "west sales",
                "east finance",
                "east accounting",
            ]
            .iter()
            .zip(["a", "b", "c", "d", "e"])
            .map(|(who, key)| format!("{who} {}\n", key.repeat(64)))
            .collect()
        } else {
            keys
        };
        fs::write(dir.join("keys"), keys).unwrap();
        let mut f = Self {
            dir,
            child: None,
            address: String::new(),
            agents,
        };
        f.start();
        f
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_diagonal-server"));
        if self.agents {
            cmd.arg("--agents");
        }
        cmd.arg("--keys")
            .arg(self.dir.join("keys"))
            .arg("--data")
            .arg(self.dir.join("db"))
            .args(["--listen", "127.0.0.1:0"])
            .stdout(Stdio::piped());
        cmd
    }

    fn start(&mut self) {
        assert!(self.child.is_none());
        let mut child = self.command().spawn().unwrap();
        let stdout = child.stdout.take().unwrap();
        self.child = Some(child);
        let line = BufReader::new(stdout).lines().next().unwrap().unwrap();
        self.address = line.strip_prefix("LISTEN ").unwrap().to_owned();
    }

    fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            child.wait().unwrap();
        }
    }

    fn socket(&self) -> Client {
        let socket = TcpStream::connect(&self.address).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        Client(BufReader::new(socket))
    }

    fn login(&self, site: &str, ch: &str) -> Client {
        let mut client = self.socket();
        client.expect(&format!("AUTH {site} {}", ch.repeat(64)), "OK 0 0 0");
        client
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.stop();
        let _ = fs::remove_dir_all(&self.dir);
    }
}

struct Client(BufReader<TcpStream>);

impl Client {
    fn expect(&mut self, query: &str, response: &str) {
        writeln!(self.0.get_mut(), "{query}").unwrap();
        for expected in response.lines() {
            let mut line = String::new();
            self.0.read_line(&mut line).unwrap();
            assert_eq!(line.trim_end(), expected);
        }
    }
}

#[test]
fn two_sites_reconnect_and_compare_with_the_embedded_book() {
    let mut db = Fixture::new("recover");
    let mut london = db.login("London", "a");
    let mut paris = db.login("Paris", "b");
    london.expect("REPORT day A London Paris 120", "OK 1 0 0");
    paris.expect("DIAGONAL", "OK 1 1 1\n1 day A London Paris 120 MISSING");
    paris.expect("REPORT day A London Paris 118", "OK 2 0 0");
    let open = "OK 2 1 1\n2 day A London Paris 120 118";
    london.expect("DIAGONAL", open);
    paris.expect("DIAGONAL", open);
    db.stop();
    let book = ExchangeBook::open(db.dir.join("db")).unwrap();
    let snapshot = book.diagonal("London").unwrap();
    assert_eq!(snapshot, book.diagonal("Paris").unwrap());
    assert_eq!(snapshot.revision, 2);
    assert_eq!(snapshot.deliveries.len(), 1);
    let item = &snapshot.deliveries[0];
    assert_eq!((item.sent, item.received), (Some(120), Some(118)));
    drop(book);
    db.start();
    let mut london = db.login("London", "a");
    let mut paris = db.login("Paris", "b");
    london.expect("PAIR day A", open);
    paris.expect("DIAGONAL", open);
    paris.expect("REPORT day A London Paris 120", "OK 3 0 0");
    paris.expect("REPORT day A London Paris 120", "OK 3 0 0");
    london.expect("DIAGONAL", "OK 3 0 0");
    paris.expect("DIAGONAL", "OK 3 0 0");
    paris.expect("DIAGONAL AT 2", open);
    london.expect("PAIR day A AT 2", open);
    paris.expect("HISTORY day A", "OK 3 3 1\n1 day A London Paris 120 MISSING\n2 day A London Paris 120 118\n3 day A London Paris 120 120");
}

#[test]
fn sessions_are_scoped_and_invalid_requests_leave_no_changes() {
    let db = Fixture::new("access");
    let locked = db
        .command()
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
        .wait_with_output()
        .unwrap();
    assert!(!locked.status.success());
    assert!(String::from_utf8_lossy(&locked.stderr).contains("lock server directory"));
    db.socket().expect("DIAGONAL", "ERR AUTH");
    db.socket()
        .expect(&format!("AUTH Paris {}", "a".repeat(64)), "ERR AUTH");
    let mut paris = db.login("Paris", "b");
    let mut berlin = db.login("Berlin", "c");
    paris.expect("REPORT day A London Paris NULL", "OK 1 0 0");
    berlin.expect("REPORT day A London Paris 1", "ERR ACCESS");
    berlin.expect("PAIR day A", "OK 1 0 0");
    berlin.expect("HISTORY day A", "OK 1 0 0");
    berlin.expect("DIAGONAL", "OK 1 0 0");
    berlin.expect("REPORT day A London Berlin 1", "ERR CONFLICT");
    paris.expect("DIAGONAL AT 2", "ERR REVISION");
    paris.expect("DIAGONAL London", "ERR SYNTAX");
    paris.expect(
        "REPORT day A London Paris 9223372036854775808",
        "ERR SYNTAX",
    );
    paris.expect("REPORT day A London Paris 40 extra", "ERR SYNTAX");
    paris.expect("PAIR day A", "OK 1 1 1\n1 day A London Paris MISSING NULL");
    paris.expect("REPORT day A London Paris MISSING", "OK 2 0 0");
    paris.expect("DIAGONAL", "OK 2 0 0");
    paris.expect(
        "PAIR day A",
        "OK 2 1 1\n2 day A London Paris MISSING MISSING",
    );
}

#[test]
fn incomplete_and_oversized_lines_never_commit() {
    let db = Fixture::new("partial");
    for tail in ["".to_owned(), " ".repeat(1100) + "\n"] {
        let mut client = db.login("London", "a");
        write!(client.0.get_mut(), "REPORT day A London Paris 12{tail}").unwrap();
        client.0.get_ref().shutdown(Shutdown::Write).unwrap();
        let mut line = String::new();
        assert!(!matches!(client.0.read_line(&mut line), Ok(n) if n > 0));
    }
    db.login("Paris", "b").expect("DIAGONAL", "OK 0 0 0");
}

#[test]
fn bound_agents_cannot_impersonate_or_cross_tenants_after_restart() {
    let mut db = Fixture::with_mode("agents", true);
    let login = |db: &Fixture, name: &str, ch: &str| db.login(name, ch);
    db.socket()
        .expect(&format!("AUTH east finance {}", "a".repeat(64)), "ERR AUTH");
    db.socket().expect(
        &format!("AUTH west accounting {}", "a".repeat(64)),
        "ERR AUTH",
    );
    db.socket()
        .expect(&format!("AUTH finance {}", "a".repeat(64)), "ERR AUTH");
    let mut finance = login(&db, "west finance", "a");
    let mut accounting = login(&db, "west accounting", "b");
    let mut other = login(&db, "west sales", "c");
    let mut twin = login(&db, "east finance", "d");
    let mut second = login(&db, "east accounting", "e");
    finance.expect("DIAGONAL", "ERR UNREGISTERED");
    finance.expect("REGISTER", "OK 1 1 0\nwest finance");
    finance.expect("REGISTER accounting", "ERR SYNTAX");
    finance.expect("RESOLVE accounting", "ERR NOT_FOUND");
    accounting.expect("REGISTER", "OK 2 1 0\nwest accounting");
    finance.expect("RESOLVE accounting", "OK 2 1 0\nwest accounting");
    other.expect("REGISTER", "OK 3 1 0\nwest sales");
    twin.expect("REGISTER", "OK 1 1 0\neast finance");
    second.expect("REGISTER", "OK 2 1 0\neast accounting");
    twin.expect("RESOLVE sales", "ERR NOT_FOUND");
    let create = "APPLY req1 EXPECT invoice-123 accounting s:posted - exact-v1";
    finance.expect(create, "OK 4 0 0");
    finance.expect("DIAGONAL", "OK 4 0 0");
    finance.expect("APPLY op1 REPORT invoice-123 FAILED", "ERR ACCESS");
    other.expect("APPLY op1 REPORT invoice-123 FAILED", "ERR NOT_FOUND");
    other.expect("CONTRACT invoice-123", "ERR NOT_FOUND");
    twin.expect("CONTRACT invoice-123", "ERR NOT_FOUND");
    second.expect("APPLY op1 REPORT invoice-123 FAILED", "ERR NOT_FOUND");
    twin.expect(create, "OK 3 0 0");
    second.expect("APPLY op1 REPORT invoice-123 s:posted", "OK 4 0 0");
    accounting.expect("APPLY op1 REPORT invoice-123 FAILED", "OK 5 0 0");
    let open =
        "OK 5 1 1\n5 invoice-123 finance accounting s:posted FAILED - exact-v1 MISMATCHED FAILED";
    accounting.expect("CONTRACT invoice-123", open);
    finance.expect("DIAGONAL", open);
    other.expect("DIAGONAL", "OK 5 0 0");
    twin.expect("DIAGONAL", "OK 4 0 0");
    db.stop();
    // Credentials rotate independently of the registered principal and role.
    let path = db.dir.join("keys");
    let keys = fs::read_to_string(&path)
        .unwrap()
        .replace(&"b".repeat(64), &"f".repeat(64));
    fs::write(path, keys).unwrap();
    db.start();
    db.socket().expect(
        &format!("AUTH west accounting {}", "b".repeat(64)),
        "ERR AUTH",
    );
    let mut accounting = login(&db, "west accounting", "f");
    let mut finance = login(&db, "west finance", "a");
    let mut other = login(&db, "west sales", "c");
    other.expect("CONTRACT invoice-123", "ERR NOT_FOUND");
    finance.expect("RESOLVE accounting", "OK 2 1 0\nwest accounting");
    accounting.expect("DIAGONAL", open);
    finance.expect("APPLY reply CORRECT invoice-123 5 s:posted", "ERR ACCESS");
    accounting.expect("APPLY reply CORRECT invoice-123 5 s:posted", "OK 6 0 0");
    accounting.expect("APPLY op1 REPORT invoice-123 FAILED", "OK 5 0 0");
    finance.expect("DIAGONAL", "OK 6 0 0");
    accounting.expect("DIAGONAL", "OK 6 0 0");
    finance.expect(
        "APPLY req2 EXPECT ack accounting NULL 0 exact-v1",
        "OK 7 0 0",
    );
    finance.expect(
        "DIAGONAL",
        "OK 8 1 1\n8 ack finance accounting NULL MISSING 0 exact-v1 OVERDUE DEADLINE",
    );
    accounting.expect("APPLY acked REPORT ack NULL", "OK 9 0 0");
    finance.expect("DIAGONAL", "OK 9 0 0");
}

#[test]
fn watch_resumes_after_both_clients_and_server_disconnect() {
    let mut db = Fixture::with_mode("watch", true);
    let mut a = db.login("west finance", "a");
    let mut b = db.login("west accounting", "b");
    let mut observer = db.login("west sales", "c");
    let mut twin = db.login("east finance", "d");
    a.expect("REGISTER", "OK 1 1 0\nwest finance");
    b.expect("REGISTER", "OK 2 1 0\nwest accounting");
    observer.expect("REGISTER", "OK 3 1 0\nwest sales");
    twin.expect("REGISTER", "OK 1 1 0\neast finance");
    a.expect(
        "APPLY open EXPECT inv accounting i:100 - exact-v1",
        "OK 4 0 0",
    );
    a.expect("WATCH west/finance/4 1", "OK 4 0 0");
    a.expect("WATCH west/finance/4 10001", "ERR LIMIT");
    a.expect("WATCH west/accounting/4 0", "ERR CURSOR");
    a.expect("WATCH west/finance/55 0", "ERR RESYNC");
    let opened = "OK 5 1 0\nOPENED 5 inv finance accounting i:100 i:98 - exact-v1 MISMATCHED VALUE";
    std::thread::scope(|s| {
        let waiting = s.spawn(|| a.expect("WATCH west/finance/4 3000", opened));
        b.expect("APPLY report REPORT inv i:98", "OK 5 0 0");
        waiting.join().unwrap();
    });
    a.expect("WATCH west/finance/4 0", opened);
    observer.expect("WATCH west/sales/0 0", "OK 5 0 0");
    twin.expect("WATCH east/finance/0 0", "OK 1 0 0");
    twin.expect("WATCH west/finance/4 0", "ERR CURSOR");
    drop(a);
    b.expect("APPLY diff CORRECT inv 5 i:99", "OK 6 0 0");
    b.expect("APPLY diff CORRECT inv 5 i:99", "OK 6 0 0");
    db.stop();
    db.start();
    let mut a = db.login("west finance", "a");
    let mut b = db.login("west accounting", "b");
    b.expect("APPLY fix CORRECT inv 6 i:100", "OK 7 0 0");
    let replay="OK 7 2 0\nCHANGED 6 inv finance accounting i:100 i:99 - exact-v1 MISMATCHED VALUE\nRESOLVED 7 inv finance accounting i:100 i:100 - exact-v1 RESOLVED -";
    a.expect("WATCH west/finance/5 0", replay);
    a.expect("WATCH west/finance/7 0", "OK 7 0 0");
    a.expect("DIAGONAL", "OK 7 0 0");
    a.expect(
        "APPLY due EXPECT task accounting NULL 0 exact-v1",
        "OK 8 0 0",
    );
    a.expect(
        "WATCH west/finance/7 100",
        "OK 9 1 0\nOVERDUE 9 task finance accounting NULL MISSING 0 exact-v1 OVERDUE DEADLINE",
    );
    b.expect(
        "WATCH west/accounting/8 0",
        "OK 9 1 0\nOVERDUE 9 task finance accounting NULL MISSING 0 exact-v1 OVERDUE DEADLINE",
    );
}

#[test]
fn historical_reads_require_present_and_past_access() {
    let mut db = Fixture::with_mode("history", true);
    let path = db.dir.join("keys");
    let keys = fs::read_to_string(&path).unwrap();
    let mut a = db.login("west finance", "a");
    let mut b = db.login("west accounting", "b");
    a.expect("REGISTER", "OK 1 1 0\nwest finance");
    b.expect("REGISTER", "OK 2 1 0\nwest accounting");
    a.expect(
        "APPLY open EXPECT inv accounting NULL - exact-v1",
        "OK 3 0 0",
    );
    b.expect("APPLY attempt REPORT inv FAILED", "OK 4 0 0");
    db.stop();
    let disabled = keys
        .lines()
        .filter(|l| !l.starts_with("west accounting "))
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(&path, disabled).unwrap();
    db.start();
    db.socket().expect(
        &format!("AUTH west accounting {}", "b".repeat(64)),
        "ERR AUTH",
    );
    let mut a = db.login("west finance", "a");
    a.expect(
        "APPLY other EXPECT later accounting NULL - exact-v1",
        "ERR EXECUTOR",
    );
    a.expect("APPLY stop WITHDRAW inv", "OK 6 0 0");
    db.stop();
    fs::write(path, keys).unwrap();
    db.start();
    let mut b = db.login("west accounting", "b");
    b.expect("WATCH west/accounting/4 0", "ERR RESYNC");
    b.expect("DIAGONAL AT 1", "ERR ACCESS");
    b.expect(
        "DIAGONAL AT 4",
        "OK 4 1 1\n4 inv finance accounting NULL FAILED - exact-v1 MISMATCHED FAILED",
    );
    b.expect("CONTRACT inv AT 5", "ERR ACCESS");
    b.expect("DIAGONAL AT 6", "ERR ACCESS");
    b.expect("DIAGONAL AT 8", "ERR REVISION");
    b.expect(
        "CONTRACT inv AT 7",
        "OK 6 1 1\n6 inv finance accounting NULL FAILED - exact-v1 WITHDRAWN -",
    );
    b.expect("DIAGONAL", "OK 7 0 0");
}
