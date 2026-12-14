use super::{agent, command, Action, AgentBook, Identity, Outcome, Status, Temp};
use diagonal_store::agents::resolution::{Method, Policy, ReviewReason};
use diagonal_store::agents::Kind;
use Outcome::Integer;

const RECOUNT: &str = "de9c7e201b59ee0ed6f7f7078b8e7eeb4556763c84fdc82195c4fcac810f6e6f";

fn who(name: &str) -> Identity {
    agent("north", name)
}

fn setup(dir: &Temp) -> AgentBook {
    let mut book = AgentBook::open_policy_book(&dir.0).unwrap();
    for name in [
        "sales",
        "warehouse",
        "human",
        "ledger",
        "scanner",
        "a",
        "b",
        "c",
        "d",
    ] {
        book.register(&who(name)).unwrap();
    }
    book
}

fn policy() -> Policy {
    Policy {
        reviewer: "human".into(),
        ..Policy::default()
    }
}

fn govern(id: &str, policy: Policy) -> Action {
    Action::Govern {
        id: id.into(),
        executor: "warehouse".into(),
        expected: Integer(100),
        deadline: Some(50),
        policy: Box::new(policy),
    }
}

fn open(book: &mut AgentBook, id: &str, policy: Policy, reported: Outcome) -> u64 {
    book.apply(&who("sales"), id, govern(id, policy)).unwrap();
    book.apply(
        &who("warehouse"),
        id,
        Action::Report {
            id: id.into(),
            outcome: reported,
        },
    )
    .unwrap()
}

fn vote(id: &str, version: u64, n: i64) -> Action {
    Action::Attest {
        id: id.into(),
        version,
        value: Integer(n),
        reference: RECOUNT.into(),
    }
}

fn method(book: &AgentBook, id: &str) -> Method {
    book.contract(&who("sales"), id)
        .unwrap()
        .review
        .as_ref()
        .unwrap()
        .method
        .unwrap()
}

#[test]
fn priority_and_boundary_are_fixed_before_the_report() {
    let dir = Temp::new("priority");
    let mut book = setup(&dir);
    let mut p = Policy {
        tolerance: Some(2),
        authority: Some("ledger".into()),
        verifier: Some("scanner".into()),
        voters: ["a", "b", "c"].map(String::from).into(),
        allow_consensus: true,
        ..policy()
    };
    open(&mut book, "near", p.clone(), Integer(98));
    assert_eq!(method(&book, "near"), Method::Tolerance);
    let c = book.contract(&who("sales"), "near").unwrap();
    assert_eq!(c.status, Status::Settled);
    assert_eq!(c.expected, Integer(100));
    assert_eq!(c.reported, Some(Integer(98)));
    assert_eq!(c.review.as_ref().unwrap().accepted, Some(Integer(98)));
    assert!(book.verify(&who("warehouse")).unwrap().contracts.is_empty());

    let v = open(&mut book, "far", p.clone(), Integer(97));
    assert_eq!(method(&book, "far"), Method::Authority);
    assert_eq!(
        book.apply(&who("scanner"), "bad", vote("far", v, 99)),
        Err("NOT_FOUND")
    );
    assert_eq!(
        book.apply(&who("human"), "bad", vote("far", v, 99)),
        Err("ACCESS")
    );
    book.apply(&who("ledger"), "decision", vote("far", v, 99))
        .unwrap();
    assert_eq!(
        book.contract(&who("sales"), "far")
            .unwrap()
            .review
            .as_ref()
            .unwrap()
            .accepted,
        Some(Integer(99))
    );
    p.require_human = true;
    open(&mut book, "critical", p.clone(), Integer(99));
    assert_eq!(
        method(&book, "critical"),
        Method::Manual(ReviewReason::Required)
    );
    p.require_human = false;
    for (id, value) in [
        ("failed", Outcome::Failed),
        ("unknown", Outcome::Unknown),
        ("null", Outcome::Null),
        ("text", Outcome::Code("100".into())),
    ] {
        open(&mut book, id, p.clone(), value);
        assert_eq!(
            method(&book, id),
            Method::Manual(ReviewReason::UnusableReport)
        );
    }
    open(&mut book, "plain", policy(), Integer(98));
    assert_eq!(
        method(&book, "plain"),
        Method::Manual(ReviewReason::NoAutomaticRule)
    );
    p.tolerance = Some(u64::MAX - 1);
    let mut action = govern("limit", p);
    if let Action::Govern { expected, .. } = &mut action {
        *expected = Integer(i64::MIN);
    }
    book.apply(&who("sales"), "limit", action).unwrap();
    book.apply(
        &who("warehouse"),
        "limit",
        Action::Report {
            id: "limit".into(),
            outcome: Integer(i64::MAX),
        },
    )
    .unwrap();
    assert_eq!(method(&book, "limit"), Method::Authority);
}

