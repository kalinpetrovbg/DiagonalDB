//! Run the same disagreement under six policies in a fresh temporary book.
use diagonal_store::agents::{
    resolution::Policy, Action, AgentBook, Identity, Outcome::Integer, Status,
};
use std::fs;

fn main() {
    let path = std::env::temp_dir().join(format!("diagonal-resolution-{}", std::process::id()));
    fs::create_dir(&path).expect("a fresh example directory");
    let mut book = AgentBook::open_policy_book(&path).unwrap();
    let principal = |name| Identity::new("demo", name).unwrap();
    let sales = principal("sales");
    let stock = principal("inventory");
    for name in [
        "sales",
        "inventory",
        "reviewer",
        "ledger",
        "verifier",
        "east",
        "west",
        "central",
    ] {
        book.register(&principal(name)).unwrap();
    }
    let base = || Policy {
        reviewer: "reviewer".into(),
        ..Policy::default()
    };
    let cases = [
        (
            "regulated",
            Policy {
                require_human: true,
                tolerance: Some(2),
                ..base()
            },
            vec![("reviewer", 99)],
        ),
        (
            "estimate",
            Policy {
                tolerance: Some(2),
                ..base()
            },
            vec![],
        ),
        (
            "registry",
            Policy {
                authority: Some("ledger".into()),
                ..base()
            },
            vec![("ledger", 100)],
        ),
        (
            "recount",
            Policy {
                verifier: Some("verifier".into()),
                ..base()
            },
            vec![("verifier", 98)],
        ),
        (
            "panel",
            Policy {
                voters: ["east", "west", "central"].map(String::from).into(),
                ..base()
            },
            vec![("east", 98), ("west", 100), ("central", 98)],
        ),
        (
            "agreement",
            Policy {
                allow_consensus: true,
                ..base()
            },
            vec![("sales", 99), ("inventory", 99)],
        ),
    ];
    for (id, policy, statements) in cases {
        book.apply(
            &sales,
            &format!("new-{id}"),
            Action::Govern {
                id: id.into(),
                executor: "inventory".into(),
                expected: Integer(100),
                deadline: None,
                policy: Box::new(policy),
            },
        )
        .unwrap();
        book.apply(
            &stock,
            &format!("report-{id}"),
            Action::Report {
                id: id.into(),
                outcome: Integer(98),
            },
        )
        .unwrap();
        let before = book.verify(&sales).unwrap().contracts.len();
        for (actor, value) in statements {
            let who = principal(actor);
            let (version, _) = book.review_request(&who, id).unwrap();
            let reference = if actor == "verifier" {
                // SHA-256 of the synthetic record "stock,recount,98" without a newline.
                "de9c7e201b59ee0ed6f7f7078b8e7eeb4556763c84fdc82195c4fcac810f6e6f"
            } else {
                "demo-receipt"
            };
            book.apply(
                &who,
                &format!("vote-{id}"),
                Action::Attest {
                    id: id.into(),
                    version,
                    value: Integer(value),
                    reference: reference.into(),
                },
            )
            .unwrap();
        }
        let c = book.contract(&sales, id).unwrap();
        assert_eq!(c.status, Status::Settled);
        assert!(book.verify(&sales).unwrap().contracts.is_empty());
        assert!(book.verify(&stock).unwrap().contracts.is_empty());
        let review = c.review.as_ref().unwrap();
        println!(
            "{id:<12} {:?}  expected {}  reported {}  accepted {}  open {before} -> 0",
            review.method.unwrap(),
            c.expected,
            c.reported.as_ref().unwrap(),
            review.accepted.as_ref().unwrap()
        );
    }
    drop(book);
    fs::remove_dir_all(path).unwrap();
}
