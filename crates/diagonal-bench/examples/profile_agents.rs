//! P05 profiling harness, not a throughput comparison. Run on disposable data.
use diagonal_store::agents::{Action, AgentBook, Identity, Snapshot};
use diagonal_store::{Options, Store, Tx};
use std::alloc::{GlobalAlloc, Layout, System};
use std::hint::black_box;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Barrier, Mutex};
use std::time::Instant;

struct Allocator;
static ENABLED: AtomicBool = AtomicBool::new(false);
static CALLS: AtomicU64 = AtomicU64::new(0);
static BYTES: AtomicU64 = AtomicU64::new(0);
unsafe impl GlobalAlloc for Allocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if ENABLED.load(Relaxed) {
            CALLS.fetch_add(1, Relaxed);
            BYTES.fetch_add(layout.size() as u64, Relaxed);
        }
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        if ENABLED.load(Relaxed) {
            CALLS.fetch_add(1, Relaxed);
            BYTES.fetch_add(size as u64, Relaxed);
        }
        unsafe { System.realloc(ptr, layout, size) }
    }
}
#[global_allocator]
static ALLOC: Allocator = Allocator;

fn actor(i: usize) -> Identity { Identity::new("bench", &format!("a{i:05}")).unwrap() }
fn apply(book: &mut AgentBook, who: &Identity, key: &str, cmd: &str) -> u64 {
    let parts: Vec<_> = cmd.split_ascii_whitespace().collect();
    book.apply(who,key,Action::try_from(parts.as_slice()).unwrap()).unwrap()
}
fn ns(start: Instant) -> u128 { start.elapsed().as_nanos() }
fn row(out: &mut String, view: &Snapshot) {
    use std::fmt::Write;
    write!(out,"OK {} {}",view.revision,view.affected_peers).unwrap();
    for c in &view.contracts {
        let report=c.reported.as_ref().map_or_else(||"MISSING".into(),ToString::to_string);
        let deadline=c.deadline.map_or_else(||"-".into(),|d|d.to_string());
        let status=format!("{:?}",c.status).to_ascii_uppercase();
        let reason=c.reason().map_or_else(||"-".into(),|r|format!("{r:?}").to_ascii_uppercase());
        write!(out,"|{} {} {} {} {} {report} {deadline} exact-v1 {status} {reason}",
               c.revision,c.id,c.requester,c.executor,c.expected).unwrap();
    }
}
fn setup(path: &str, density: usize, n: usize) {
    let mut b=AgentBook::open(path).unwrap();
    for i in 0..100 { b.register(&actor(i)).unwrap(); }
    let hot=actor(0);
    for i in 0..n {
        let owner=actor(1+i%99);
        let id=format!("t{i:08}");
        apply(&mut b,&owner,&format!("e{i}"),&format!("EXPECT {id} a00000 i:100 - exact-v1"));
        let val=if i*10000/n<density {98} else {100};
        apply(&mut b,&hot,&format!("r{i}"),&format!("REPORT {id} i:{val}"));
    }
    let v=b.verify(&hot).unwrap();
    assert_eq!(v.contracts.len(),(n*density).div_ceil(10000));
    println!("fixture rows={} conflicts={} density_bp={density}",n,v.contracts.len());
    b.seal().unwrap();
}
#[inline(never)]
fn profile_workload(b: &AgentBook, hot: &Identity, samples: usize) {
    for _ in 0..samples {
        let view=b.diagonal(hot).unwrap();
        let mut out=String::new();
        row(&mut out,&view);
        black_box(out);
    }
}
fn reads(path: &str, samples: usize, simple: bool) {
    let b=AgentBook::open(path).unwrap();
    let hot=actor(0);
    let expected=b.verify(&hot).unwrap();
    if simple { profile_workload(&b,&hot,samples); return; }
    for _ in 0..20 { black_box(b.diagonal(&hot).unwrap()); }
    println!("sample,rows,count_ns,list_ns,setup_ns,index_ns,materialize_ns,counts_ns,serialize_ns,bytes");
    for i in 0..samples {
        let t=Instant::now();
        let counts=b.bench_counts(&hot).unwrap();
        let count_ns=ns(t);
        assert_eq!(counts,(expected.revision,expected.contracts.len(),expected.affected_peers));
        let t=Instant::now();
        let view=b.diagonal(&hot).unwrap();
        let list_ns=ns(t);
        let (staged, [setup,index,materialize,counts])=b.bench_diagonal_stages(&hot).unwrap();
        assert_eq!(staged,view);
        assert_eq!(view,expected);
        let t=Instant::now();
        let mut out=String::new();
        row(&mut out,&view);
        let serialize=ns(t);
        println!("{i},{},{count_ns},{list_ns},{setup},{index},{materialize},{counts},{serialize},{}",
                 view.contracts.len(),out.len());
        black_box(out);
    }
    for mode in ["count","list","serialize"] {
        CALLS.store(0,Relaxed); BYTES.store(0,Relaxed);
        ENABLED.store(true,Relaxed);
        for _ in 0..samples {
            match mode {
                "count"=>{black_box(b.bench_counts(&hot).unwrap());}
                "list"=>{black_box(b.diagonal(&hot).unwrap());}
                _=>{let mut out=String::new();row(&mut out,&expected);black_box(out);}
            }
        }
        ENABLED.store(false,Relaxed);
        eprintln!("ALLOC,{mode},{samples},{},{}",CALLS.load(Relaxed),BYTES.load(Relaxed));
    }
}
fn locks(path: &str, samples: usize, clients: usize) {
    let b=Mutex::new(AgentBook::open(path).unwrap());
    let barrier=Barrier::new(clients);
    let all=std::thread::scope(|s| {
        let mut workers=Vec::new();
        for w in 0..clients {
            let b=&b;let barrier=&barrier;
            workers.push(s.spawn(move|| {
                let hot=actor(0);
                let mut times=Vec::with_capacity(samples);
                barrier.wait();
                for i in 0..samples {
                    let t=Instant::now();
                    let guard=b.lock().unwrap();
                    let wait=ns(t);
                    let t=Instant::now();
                    let view=guard.diagonal(&hot).unwrap();
                    let read=ns(t);
                    drop(guard);
                    black_box(view);
                    times.push((w,i,wait,read));
                }
                times
            }));
        }
        workers.into_iter().flat_map(|w|w.join().unwrap()).collect::<Vec<_>>()
    });
    println!("worker,sample,lock_wait_ns,list_ns");
    for (w,i,wait,read) in all { println!("{w},{i},{wait},{read}"); }
}
fn writes(path: &str, samples: usize) {
    let mut b=AgentBook::open(path).unwrap();
    let hot=actor(0);
    let mut prior=b.revision(&hot).unwrap();
    println!("sample,commit_ns,visibility_ns,feed_ns,events");
    for i in 0..samples {
        let id=format!("t{:08}",i%32);
        let c=b.contract(&hot,&id).unwrap();
        let old_rev=c.revision;
        let val=if c.reported.as_ref().unwrap().to_string()=="i:100" {98} else {100};
        let t=Instant::now();
        let rev=apply(&mut b,&hot,&format!("p{i}"),&format!("CORRECT {id} {old_rev} i:{val}"));
        let commit=ns(t);
        let t=Instant::now();
        assert_eq!(b.contract(&hot,&id).unwrap().revision,rev);
        let visible=ns(t);
        let t=Instant::now();
        let feed=b.changes_since(&hot,prior).unwrap();
        let feed_ns=ns(t);
        assert_eq!(feed.events.len(),1);
        assert_eq!(feed.revision,rev);
        prior=rev;
        println!("{i},{commit},{visible},{feed_ns},{}",feed.events.len());
    }
    b.verify(&hot).unwrap();
}
fn wal(path: &str, samples: usize) {
    let b=Store::open_paired(path,Options::default()).unwrap();
    println!("sample,total_ns,group_wait_ns,write_ns,sync_ns");
    for i in 0..samples {
        let mut tx=Tx::new();
        tx.set("hot",&format!("t{i:08}"),100_i64);
        tx.set(&format!("t{i:08}"),"hot",98_i64);
        let t=Instant::now();
        let timings=b.benchmark_sync_commit(tx).unwrap();
        let total=ns(t);
        assert!(timings.synced>=timings.end);
        let sync=timings.call.map_or(0,|c|c.finished.duration_since(c.started).as_nanos());
        println!("{i},{total},{},{},{sync}",timings.group_wait.as_nanos(),timings.write.as_nanos());
    }
    assert_eq!(b.verify_diagonal("hot").unwrap().len(),samples);
}
fn main() {
    let a:Vec<_>=std::env::args().skip(1).collect();
    assert!(a.len()>=3,"mode path samples [extra]");
    let n=a[2].parse::<usize>().unwrap();
    match a[0].as_str() {
        "setup"=>setup(&a[1],a[3].parse().unwrap(),n),
        "read"=>reads(&a[1],n,false),
        "cpu"=>reads(&a[1],n,true),
        "locks"=>locks(&a[1],n,a[3].parse().unwrap()),
        "write"=>writes(&a[1],n),
        "wal"=>wal(&a[1],n),
        _=>panic!("unknown mode"),
    }
}
