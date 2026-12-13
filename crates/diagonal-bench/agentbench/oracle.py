"""Reference semantics for the canonical, single-tenant AgentBench trace.

Keep submitted facts. Do not maintain a conflict index, peer counts, a bounded
window, or a deadline queue. Reconstruct the answer for each observation.
"""
from collections import defaultdict
from dataclasses import dataclass, replace


@dataclass(frozen=True)
class Facts:
    rev: int
    task: str
    owner: str
    worker: str
    expected: str
    deadline: str
    reported: str = "MISSING"
    expired: bool = False
    withdrawn: bool = False

    def outcome(self):
        if self.withdrawn:
            return "WITHDRAWN", "-"
        if self.reported == "MISSING":
            return ("OVERDUE", "DEADLINE") if self.expired else ("PENDING", "-")
        if self.expected == self.reported:
            return "RESOLVED", "-"
        if self.reported in ("FAILED", "UNKNOWN"):
            return "MISMATCHED", self.reported
        same_type = self.expected.partition(":")[0] == self.reported.partition(":")[0]
        return "MISMATCHED", "VALUE" if same_type else "TYPE"

    def opened(self):
        return self.outcome()[0] in ("OVERDUE", "MISMATCHED")

    def render(self):
        return " ".join((str(self.rev), self.task, self.owner, self.worker, self.expected,
                         self.reported, self.deadline, "exact-v1", *self.outcome()))


class Reference:
    def __init__(self):
        self.log = []
        self.roster = {}
        self.receipts = {}
        self.latest = {}
        self.unreported = set()
        self.assigned = defaultdict(list)
        self.events = defaultdict(list)

    @property
    def rev(self):
        return len(self.log)

    def commit(self, line, facts):
        previous = self.latest.get(facts.task)
        self.log.append(line)
        if previous is None:
            self.assigned[facts.owner].append(facts.task)
            self.assigned[facts.worker].append(facts.task)
        self.latest[facts.task] = facts
        if facts.reported == "MISSING" and not facts.withdrawn:
            self.unreported.add(facts.task)
        else:
            self.unreported.discard(facts.task)
        was_open = previous is not None and previous.opened()
        if facts.opened():
            kind = "CHANGED" if was_open else "OPENED"
            if facts.reported == "MISSING":
                kind = "OVERDUE"
        elif was_open:
            kind = "RESOLVED"
        else:
            return
        event = (self.rev, f"{kind} {facts.render()}")
        for actor in (facts.owner, facts.worker):
            self.events[actor].append(event)

    def read(self, actor):
        rows = [self.latest[t] for t in sorted(self.assigned[actor]) if self.latest[t].opened()]
        peers = {c.worker if c.owner == actor else c.owner for c in rows}
        return "|".join([f"OK {self.rev} {len(peers)}", *(c.render() for c in rows)])

    def watch(self, actor, after):
        log = self.events[actor]
        if after > self.rev or (len(log) > 64 and after < log[-65][0]):
            return "ERR RESYNC"
        return "|".join([f"OK {self.rev}", *(row for rev, row in log[-64:] if rev > after)])

    def answer(self, line):
        op, actor, *args = line.split()
        if op == "REGISTER":
            if actor not in self.roster:
                self.log.append(line)
                self.roster[actor] = self.rev
            return f"OK {self.roster[actor]}"
        if op == "LOG":
            lo, hi = int(actor), int(args[0])
            return "|".join(["OK", *(f"{i} {self.log[i-1]}" for i in range(lo, hi+1))])
        if op == "TICK":
            # The workload permits at most one outstanding finite deadline.
            due = sorted((int(c.deadline), c.task) for c in
                         (self.latest[t] for t in self.unreported)
                         if c.deadline != "-" and int(c.deadline) <= int(actor)
                         and c.outcome()[0] == "PENDING")
            for _, task in due:
                facts = replace(self.latest[task], expired=True, rev=self.rev + 1)
                self.commit(f"DUE {task} {actor}", facts)
            return "OK"
        if actor not in self.roster:
            return "ERR UNREGISTERED"
        if op == "READ":
            return self.read(actor)
        if op == "WATCH":
            return self.watch(actor, int(args[0]))
        if op == "GET":
            c = self.latest.get(args[0])
            return c.render() if c and actor in (c.owner, c.worker) else "ERR NOT_FOUND"
        if op != "EDIT":
            raise ValueError(line)
        key, action, task, *values = args
        if (actor, key) in self.receipts:
            saved, revision = self.receipts[actor, key]
            return f"OK {revision}" if saved == line else "ERR KEY_REUSE"
        c = self.latest.get(task)
        if action == "EXPECT":
            worker, expected, deadline, rule = values
            if rule != "exact-v1":
                raise ValueError(line)
            if worker == actor or worker not in self.roster:
                return "ERR EXECUTOR"
            if c:
                return "ERR ID_IN_USE"
            update = Facts(self.rev + 1, task, actor, worker, expected, deadline)
        elif not c or actor not in (c.owner, c.worker):
            return "ERR NOT_FOUND"
        elif actor != (c.owner if action == "WITHDRAW" else c.worker):
            return "ERR ACCESS"
        elif c.withdrawn:
            return "ERR WITHDRAWN"
        elif action == "WITHDRAW":
            update = replace(c, rev=self.rev + 1, withdrawn=True)
        elif action in ("REPORT", "CORRECT"):
            if action == "REPORT" and c.reported != "MISSING":
                return "ERR STALE"
            if action == "CORRECT" and (c.reported == "MISSING" or int(values[0]) != c.rev):
                return "ERR STALE"
            update = replace(c, rev=self.rev + 1, reported=values[-1])
        else:
            raise ValueError(line)
        self.commit(line, update)
        self.receipts[actor, key] = line, self.rev
        return f"OK {self.rev}"
