"""P04 focused agent-contract diagnostics on fresh isolated engines.

Same contract semantics, durable journal, receipts, open index, peer counts
and bounded feeds as AgentBench; no changes to its frozen scoring files.
The host is diagnostic unless independently controlled.
"""
import argparse
from collections import defaultdict
from contextlib import ExitStack
import csv
import gzip
import json
from pathlib import Path
import random
import subprocess as sp
from tempfile import TemporaryDirectory
from threading import Thread
from time import perf_counter_ns, sleep, process_time_ns

from wire import connect, require
from oracle import Reference
from subscriber import Subscriber
from measured import ReceiptClock

ENGINES = ("diagonal", "postgres", "redis")
SEEDS = (41, 73, 107)
DENSITIES = (10, 100, 1000, 5000)
RATE = 100
SAMPLES = 1000
PYTHON = "ghcr.io/astral-sh/uv:python3.14-bookworm-slim"


def summarize(rows, elapsed, cpu):
    values = sorted(r[0] for r in rows)
    n = len(values)
    require(n >= SAMPLES and elapsed > 0 and cpu >= 0, "incomplete phase")
    return dict(samples=n, elapsed_ns=elapsed, client_cpu_ns=cpu,
                ops_per_second=n*1e9/elapsed,
                result_rows_min=min(r[1] for r in rows),
                result_rows_max=max(r[1] for r in rows),
                result_rows_mean=sum(r[1] for r in rows)/n,
                **{f"p{p}_ns":values[(n*p+99)//100-1] for p in (50,95,99)})


def client(engine, sha, seed, density, tasks, destination):
    destination.mkdir(exist_ok=False)
    rng = random.Random(seed)
    actors = [f"a{i:05d}" for i in range(100)]
    hot = actors[0]
    ref = Reference()
    open_ids = set(rng.sample(range(tasks), tasks*density//10000))
    summaries = {}
    raw = {}
    with ExitStack() as stack:
        signals = connect(stack, engine, "SUBSCRIBE", sha)
        feeds = ReceiptClock(connect(stack, engine, "FEEDS", sha))
        db = connect(stack, engine, "COMMAND", sha)

        def call(cmd, expected):
            actual = db.call(cmd)
            require(actual == expected, (cmd, str(actual)[:140], expected[:140]))
            return actual

        def submit(cmd, notice=False):
            expected = ref.answer(cmd)
            call(cmd, expected)
            if notice:
                facts = ref.latest[cmd.split()[4]]
                require(signals.notice() == f"{facts.rev} {facts.owner} {facts.worker}",
                        "setup notification mismatch")

        for a in actors:
            submit(f"REGISTER {a}")
        for i in range(tasks):
            owner = rng.choice(actors[1:])
            worker = hot if rng.randrange(5) < 4 else rng.choice([a for a in actors if a != owner])
            task = f"t{i:08d}"
            submit(f"EDIT {owner} e{i} EXPECT {task} {worker} i:100 - exact-v1")
            opened = i in open_ids
            submit(f"EDIT {worker} r{i} REPORT {task} i:{98 if opened else 100}", opened)
        require(sum(c.opened() for c in ref.latest.values()) == len(open_ids), "wrong density")

        def expected_count(actor):
            result = ref.read(actor)
            head, *rows = result.split("|")
            _, rev, peers = head.split()
            return f"OK {rev} {len(rows)} {peers}", len(rows)

        # Full reference scan once per actor, outside measured windows.
        expected = {}
        for a in actors:
            result = ref.read(a)
            count, n = expected_count(a)
            call(f"COUNT {a}", count)
            call(f"READ {a}", result)
            expected[a] = (count,result,n)

        def measure(name, operations):
            rows = []
            cpu = process_time_ns()
            start = perf_counter_ns()
            for i,(command, answer, cardinality) in enumerate(operations):
                due = start + i*1_000_000_000//RATE
                while (remaining := due-perf_counter_ns()) > 0:
                    sleep(remaining/1e9)
                before = perf_counter_ns()
                call(command,answer)
                rows.append((perf_counter_ns()-before,cardinality,max(0,before-due)))
            elapsed = max(perf_counter_ns()-start, SAMPLES*1_000_000_000//RATE)
            raw[name] = rows
            summaries[name] = summarize(rows,elapsed,process_time_ns()-cpu)

        for scope in ("uniform","hot"):
            picks = [rng.choice(actors) for _ in range(SAMPLES)] if scope=="uniform" else [hot]*SAMPLES
            for kind,idx in (("COUNT",0),("READ",1)):
                for a in picks[:100]:
                    call(f"{kind} {a}",expected[a][idx])
                measure(f"{kind.lower()}_{scope}",
                        [(f"{kind} {a}",expected[a][idx],expected[a][2]) for a in picks])

        # Two endpoint feed clients consume actual notifications, not a
        # simulated delay. Setup wakeups have already been checked/drained.
        sub = Subscriber(signals, feeds, dict.fromkeys(actors, ref.rev), set())
        thread = Thread(target=sub.listen,daemon=True)
        hot_tasks = [c.task for c in ref.latest.values() if c.worker==hot][:32]
        require(bool(hot_tasks),"no hot tasks")
        # Precompute the mutation oracle and expected feed cursors outside
        # measurement; the live subscriber still has to produce these replies.
        cursors = dict.fromkeys(actors, ref.rev)
        planned = []
        for i in range(SAMPLES):
            task = hot_tasks[i%len(hot_tasks)]
            old = ref.latest[task]
            value = "i:100" if old.opened() else "i:98"
            cmd = f"EDIT {old.worker} c{i} CORRECT {task} {old.rev} {value}"
            answer = ref.answer(cmd)
            updated = ref.latest[task]
            expected_feeds = [(f"WATCH {a} {cursors[a]}",ref.watch(a,cursors[a]))
                              for a in (old.owner,old.worker)]
            for a in (old.owner,old.worker):
                cursors[a] = updated.rev
            observed = ref.answer(f"GET {old.owner} {task}")
            count, cardinality = expected_count(old.worker)
            planned.append((task,old,cmd,answer,updated,expected_feeds,observed,count,cardinality))
        observations = defaultdict(list)
        thread.start()
        cpu = process_time_ns()
        start = perf_counter_ns()
        try:
            for i,(task,old,cmd,answer,updated,expected_feeds,observed,count,cardinality) in enumerate(planned):
                due = start+i*1_000_000_000//RATE
                while (remaining := due-perf_counter_ns()) > 0:
                    sleep(remaining/1e9)
                before = perf_counter_ns()
                call(cmd,answer)
                committed = perf_counter_ns()
                call(f"GET {old.owner} {task}",observed)
                visible = perf_counter_ns()
                arrivals=[]
                for expected_message in expected_feeds:
                    require(sub.next()==expected_message,"notification content mismatch")
                    actor=expected_message[0].split()[1]
                    arrivals.append(feeds.arrivals.pop((str(updated.rev),actor)))
                call(f"COUNT {old.worker}",count)
                lag=max(0,before-due)
                observations["hot_commit"].append((committed-before,cardinality,lag))
                observations["hot_visibility"].append((visible-before,cardinality,lag))
                observations["hot_notification"].append((max(arrivals)-before,cardinality,lag))
            elapsed=max(perf_counter_ns()-start,SAMPLES*1_000_000_000//RATE)
            client_cpu=process_time_ns()-cpu
            for name,rows in observations.items():
                raw[name]=rows
                summaries[name]=summarize(rows,elapsed,client_cpu)
            db.barrier()
            require(sub.next() is None and not feeds.arrivals,"unverified notification")
        finally:
            sub.stop(thread)

        # Recheck complete lists and counts, independent of previous samples.
        for a in actors:
            count,_=expected_count(a)
            call(f"COUNT {a}",count)
            call(f"READ {a}",ref.read(a))

    with gzip.open(destination/"raw.csv.gz","wt",encoding="ascii",newline="") as f:
        writer=csv.writer(f)
        writer.writerow(["phase","index","latency_ns","result_rows","dispatch_lag_ns"])
        for name,rows in raw.items():
            writer.writerows((name,i,*row) for i,row in enumerate(rows))
    result=dict(engine=engine,seed=seed,density_basis_points=density,tasks=tasks,
                agents=len(actors),offered_ops_per_second=RATE,
                initial_conflicts=len(open_ids),final_conflicts=sum(c.opened() for c in ref.latest.values()),
                phases=summaries,scope="hosted diagnostic only")
    (destination/"summary.json").write_text(json.dumps(result,indent=2)+"\n")
    print(json.dumps(result),flush=True)


def verify(folder):
    result=json.loads((folder/"summary.json").read_text())
    groups=defaultdict(list)
    with gzip.open(folder/"raw.csv.gz","rt",encoding="ascii") as f:
        for row in csv.DictReader(f):
            groups[row["phase"]].append((int(row["latency_ns"]),int(row["result_rows"]),
                                         int(row["dispatch_lag_ns"])))
    require(set(groups)==set(result["phases"]) and len(groups)==7,"phase mismatch")
    for name,rows in groups.items():
        require(len(rows)==SAMPLES and min(min(r) for r in rows)>=0,"invalid raw samples")
        summary=result["phases"][name]
        require(summarize(rows,summary["elapsed_ns"],summary["client_cpu_ns"])==summary,
                f"summary mismatch: {name}")
    return result


def run(root, seed, density, tasks):
    from preflight import ROOT,HERE,docker,isolated,prepare,PSQL
    from calibrate import metadata
    root.mkdir(parents=True,exist_ok=False)
    env=metadata()
    env.update(scope="hosted diagnostic; no release score",seed=seed,density=density,tasks=tasks,
               rate=RATE,samples_per_phase=SAMPLES)
    (root/"environment.json").write_text(json.dumps(env,indent=2)+"\n")
    with TemporaryDirectory() as work:
        binary=Path(work)/"advantage"
        with isolated("diagonal") as build:
            source=sp.check_output(["git","archive","HEAD","--","crates","Cargo.*","LICENSE"],cwd=ROOT)
            docker("exec","-i",build,"tar","xf","-",data=source)
            docker("exec",build,"cargo","build","--release","--locked","-p","diagonal-bench",
                   "--example","advantage",timeout=600)
            docker("cp",build+":/tmp/bench/target/release/examples/advantage",str(binary))
        offset=SEEDS.index(seed)
        order=ENGINES[offset:]+ENGINES[:offset]
        results={}
        for engine in order:
            print(f"START {engine} density {density} seed {seed}",flush=True)
            with isolated(engine) as cid:
                sha=""
                if engine=="diagonal":
                    docker("cp",str(binary),cid+":/tmp/advantage")
                    docker("exec",cid,"chmod","+x","/tmp/advantage")
                    docker("exec","-d",cid,"/tmp/advantage","/tmp/db","--isolated-loopback")
                elif engine=="postgres":
                    prepare(engine,cid,loopback=True)
                    docker("exec",cid,"pg_ctl","-D","/tmp/cluster","-l","/tmp/log","-w","-o",
                           "-c listen_addresses=127.0.0.1 -k /tmp -c synchronous_commit=on -c fsync=on","start")
                    docker("exec","-i",cid,*PSQL,"-v","indexed=true",
                           data=(HERE/"advantage_postgres.sql").read_bytes())
                else:
                    docker("exec",cid,"redis-server","--bind","127.0.0.1","--dir","/tmp",
                           "--appendonly","yes","--appendfsync","always","--save","",
                           "--auto-aof-rewrite-percentage","0","--daemonize","yes",
                           "--logfile","/tmp/redis.log")
                    for _ in range(60):
                        try:
                            if docker("exec",cid,"redis-cli","PING")=="PONG":
                                break
                        except sp.CalledProcessError:
                            pass
                        sleep(.25)
                    else:
                        raise RuntimeError("Redis did not become ready")
                    sha=docker("exec","-i",cid,"redis-cli","-x","SCRIPT","LOAD",
                               data=(HERE/"advantage_redis.lua").read_bytes())
                worker=docker("run","-d","--network=container:"+cid,"--cpus=1","--memory=1g",
                              "--memory-swap=1g","-w","/tmp",PYTHON,"sleep","infinity")
                folder=root/engine
                try:
                    for name in ("advantage.py","wire.py","oracle.py","subscriber.py","measured.py"):
                        docker("cp",str(HERE/name),worker+":/tmp/"+name)
                    print(docker("exec",worker,"python3","-B","/tmp/advantage.py","--client",
                                 engine,sha,str(seed),str(density),str(tasks),"/tmp/results",
                                 timeout=1800),flush=True)
                    docker("cp",worker+":/tmp/results",str(folder))
                    resource=docker("exec",cid,"sh","-c","cat /sys/fs/cgroup/cpu.stat /sys/fs/cgroup/memory.peak")
                    (folder/"server-resources.txt").write_text(resource+"\n")
                    results[engine]=verify(folder)
                    print(f"VERIFIED {engine} density {density} seed {seed}",flush=True)
                finally:
                    docker("rm","-f","-v",worker)
        # Compare result cardinality distributions, not merely timing.
        for name in results["diagonal"]["phases"]:
            fields=("samples","result_rows_min","result_rows_max","result_rows_mean")
            expect=tuple(results["diagonal"]["phases"][name][k] for k in fields)
            for engine in ENGINES[1:]:
                require(tuple(results[engine]["phases"][name][k] for k in fields)==expect,
                        f"unmatched result sizes: {engine}/{name}")
        # A phase is pace-eligible only if every engine is near the target.
        matched={name:all(abs(results[e]["phases"][name]["ops_per_second"]/RATE-1)<=.05
                          for e in ENGINES) for name in results["diagonal"]["phases"]}
        (root/"comparison.json").write_text(json.dumps(dict(order=order,matched_rate=matched,
              scope="diagnostic only",engines=results),indent=2)+"\n")
        print(json.dumps(dict(seed=seed,density=density,matched_rate=matched)),flush=True)


if __name__=="__main__":
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("destination",type=Path,nargs="?")
    p.add_argument("--seed",type=int,choices=SEEDS,default=41)
    p.add_argument("--density",type=int,choices=DENSITIES,default=10)
    p.add_argument("--tasks",type=int,default=10000)
    p.add_argument("--client",nargs=6)
    args=p.parse_args()
    if args.client:
        engine,sha,seed,density,tasks,dest=args.client
        client(engine,sha,int(seed),int(density),int(tasks),Path(dest))
    else:
        require(args.destination is not None and args.tasks>=1000,"missing destination or task count")
        run(args.destination.resolve(),args.seed,args.density,args.tasks)
