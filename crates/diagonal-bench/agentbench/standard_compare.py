"""P02 diagnostic comparison: scalar operations over persistent loopback TCP.

All engines use fresh network-isolated containers, the same deterministic
workload, one client sidecar, and identical resource limits. No production
servers or credentials are used. Hosted-runner results are not release scores.
"""
import argparse
from collections import defaultdict
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
import csv
import gzip
import json
from pathlib import Path
import random
import subprocess as sp
from tempfile import TemporaryDirectory
from threading import Barrier
from time import perf_counter_ns

from wire import Connection, Postgres, Redis

ENGINES = ("diagonal", "postgres", "redis")
SEEDS = (41, 73, 107)
MODES = ("sync", "relaxed")
PYTHON = "ghcr.io/astral-sh/uv:python3.14-bookworm-slim"


class ScalarRedis(Redis):
    def receive(self):
        line = self.reader.readline()
        if not line.endswith(b"\r\n"):
            raise RuntimeError("invalid RESP frame")
        tag, value = line[:1], line[1:-2]
        if tag == b"+":
            return value.decode("ascii")
        if tag == b":":
            return int(value)
        if tag == b"$":
            length = int(value)
            if length == -1:
                return None
            if length < 0:
                raise RuntimeError("invalid bulk length")
            data = self.read(length)
            if self.read(2) != b"\r\n":
                raise RuntimeError("invalid bulk terminator")
            return data.decode("ascii")
        raise RuntimeError(line[:256])


class Scalar:
    def __init__(self, resources, engine):
        self.engine = engine
        kind, port = {"diagonal": (Connection, 7658), "postgres": (Postgres, 5432),
                      "redis": (ScalarRedis, 6379)}[engine]
        self.conn = kind(resources, port, "COMMAND", "")

    def set(self, pairs):
        if self.engine == "diagonal":
            result = self.conn.call("SET " + " ".join(f"{k} {v}" for k, v in pairs))
            assert result == "OK", result
        elif self.engine == "postgres":
            values = ",".join(f"({k},{v})" for k, v in pairs)
            assert self.conn.query("INSERT INTO kv(k,v) VALUES " + values +
                                   " ON CONFLICT(k) DO UPDATE SET v=EXCLUDED.v") is None
        else:
            flat = [str(x) for pair in pairs for x in pair]
            result = self.conn.send("SET" if len(pairs) == 1 else "MSET", *flat)
            assert result == "OK", result

    def get(self, k):
        if self.engine == "diagonal":
            value = self.conn.call(f"GET {k}")
        elif self.engine == "postgres":
            value = self.conn.query(f"SELECT v::text FROM kv WHERE k={k}")
        else:
            value = self.conn.send("GET", str(k))
        return int(value)


