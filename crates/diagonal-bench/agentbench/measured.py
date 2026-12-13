"""Instrument the verified subscriber without changing its decisions."""
from collections import Counter
from contextlib import ExitStack
import csv
import json
from pathlib import Path
from threading import Thread
from time import perf_counter_ns, process_time_ns, sleep

from subscriber import Subscriber, run
from wire import connect, require


NS = 1_000_000_000
ACTIVE = ("submit", "visible", "notification", "query")


class ReceiptClock:
    """The feed socket returns here before the main thread dequeues a batch."""
    def __init__(self, feeds, clock=perf_counter_ns):
        self.feeds = feeds
        self.socket = feeds.socket
        self.clock = clock
        self.arrivals = {}

    def call(self, cmd):
        reply = self.feeds.call(cmd)
        when = self.clock()
        revision = reply.partition("|")[0].split()[1]
        key = (revision, cmd.split()[1])
        require(key not in self.arrivals, "duplicate live delivery")
        self.arrivals[key] = when
        return reply


class Schedule:
    def __init__(self, rate, clock=perf_counter_ns, pause=sleep):
        require(rate > 0, "positive rate required")
        self.rate = rate
        self.clock = clock
        self.pause = pause
        self.start = None
        self.task = None
        self.tasks = 0
        self.misses = 0

    def before(self, cmd):
        now = self.clock()
        if cmd.startswith("TICK "):
            require(self.task is not None, "no task for tick")
            return now, now
        task = cmd.split()[4]
        if self.task == task:
            return now, now
        if self.start is None:
            self.start = now
        deadline = self.start + self.tasks * NS // self.rate
        self.misses += int(now > deadline)
        while now < deadline:
            self.pause((deadline - now) / NS)
            now = self.clock()
        self.tasks += 1
        self.task = task
        return deadline, now


def boundary(label):
    # The host snapshots the database cgroup outside the timed interval.
    print(label, flush=True)
    require(input().rstrip("\r") == "OK", "telemetry handshake failed")


class Trial:
    def __init__(self, rate, delivery):
        self.plan = Schedule(rate)
        self.delivery = delivery
        self.rows = []
        self.totals = Counter()

    def record(self, kind, cmd, started, received):
        require(received >= started, "non-monotonic clock")
        self.rows.append((self.plan.task, kind, cmd, started - self.plan.start, received - started))
        self.totals[kind] += 1

    def observe(self, source, result):
        task_start = None
        cpu = None
        for line in source:
            group, cmd, answer, _ = line.split("\t", 3)
            if group not in ACTIVE:
                if cpu is not None:
                    result.update(active_ns=perf_counter_ns() - self.plan.start,
                                  client_cpu_ns=process_time_ns() - cpu)
                    boundary("STOP")
                    cpu = None
                before = perf_counter_ns()
                yield line
                after = perf_counter_ns()
                if group == "snapshot" and "first_snapshot" not in result:
                    result["first_snapshot"] = True
                    print("SNAPSHOT", flush=True)
                if group in ("reconnect", "resync", "journal"):
                    metric = "journal_ns" if group == "journal" else "replay_ns"
                    result[metric] = result.get(metric, 0) + after - before
                continue
            if cpu is None:
                require(self.plan.start is None, "unexpected second measurement window")
                boundary("START")
                cpu = process_time_ns()
            if group == "submit":
                task_start, dispatched = self.plan.before(cmd)
                if dispatched > task_start:
                    self.record("lag", cmd, task_start, dispatched)
            before = perf_counter_ns()
            yield line
            end = perf_counter_ns()
            if group == "notification":
                key = (answer.partition("|")[0].split()[1], cmd.split()[1])
                self.record(group, cmd, task_start, self.delivery.arrivals.pop(key))
            elif group == "visible":
                self.record(group, cmd, task_start, end)
            else:
                self.record(group, cmd, before, end)
        if cpu is not None:
            # The first half ends immediately before the kill marker.
            result.update(active_ns=perf_counter_ns() - self.plan.start,
                          client_cpu_ns=process_time_ns() - cpu)
            boundary("STOP")
        result.update(tasks=self.plan.tasks, missed_starts=self.plan.misses,
                      samples=self.totals)


def main():
    import resource  # The measured client runs in the isolated Linux container.

    config = json.loads(Path("config.json").read_text())
    with ExitStack() as stack:
        def channel(role):
            return connect(stack, config["engine"], role, config["sha"])

        notices = channel("SUBSCRIBE")
        delivery = ReceiptClock(channel("FEEDS"))
        client = channel("COMMAND")
        subscriber = Subscriber(notices, delivery, config["cursors"], set(config["offline"]))
        thread = Thread(target=subscriber.listen, daemon=True)
        thread.start()
        trial = Trial(config["rate"], delivery)
        result = {}
        try:
            with open("checks.tsv", encoding="ascii") as source:
                result["counts"] = run(client, subscriber, trial.observe(source, result))
        finally:
            subscriber.stop(thread)
        require(not delivery.arrivals, "unverified batch")
        result["cursors"] = subscriber.cursors
        result["client_peak_rss_kib"] = resource.getrusage(resource.RUSAGE_SELF).ru_maxrss
        result["client_memory_peak"] = int(Path("/sys/fs/cgroup/memory.peak").read_text())
        with open("samples.csv", "w", encoding="ascii", newline="") as stream:
            writer = csv.writer(stream, lineterminator="\n")
            writer.writerow(["task", "metric", "command", "offset_ns", "duration_ns"])
            writer.writerows(trial.rows)
        print(json.dumps(result), flush=True)


if __name__ == "__main__":
    main()
