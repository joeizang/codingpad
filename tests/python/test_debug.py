"""The debugger's helper without a debugger. `python_debug.rs` covers it with one."""

import base64
import contextlib
import json
import signal
import sys
import threading
import time
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "runtimes/python"))

from codingpad import _debug  # noqa: E402


def payload(*conditions):
    breakpoints = [{"line": 1, "condition": condition} for condition in conditions]
    text = json.dumps({"version": 1, "breakpoints": breakpoints})
    return base64.b64encode(text.encode()).decode()


class ConditionTests(unittest.TestCase):
    def setUp(self):
        self.reports = []
        self.inspector = _debug.Inspector(
            {}, None, contextlib.nullcontext, lambda *report: self.reports.append(report)
        )

    def test_a_condition_is_tested_like_an_if(self):
        items = [1]
        stops = self.inspector.stops
        self.assertTrue(stops(payload("items")))
        self.assertFalse(stops(payload("items[1:]")))
        self.assertTrue(stops(payload("any(item in items for item in (1, 2))")))
        self.assertTrue(stops(payload("items == 5", None)))
        self.assertEqual(self.reports, [])

    def test_a_failing_condition_is_reported_once_and_does_not_stop(self):
        stops = self.inspector.stops
        for condition, message in [
            ("missing", "NameError: name 'missing' is not defined"),
            ("a =", "SyntaxError: invalid syntax"),
            ("__import__('sys').exit()", "SystemExit"),
        ]:
            with self.subTest(condition):
                self.reports.clear()
                self.assertFalse(stops(payload(condition)))
                self.assertFalse(stops(payload(condition)))
                [(breakpoint, reported)] = self.reports
                self.assertEqual(breakpoint, {"line": 1, "condition": condition})
                self.assertTrue(reported.startswith(message), reported)

    def test_a_failing_condition_leaves_the_others_on_its_line(self):
        stops = self.inspector.stops
        self.assertTrue(stops(payload("missing", "True")))
        self.assertTrue(stops(payload("missing", "True")))
        self.assertEqual(len(self.reports), 1)


class DescriptionTests(unittest.TestCase):
    def describe(self, value):
        return _debug._describe(_debug._Pause(), value)

    def test_reading_a_value_runs_none_of_its_code(self):
        ran = []

        class Loud(list):
            def __getattribute__(self, name):
                ran.append(name)
                return super().__getattribute__(name)

            def __len__(self):
                ran.append("len")
                return 0

            def __iter__(self):
                ran.append("iter")
                return iter(())

            def __repr__(self):
                ran.append("repr")
                return "loud"

            @property
            def __class__(self):
                ran.append("class")
                return int

        loud = Loud([7, 8])
        ran.clear()
        self.assertEqual(self.describe(loud)["value"], "Loud (2 items)")
        self.assertEqual(_debug._items(loud, 1, 2), [("[1]", 8)])
        self.assertEqual(ran, [])

    def test_an_object_has_its_own_attributes_but_not_its_properties(self):
        class Slotted:
            __slots__ = ("x", "unset")

        class Point(Slotted):
            def __init__(self):
                self.x = 1
                self.y = 2

            @property
            def total(self):
                raise AssertionError("ran a property")

        point = Point()
        self.assertEqual(self.describe(point)["namedVariables"], 2)
        self.assertEqual(_debug._items(point, 0, 9), [("x", 1), ("y", 2)])

    def test_a_long_string_is_cut_and_keeps_its_length(self):
        row = self.describe("é" * 25_000)
        self.assertEqual(json.loads(row["value"]), "é" * 10_000)
        self.assertEqual(row["length"], 25_000)
        self.assertNotIn("length", self.describe("short"))


class DeadlineTests(unittest.TestCase):
    def setUp(self):
        limit = mock.patch.object(_debug, "_LIMIT", 0.1)
        limit.start()
        self.addCleanup(limit.stop)

    def deadline(self):
        def handler(signum, frame):
            deadline.check()

        deadline = _debug.Deadline(threading.Thread, handler)
        self.addCleanup(signal.signal, signal.SIGINT, signal.signal(signal.SIGINT, handler))
        return deadline

    def spin(self):
        end = time.monotonic() + 30
        while time.monotonic() < end:
            pass

    def test_stops_a_loop_on_the_main_thread(self):
        with self.assertRaises(_debug.EvaluationTimeout):
            self.deadline().run(self.spin)

    def test_ends_a_sleep_on_the_main_thread(self):
        started = time.monotonic()
        with self.assertRaises(_debug.EvaluationTimeout):
            self.deadline().run(lambda: time.sleep(30))
        self.assertLess(time.monotonic() - started, 20)

    def test_stops_a_loop_on_another_thread_that_then_goes_on(self):
        deadline = self.deadline()
        seen = []

        def work():
            try:
                deadline.run(self.spin)
            except _debug.EvaluationTimeout:
                seen.append("stopped")
            seen.append(sum(range(1000)))

        thread = threading.Thread(target=work, daemon=True)
        thread.start()
        thread.join(20)
        self.assertEqual(seen, ["stopped", 499500])

    def test_leaves_quick_work_alone(self):
        self.assertEqual(self.deadline().run(lambda: 5), 5)
        time.sleep(0.3)


if __name__ == "__main__":
    unittest.main()