#[test]
fn evidence_preserves_both_statements_and_survives_replay() {
    let dir = Temp::new("verified");
    let mut book = setup(&dir);
    let p = Policy {
        verifier: Some("scanner".into()),
        allow_consensus: true,
        ..policy()
    };
    let v = open(&mut book, "stock", p, Integer(98));
    let sales = who("sales");
    let warehouse = who("warehouse");
    let scanner = who("scanner");
    assert_eq!(
        book.review_request(&scanner, "stock"),
        Ok((v, Method::Evidence))
    );
    assert_eq!(book.contract(&scanner, "stock"), Err("NOT_FOUND"));
    assert_eq!(
        book.apply(
            &warehouse,
            "fix",
            command(&format!("CORRECT stock {v} i:100"))
        ),
        Err("POLICY_LOCKED")
    );
    assert_eq!(
        book.apply(&sales, "close", command("WITHDRAW stock")),
        Err("POLICY_LOCKED")
    );
    assert_eq!(
        book.apply(&sales, "wrong", vote("stock", v, 100)),
        Err("ACCESS")
    );
    for value in [
        Outcome::Unknown,
        Outcome::Failed,
        Outcome::Code("98".into()),
    ] {
        let action = Action::Attest {
            id: "stock".into(),
            version: v,
            value,
            reference: "record".into(),
        };
        assert_eq!(book.apply(&scanner, "bad", action), Err("INVALID_DECISION"));
    }
    let missing = Action::Attest {
        id: "stock".into(),
        version: v,
        value: Integer(98),
        reference: "no-artifact".into(),
    };
    assert_eq!(book.apply(&scanner, "bad", missing), Err("EVIDENCE_DIGEST"));
    let mut bad = vote("stock", v, 98);
    if let Action::Attest { reference, .. } = &mut bad {
        *reference = "two tokens".into();
    }
    assert_eq!(book.apply(&scanner, "bad", bad), Err("SYNTAX"));
    let other = agent("south", "scanner");
    book.register(&other).unwrap();
    assert_eq!(
        book.apply(&other, "wrong", vote("stock", v, 98)),
        Err("NOT_FOUND")
    );
    let r = book
        .apply(&scanner, "evidence", vote("stock", v, 98))
        .unwrap();
    assert_eq!(r, v + 1);
    book.seal().unwrap();
    book.compact().unwrap();
    drop(book);
    let mut book = AgentBook::open_policy_book(&dir.0).unwrap();
    assert_eq!(
        book.apply(&scanner, "evidence", vote("stock", v, 98)),
        Ok(r)
    );
    assert_eq!(
        book.apply(&scanner, "evidence", vote("stock", v, 100)),
        Err("KEY_REUSE")
    );
    for actor in [&sales, &warehouse] {
        let old = book.at(actor, v).unwrap();
        assert_eq!(old.contracts.len(), 1);
        assert_eq!(old.contracts[0].review.as_ref().unwrap().accepted, None);
        let now = book.verify(actor).unwrap();
        assert!(now.contracts.is_empty());
        assert_eq!(now.affected_peers, 0);
        let events = book.changes_since(actor, v).unwrap().events;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, Kind::Resolved);
        let c = book.contract_at(actor, "stock", r).unwrap();
        assert_eq!(c, events[0].contract);
        assert_eq!(c.status, Status::Settled);
        assert_eq!(c.expected, Integer(100));
        assert_eq!(c.reported, Some(Integer(98)));
        let review = c.review.unwrap();
        assert_eq!(review.accepted, Some(Integer(98)));
        assert_eq!(review.statements["scanner"].reference, RECOUNT);
    }
}

