"""Verify that the listener follows real notices without a request schedule."""
import unittest
from unittest.mock import Mock

from subscriber import Subscriber, run


class ListenerTest(unittest.TestCase):
    def listener(self, messages):
        self.signals = Mock()
        self.signals.notice.side_effect = [*messages, "END"]
        self.feeds = Mock()
        return Subscriber(self.signals, self.feeds, {"A": 1, "B": 2, "C": 3}, {"C"})

    def test_arrival_drives_replay_and_advances_each_saved_cursor(self):
        listener = self.listener(["4 A B", "6 A C"])
        self.feeds.call.side_effect = ["OK 4|OPENED 4", "OK 4|OPENED 4", "OK 6|CHANGED 6"]
        listener.listen()
        self.assertEqual([listener.next()[0] for _ in range(3)],
                         ["WATCH A 1", "WATCH B 2", "WATCH A 4"])
        self.assertIsNone(listener.next())
        self.assertEqual(listener.cursors, {"A": 6, "B": 4, "C": 3})

    def test_missing_batch_never_advances_cursor(self):
        listener = self.listener(["4 A B"])
        self.feeds.call.return_value = "OK 4"
        listener.listen()
        with self.assertRaises(RuntimeError):
            listener.next()
        self.assertEqual(listener.cursors, {"A": 1, "B": 2, "C": 3})

    def test_reconnect_fetches_snapshot_immediately_on_gap(self):
        listener = self.listener([])
        listener.listen()
        client = Mock()
        client.call.side_effect = ["ERR RESYNC", "OK 100 0"]

        def commands():
            yield "reconnect\tWATCH C 3\tERR RESYNC\t\n"
            self.assertEqual(client.call.call_count, 2)
            client.call.assert_called_with("READ C")
            yield "resync\tREAD C\tOK 100 0\t\n"

        run(client, listener, commands())
        self.assertEqual(listener.cursors["C"], 100)

    def test_extra_wakeup_is_detected_even_when_both_recipients_are_offline(self):
        listener = self.listener(["4 A C"])
        listener.offline.add("A")
        listener.listen()
        with self.assertRaisesRegex(RuntimeError, "wakeup stream differs"):
            run(Mock(), listener, [])
        self.feeds.call.assert_not_called()


if __name__ == "__main__":
    unittest.main()
