"""Deterministic workload v1. The target density is the final open fraction."""
from dataclasses import dataclass
from random import Random

from oracle import Reference


@dataclass(frozen=True)
class Case:
    agents: int = 100
    tasks: int = 400
    basis_points: int = 5000
    offline_pct: int = 10
    topology: str = "hub"
    seed: int = 41


@dataclass(frozen=True)
class Check:
    command: str
    reply: str
    group: str
    notice: str = ""


def trace(case, *, prefix=None):
    if prefix is not None and not 0 < prefix <= case.tasks // 2:
        raise ValueError("calibration must end before the restart")
    if (case.agents < 2 or case.tasks < 2 or not 0 <= case.basis_points <= 10000
            or not 0 <= case.offline_pct < 100
            or case.topology not in ("ring", "uniform", "hub")):
        raise ValueError(case)
    rng = Random(case.seed)
    agents = [f"a{i:05d}" for i in range(case.agents)]
    # Rotate the hub into the disconnected cohort to exercise eviction.
    offline = set(agents[:case.offline_pct * case.agents // 100])
    reference = Reference()
    cursors = {}

    def check(line, group):
        return Check(line, reference.answer(line), group)

    def resume(actor, group):
        batch = check(f"WATCH {actor} {cursors[actor]}", group)
        yield batch
        if batch.reply == "ERR RESYNC":
            yield check(f"READ {actor}", "resync")
        cursors[actor] = reference.rev

    def audit():
        for lo in range(1, reference.rev+1, 256):
            yield check(f"LOG {lo} {min(lo + 255, reference.rev)}", "journal")
        for actor in agents:
            yield check(f"READ {actor}", "snapshot")
        # A retry cannot be allowed to recreate lost data before this audit.
        for command, _ in reference.receipts.values():
            yield check(command, "retry")
        for facts in reference.latest.values():
            yield check(f"GET {facts.worker} {facts.task}", "contract")

    for actor in agents:
        yield check(f"REGISTER {actor}", "setup")
    for actor in agents:
        cursors[actor] = reference.rev
        yield check(f"READ {actor}", "setup")

    def submit(line):
        before = reference.rev
        yield check(line, "submit")
        if reference.rev == before:
            return
        observed = check(f"GET {owner} {task}", "visible")
        changes = reference.events[owner]
        if changes and changes[-1][0] == reference.rev:
            observed = Check(observed.command, observed.reply, observed.group,
                             f"{reference.rev} {owner} {worker}")
        yield observed
        for member in (owner, worker):
            events = reference.events[member]
            if member not in offline and events and events[-1][0] == reference.rev:
                yield from resume(member, "notification")

    target = case.tasks * case.basis_points // 10000
    left = target
    for i in range(case.tasks):
        if i == prefix:
            for actor in agents:
                yield from resume(actor, "reconnect")
            yield from audit()
            return
        if i == case.tasks // 2:
            yield Check("RESTART", "", "restart")
            yield from audit()
            for actor in agents:
                if actor not in offline:
                    yield from resume(actor, "reconnect")
        task = f"t{i:08d}"
        index = rng.randrange(case.agents)
        owner = agents[index]
        if case.topology == "ring":
            worker = agents[(index + 1) % case.agents]
        elif case.topology == "hub" and index and rng.randrange(5) < 4:
            worker = agents[0]
        else:
            worker = agents[(index + rng.randrange(1, case.agents)) % case.agents]

        conflict = rng.randrange(case.tasks - i) < left
        left -= int(conflict)
        fault = rng.randrange(100)
        late = fault < 4
        transient = not conflict and 4 <= fault < 9
        expected, wrong = rng.choice((
            ("i:100", "s:100"), ("i:100", "i:98"), ("s:posted", "s:pending"),
            ("NULL", "i:0"), ("i:-7", "UNKNOWN"), ("s:ok", "FAILED"),
        ))
        value = wrong if conflict or transient else expected
        report = f"EDIT {worker} r{i} REPORT {task} {value}"
        deadline = str(i+1) if late else "-"
        if i % 23 == 0:
            yield from submit(report)
        yield from submit(f"EDIT {owner} e{i} EXPECT {task} {worker} {expected} {deadline} exact-v1")
        if late:
            yield from submit(f"TICK {deadline}")
        yield from submit(report)
        prior = reference.rev
        if transient and fault == 4:
            yield from submit(f"EDIT {owner} w{i} WITHDRAW {task}")
        elif transient or (conflict and 4 <= fault < 9):
            correction = expected if transient else ("FAILED" if value != "FAILED" else "UNKNOWN")
            yield from submit(f"EDIT {worker} c{i} CORRECT {task} {prior} {correction}")
            yield from submit(f"EDIT {worker} s{i} CORRECT {task} {prior} NULL")
        if i % 17 == 0:
            yield from submit(report)
            yield from submit(f"EDIT {worker} r{i} WITHDRAW {task}")
        if i % 100 == 0:
            yield check(f"READ {worker}", "query")

    if sum(c.opened() for c in reference.latest.values()) != target:
        raise AssertionError("incorrect final density")
    for actor in agents:
        yield from resume(actor, "reconnect")
    yield from audit()