#[test]
fn fixed_quorum_counts_principals_once_and_never_uses_a_plurality() {
    let dir = Temp::new("quorum");
    let mut book = setup(&dir);
    let p = Policy {
        voters: ["a", "b", "c", "d"].map(String::from).into(),
        allow_consensus: true,
        ..policy()
    };
    let v = open(&mut book, "tie", p.clone(), Integer(98));
    assert_eq!(method(&book, "tie"), Method::Quorum);
    let first = book.apply(&who("a"), "v", vote("tie", v, 98)).unwrap();
    assert_eq!(book.apply(&who("a"), "v", vote("tie", v, 98)), Ok(first));
    assert_eq!(
        book.apply(&who("a"), "twice", vote("tie", first, 98)),
        Err("ALREADY_VOTED")
    );
    assert_eq!(book.apply(&who("b"), "v", vote("tie", v, 98)), Err("STALE"));
    assert_eq!(
        book.review_request(&who("b"), "tie"),
        Ok((first, Method::Quorum))
    );
    let second = book.apply(&who("b"), "v", vote("tie", first, 98)).unwrap();
    assert_eq!(book.verify(&who("sales")).unwrap().contracts.len(), 1);
    drop(book);
    let mut book = AgentBook::open_policy_book(&dir.0).unwrap();
    let third = book
        .apply(&who("c"), "v", vote("tie", second, 100))
        .unwrap();
    let fourth = book.apply(&who("d"), "v", vote("tie", third, 100)).unwrap();
    assert_eq!(method(&book, "tie"), Method::Manual(ReviewReason::Deadlock));
    book.apply(&who("human"), "rule", vote("tie", fourth, 99))
        .unwrap();
    let review = book
        .contract(&who("sales"), "tie")
        .unwrap()
        .review
        .as_ref()
        .unwrap();
    assert_eq!(review.accepted, Some(Integer(99)));
    assert_eq!(review.statements.len(), 5);
    assert_eq!(review.initial, Some(Method::Quorum));
    let mut v = open(&mut book, "majority", p, Integer(98));
    for name in ["b", "c", "a"] {
        v = book
            .apply(&who(name), "count", vote("majority", v, 98))
            .unwrap();
    }
    assert!(book.verify(&who("sales")).unwrap().contracts.is_empty());
    assert_eq!(
        book.apply(&who("d"), "count", vote("majority", v, 100)),
        Err("NO_DISPUTE")
    );
}

#[test]
fn both_sides_must_explicitly_agree_or_escalate() {
    let dir = Temp::new("consensus");
    let mut book = setup(&dir);
    let p = Policy {
        allow_consensus: true,
        ..policy()
    };
    for (id, second) in [("agree", 99), ("split", 100)] {
        let v = open(&mut book, id, p.clone(), Integer(98));
        assert_eq!(method(&book, id), Method::Consensus);
        let r = book
            .apply(&who("sales"), &format!("yes-{id}"), vote(id, v, 99))
            .unwrap();
        assert_eq!(book.verify(&who("sales")).unwrap().contracts.len(), 1);
        book.apply(&who("warehouse"), &format!("yes-{id}"), vote(id, r, second))
            .unwrap();
    }
    assert_eq!(
        book.contract(&who("sales"), "agree").unwrap().status,
        Status::Settled
    );
    assert_eq!(
        method(&book, "split"),
        Method::Manual(ReviewReason::Deadlock)
    );
    let p = Policy {
        authority: Some("ledger".into()),
        ..policy()
    };
    let v = open(&mut book, "offline", p, Integer(98));
    let r = book
        .apply(
            &who("sales"),
            "route",
            Action::Escalate {
                id: "offline".into(),
                version: v,
                reference: "outage".into(),
            },
        )
        .unwrap();
    assert_eq!(
        method(&book, "offline"),
        Method::Manual(ReviewReason::Escalated)
    );
    assert_eq!(
        book.apply(&who("ledger"), "late", vote("offline", r, 98)),
        Err("NOT_FOUND")
    );
    book.apply(&who("human"), "review", vote("offline", r, 100))
        .unwrap();
    let remaining = book.verify(&who("sales")).unwrap();
    assert_eq!(remaining.contracts.len(), 1);
    assert_eq!(remaining.contracts[0].id, "split");
}

#[test]
fn policy_books_reject_invalid_roles_and_legacy_bypasses() {
    let dir = Temp::new("isolation");
    let mut legacy = dir.open();
    let sales = who("sales");
    legacy.register(&sales).unwrap();
    assert_eq!(
        legacy.apply(&sales, "x", govern("x", policy())),
        Err("POLICY_BOOK_REQUIRED")
    );
    let mut book = setup(&dir);
    assert_eq!(
        book.apply(&sales, "x", command("EXPECT x warehouse i:100 - exact-v1")),
        Err("POLICY_REQUIRED")
    );
    for p in [
        Policy {
            reviewer: "sales".into(),
            ..policy()
        },
        Policy {
            authority: Some("unknown".into()),
            ..policy()
        },
        Policy {
            verifier: Some("human".into()),
            ..policy()
        },
        Policy {
            voters: ["a", "b"].map(String::from).into(),
            ..policy()
        },
    ] {
        assert_eq!(book.apply(&sales, "x", govern("x", p)), Err("POLICY"));
    }
    book.apply(&sales, "x", govern("x", policy())).unwrap();
    book.advance("north", 50).unwrap();
    assert_eq!(book.contract(&sales, "x").unwrap().status, Status::Overdue);
    book.apply(&who("warehouse"), "r", command("REPORT x i:100"))
        .unwrap();
    assert_eq!(book.contract(&sales, "x").unwrap().status, Status::Resolved);
    assert!(book.verify(&sales).unwrap().contracts.is_empty());
    assert_eq!(legacy.revision(&sales), Ok(1));
}