def summarize(samples, wall, batch):
    values = sorted(samples)
    if not values or wall <= 0 or values[0] < 0:
        raise ValueError("invalid measurements")
    n = len(values)
    return dict(samples=n, wall_ns=wall, transactions_per_second=n*1e9/wall,
                items_per_second=n*batch*1e9/wall,
                p99_sample_count_eligible=n >= 1000,
                **{f"p{p}_ns": values[(n*p+99)//100-1] for p in (50, 95, 99)})


def client(engine, mode, seed, n, dest):
    dest.mkdir(exist_ok=False)
    results = []
    rng = random.Random(seed)
    next_key = 0

    with ExitStack() as stack, gzip.open(dest / "raw.csv.gz", "wt", encoding="ascii", newline="") as raw:
        db = Scalar(stack, engine)
        if engine == "postgres":
            db.conn.query("CREATE TABLE kv(k bigint PRIMARY KEY, v bigint NOT NULL)")
        writer = csv.writer(raw, lineterminator="\n")
        writer.writerow(["workload", "clients", "batch", "worker", "index", "latency_ns"])

        def keys(count):
            nonlocal next_key
            result = list(range(next_key, next_key + count))
            next_key += count
            return result

        def record(name, clients, batch, wall, samples):
            for worker, values in enumerate(samples):
                writer.writerows((name, clients, batch, worker, i, v)
                                 for i, v in enumerate(values))
            row = dict(workload=name, clients=clients, batch=batch,
                       **summarize([v for group in samples for v in group], wall, batch))
            results.append(row)
            print(json.dumps(dict(engine=engine, mode=mode, seed=seed, **row)), flush=True)

        def measure(name, batch, commands):
            values = []
            start = perf_counter_ns()
            for command in commands:
                t = perf_counter_ns()
                command()
                values.append(perf_counter_ns() - t)
            record(name, 1, batch, perf_counter_ns() - start, [values])

        def check(k, expected):
            actual = db.get(k)
            assert actual == expected, (k, expected, actual)

        base = keys(n)
        measure("single_insert", 1, [lambda k=k: db.set([(k,k)]) for k in base])
        expected = dict(zip(base, base))
        for k, v in expected.items():
            check(k, v)

        for batch in (100, 1000):
            count = max(20, (n + batch - 1)//batch)
            allocated = keys(count * batch)
            pairs = [(k,k) for k in allocated]
            measure("bulk_insert", batch, [lambda part=pairs[i:i+batch]: db.set(part)
                                          for i in range(0, len(pairs), batch)])
            for k in allocated:
                check(k,k)

        for skew in (False, True):
            hot = base[:max(1,n//100)]
            picks = [rng.choice(hot if skew and rng.random() < .9 else base) for _ in range(n)]
            for k in picks[:min(n,1000)]:
                check(k, expected[k])
            measure("read_skew" if skew else "read_uniform", 1,
                    [lambda k=k: check(k, expected[k]) for k in picks])

        picks = [rng.choice(base) for _ in range(n)]
        edits = [(k,-i-1) for i,k in enumerate(picks)]
        measure("random_update", 1, [lambda pair=pair: db.set([pair]) for pair in edits])
        expected.update(edits)
        for k,v in expected.items():
            check(k,v)

        for clients in (1,2,4,8,16):
            for pct in (0,5,50,100):
                per_worker = (n+clients-1)//clients
                groups = [keys(128) for _ in range(clients)]
                db.set([(k,0) for group in groups for k in group]) if clients <= 4 else None
                if clients > 4:
                    for group in groups:
                        db.set([(k,0) for k in group])
                schedules = []
                for worker, group in enumerate(groups):
                    r = random.Random(seed + worker + 100*pct + 10000*clients)
                    schedules.append([(r.choice(group),r.randrange(100)<pct) for _ in range(per_worker)])
                barrier = Barrier(clients+1, timeout=60)

                def work(worker):
                    with ExitStack() as resources:
                        conn = Scalar(resources, engine)
                        values = dict.fromkeys(groups[worker],0)
                        times = []
                        barrier.wait()
                        for i,(k,write) in enumerate(schedules[worker]):
                            t = perf_counter_ns()
                            if write:
                                conn.set([(k,i+1)])
                                values[k] = i+1
                            else:
                                assert conn.get(k) == values[k], (worker,k)
                            times.append(perf_counter_ns()-t)
                        return times, values

                with ThreadPoolExecutor(max_workers=clients) as pool:
                    futures = [pool.submit(work,w) for w in range(clients)]
                    t = perf_counter_ns()
                    barrier.wait()
                    finished = [f.result() for f in futures]
                    wall = perf_counter_ns()-t
                for _,values in finished:
                    for k,v in values.items():
                        check(k,v)
                record(f"mixed_write{pct}", clients, 1, wall, [x[0] for x in finished])
    (dest/"summary.json").write_text(json.dumps(dict(engine=engine,mode=mode,seed=seed,
                                                     n=n,results=results),indent=2)+"\n")


def verify(folder):
    data = json.loads((folder/"summary.json").read_text())
    groups = defaultdict(list)
    with gzip.open(folder/"raw.csv.gz","rt",encoding="ascii") as f:
        for row in csv.DictReader(f):
            groups[(row["workload"],int(row["clients"]),int(row["batch"]))].append(int(row["latency_ns"]))
    assert len(data["results"]) == len(groups) == 26
    for row in data["results"]:
        key = (row["workload"],row["clients"],row["batch"])
        assert summarize(groups.pop(key),row["wall_ns"],row["batch"]) == {
            k:v for k,v in row.items() if k not in ("workload","clients","batch")}
    assert not groups


def run(dest, n, seeds):
    from preflight import ROOT, HERE, docker, isolated, prepare

    dest.mkdir(parents=True, exist_ok=False)
    images = ("rust:1-slim","postgres:17","redis:7.4-alpine",PYTHON)
    meta = dict(commit=sp.check_output(["git","rev-parse","HEAD"],cwd=ROOT,text=True).strip(),
                docker=docker("info","--format","{{.ServerVersion}} {{.KernelVersion}} {{.Architecture}} {{.NCPU}} {{.MemTotal}}"),
                images={x:docker("image","inspect",x,"--format","{{.Id}}") for x in images},
                limits={"engine":"2 CPUs, 2 GiB","client":"1 CPU, 1 GiB"},
                seeds=seeds,n=n,scope="hosted-runner diagnostic, not scored")
    (dest/"environment.json").write_text(json.dumps(meta,indent=2)+"\n")

    with TemporaryDirectory() as work:
        binary = Path(work)/"standard_wire"
        with isolated("diagonal") as build:
            source = sp.check_output(["git","archive","HEAD","--","crates","Cargo.toml","Cargo.lock","LICENSE"],cwd=ROOT)
            docker("exec","-i",build,"tar","xf","-",data=source)
            docker("exec",build,"cargo","build","--release","--locked","-p","diagonal-bench",
                   "--example","standard_wire",timeout=600)
            docker("cp",build+":/tmp/bench/target/release/examples/standard_wire",str(binary))
        for seed in seeds:
            offset = SEEDS.index(seed)
            order = ENGINES[offset:] + ENGINES[:offset]
            for mode in (MODES[::-1] if offset == 1 else MODES):
                for engine in order:
                    folder = dest/f"{mode}-{seed}-{engine}"
                    print(f"START {folder.name}",flush=True)
                    with isolated(engine) as cid:
                        if engine == "diagonal":
                            docker("cp",str(binary),cid+":/tmp/standard_wire")
                            docker("exec",cid,"chmod","+x","/tmp/standard_wire")
                            docker("exec","-d",cid,"/tmp/standard_wire","/tmp/standard-db",
                                   "sync" if mode=="sync" else "write")
                        elif engine == "postgres":
                            prepare(engine,cid,loopback=True)
                            setting = "on" if mode=="sync" else "off"
                            docker("exec",cid,"pg_ctl","-D","/tmp/cluster","-l","/tmp/log","-w","-o",
                                   f"-c listen_addresses=127.0.0.1 -k /tmp -c fsync=on -c synchronous_commit={setting}","start")
                        else:
                            docker("exec",cid,"redis-server","--bind","127.0.0.1","--dir","/tmp",
                                   "--appendonly","yes","--appendfsync","always" if mode=="sync" else "no",
                                   "--save","","--auto-aof-rewrite-percentage","0","--daemonize","yes",
                                   "--logfile","/tmp/redis.log")
                        worker = docker("run","-d","--network=container:"+cid,"--cpus=1","--memory=1g",
                                        "--memory-swap=1g","-w","/tmp",PYTHON,"sleep","infinity")
                        try:
                            for name in ("standard_compare.py","wire.py"):
                                docker("cp",str(HERE/name),worker+":/tmp/"+name)
                            print(docker("exec",worker,"python3","-B","/tmp/standard_compare.py",
                                         "--client",engine,mode,str(seed),str(n),"/tmp/results",timeout=1200),flush=True)
                            docker("cp",worker+":/tmp/results",str(folder))
                            resource = docker("exec",cid,"sh","-c",
                                              "cat /sys/fs/cgroup/cpu.stat /sys/fs/cgroup/memory.peak")
                            (folder/"server-resources.txt").write_text(resource+"\n")
                            verify(folder)
                            print(f"VERIFIED {folder.name}",flush=True)
                        finally:
                            docker("rm","-f","-v",worker)
    print("All requested diagnostic trials verified.",flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("destination",nargs="?",type=Path)
    parser.add_argument("--samples",type=int,default=2000)
    parser.add_argument("--seeds",type=int,nargs="+",choices=SEEDS,default=SEEDS)
    parser.add_argument("--client",nargs=5)
    args = parser.parse_args()
    if args.client:
        engine,mode,seed,n,dest = args.client
        client(engine,mode,int(seed),int(n),Path(dest))
    else:
        assert args.destination and args.samples >= 1000
        run(args.destination.resolve(),args.samples,args.seeds)
