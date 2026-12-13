"""Replay a phase inside the isolated network namespace of one engine."""
from contextlib import ExitStack
from hashlib import sha256
import json
from queue import Queue
import socket
from threading import Thread

from wire import connect, require


class Subscriber:
    def __init__(self, signals, feeds, cursors, offline):
        self.signals = signals
        self.feeds = feeds
        self.cursors = cursors
        self.offline = offline
        self.digest = sha256()
        self.received = Queue()
        self.count = 0

    def listen(self):
        # No expected results or generator input enter this thread.
        try:
            while True:
                notice = self.signals.notice()
                if notice == "END":
                    self.received.put(None)
                    return
                self.count += 1
                self.digest.update((notice + "\n").encode("ascii"))
                revision, owner, worker = notice.split()
                for actor in (owner, worker):
                    if actor in self.offline:
                        continue
                    command = f"WATCH {actor} {self.cursors[actor]}"
                    reply = self.feeds.call(command)
                    require(reply.startswith(f"OK {revision}|"), (command, reply[:100]))
                    self.cursors[actor] = int(revision)
                    self.received.put((command, reply))
        except Exception as error:
            self.received.put(error)

    def next(self):
        message = self.received.get(timeout=30)
        if isinstance(message, Exception):
            raise message
        return message

    def stop(self, thread):
        if thread.is_alive():
            for conn in (self.signals, self.feeds):
                try:
                    conn.socket.shutdown(socket.SHUT_RDWR)
                except OSError:
                    pass
        thread.join(timeout=10)
        require(not thread.is_alive(), "subscriber failed to exit")


def run(client, subscriber, source):
    expected = sha256()
    counts = {"requests": 0, "batches": 0}
    cursors = subscriber.cursors
    replacement = None
    for i, line in enumerate(source, 1):
        group, cmd, answer, notice = line.rstrip("\n").split("\t")
        if notice:
            expected.update((notice + "\n").encode("ascii"))
        if replacement is not None:
            actual, result = replacement
            require(group == "resync" and actual == cmd, (actual, cmd))
            replacement = None
        elif group == "notification":
            actual, result = subscriber.next()
            require(actual == cmd, (actual, cmd))
            counts["batches"] += 1
        else:
            require(group != "resync", "unexpected resnapshot")
            if group == "reconnect":
                actor = cmd.split()[1]
                actual = f"WATCH {actor} {cursors[actor]}"
                require(actual == cmd, (actual, cmd))
                cmd = actual
            result = client.call(cmd)
            if group == "reconnect" and result == "ERR RESYNC":
                read = f"READ {actor}"
                replacement = (read, client.call(read))
        if result != answer:
            raise AssertionError(f"line {i} {cmd} got {result[:160]!r}, expected {answer[:160]!r}")
        if group in ("setup", "reconnect", "resync") and cmd.startswith(("READ ", "WATCH ")):
            if result.startswith("OK "):
                cursors[cmd.split()[1]] = int(result.partition("|")[0].split()[1])
        counts["requests"] += 1
    # Observe all queued notices, including transitions with two offline actors.
    require(replacement is None, "unverified resnapshot")
    client.barrier()
    require(subscriber.next() is None, "unexpected recipient batch")
    require(expected.digest() == subscriber.digest.digest(), "wakeup stream differs")
    counts["wakeups"] = subscriber.count
    return counts


def calibration_rows(source, durations, clock):
    """Time uninterrupted task intervals, excluding setup, replay and audits."""
    start = None
    current = None
    for line in source:
        group, cmd, _ = line.split("\t", 2)
        if group == "submit" and cmd.startswith("EDIT "):
            task = cmd.split()[4]
            if task != current:
                now = clock()
                if start is not None:
                    durations.append(now - start)
                start, current = now, task
        elif group == "reconnect" and start is not None:
            durations.append(clock() - start)
            start = None
        yield line
    require(start is None, "missing calibration boundary")


def main():
    with open("config.json", encoding="ascii") as config_file:
        config = json.load(config_file)
    with ExitStack() as stack:
        def channel(role):
            return connect(stack, config["engine"], role, config["sha"])

        subscriber = Subscriber(channel("SUBSCRIBE"), channel("FEEDS"),
                                config["cursors"], set(config["offline"]))
        client = channel("COMMAND")
        listener = Thread(target=subscriber.listen, daemon=True)
        listener.start()
        durations = []
        try:
            with open("checks.tsv", encoding="ascii") as source:
                if config.get("calibration"):
                    from time import perf_counter_ns
                    source = calibration_rows(source, durations, perf_counter_ns)
                counts = run(client, subscriber, source)
        finally:
            subscriber.stop(listener)
        print(json.dumps({"counts": counts, "cursors": subscriber.cursors, "ns": durations}))


if __name__ == "__main__":
    main()
