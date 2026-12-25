"""The debugger's helper without a debugger. `python_debug.rs` covers it with one."""

import ast
import base64
import contextlib
import datetime
import json
import math
import signal
import sys
import threading
import time
import types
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


def inspector(source="", scope={}, report=None):
    deadline = _debug.Deadline(threading.Thread, None)
    return _debug.Inspector(
        scope, ast.parse(source), deadline, contextlib.nullcontext, report
    )


shadowed = 7
item = 8


class ConditionTests(unittest.TestCase):
    def setUp(self):
        self.reports = []
        self.inspector = inspector(report=lambda *report: self.reports.append(report))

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
                [(breakpoint, version, reported)] = self.reports
                self.assertEqual(version, 1)
                self.assertEqual(breakpoint, {"line": 1, "condition": condition})
                self.assertTrue(reported.startswith(message), reported)

    def test_a_failing_condition_leaves_the_others_on_its_line(self):
        stops = self.inspector.stops
        self.assertTrue(stops(payload("missing", "True")))
        self.assertTrue(stops(payload("missing", "True")))
        self.assertEqual(len(self.reports), 1)

    def test_a_local_without_a_value_hides_the_global_of_that_name(self):
        self.assertFalse(self.inspector.stops(payload("shadowed == 7")))
        [(_, _, message)] = self.reports
        self.assertEqual(message, "NameError: name 'shadowed' is not defined")
        shadowed = 1
        self.assertTrue(self.inspector.stops(payload("shadowed == 1")))

    def test_a_comprehensions_variable_does_not_hide_the_global_of_that_name(self):
        self.assertEqual([item for item in (1, 2)], [1, 2])
        self.assertTrue(self.inspector.stops(payload("item == 8")))
        self.assertEqual(item, 8)
        self.assertEqual(self.reports, [])


class EvaluationTests(unittest.TestCase):
    def evaluate(self, text, debugger=None):
        frame = sys._getframe(1)
        with mock.patch.object(_debug, "_find_frame", lambda frame_id: frame):
            debugger = debugger or inspector()
            return debugger._evaluate(_debug._Pause(), 1, text)

    def test_a_local_without_a_value_hides_the_global_of_that_name(self):
        for text in ("shadowed", "print(shadowed)", "copy = shadowed"):
            with self.subTest(text), self.assertRaises(_debug._Unavailable) as raised:
                self.evaluate(text)
            self.assertEqual(
                str(raised.exception), "NameError: name 'shadowed' is not defined"
            )
        # Assigning it gives the local a value and leaves the global alone.
        self.evaluate("shadowed = 7")
        self.assertEqual(self.evaluate("shadowed + 1")["node"]["v"], 8)
        self.evaluate("shadowed = 9")
        self.assertEqual(globals()["shadowed"], 7)
        if not self:
            shadowed = 1


class ScriptNameTests(unittest.TestCase):
    """Which of a script's top-level names are listed as its variables."""

    def run_script(self, source, after=""):
        module = types.ModuleType("__main__")
        scope = module.__dict__
        debugger = inspector(source, scope)
        exec(compile(source, "<script>", "exec", dont_inherit=True), scope)
        frame = types.SimpleNamespace(f_globals=scope, f_locals=scope)
        if after:
            with mock.patch.object(_debug, "_find_frame", lambda frame_id: frame):
                debugger._evaluate(_debug._Pause(), 1, after)
        return [name for name, _ in debugger._variables(scope, frame)]

    def test_lists_data_but_not_definitions_and_imports(self):
        for source, expected in [
            ("def work(): pass", []),
            ("async def work(): pass", []),
            ("class Work: pass", []),
            ("if True:\n    def work(): pass", []),
            ("def outer():\n    global work\n    def work(): pass\nouter()", []),
            # Whatever a decorator returns.
            ("def deco(f):\n    def wrapper(): pass\n    return wrapper\n"
             "@deco\ndef work(): pass", []),
            ("@list\n@lambda f: [f]\ndef work(): pass", []),
            ("@lambda c: 5\nclass Work: pass", []),
            ("import json, os.path, json as j, os.path as p", []),
            ("from math import sqrt, sqrt as s, pi, pi as p", []),
            ("from math import *", []),
            ("from __future__ import annotations", []),
            # Functions and classes that the script assigned are its data.
            ("def make():\n    def work(): pass\n    return work\nwork = make()", ["work"]),
            ("def make():\n    class Thing: pass\n    return Thing\nThing = make()", ["Thing"]),
            ("def helper(): pass\naction = helper", ["action"]),
            ("import math\nsqrt = math.sqrt", ["sqrt"]),
            ("[work := len for _ in '1']", ["work"]),
            # A nested scope's names aren't the script's.
            ("sqrt = len\ndef f():\n    from math import sqrt\n    def sqrt(): pass", ["sqrt"]),
            ("@list\n@lambda f: [f]\ndef work(work=1):\n    work = 2\n"
             "(lambda: [work for work in '1'])()", []),
        ]:
            with self.subTest(source):
                self.assertEqual(self.run_script(source), expected)

    def test_a_name_that_is_both_defined_and_assigned_shows_what_came_last(self):
        for source, expected in [
            ("def work(): pass\nwork = 5", ["work"]),
            ("work = 5\ndef work(): pass", []),
            ("class Work: pass\nWork = Work()", ["Work"]),
            ("Work = None\nclass Work: pass", []),
            ("def work(): return lambda: 1\nwork = work()", ["work"]),
            ("def work():\n    def work(): pass\n    return work\nwork = work()", ["work"]),
            ("from math import sqrt as s\ns = s(4)", ["s"]),
            ("s = None\nfrom math import sqrt as s", []),
            ("from math import *\npi = 3", ["pi"]),
            ("try:\n    import nope_codingpad as n\nexcept ImportError:\n    n = None", ["n"]),
            ("def work(): pass\nfor work in range(3): pass", ["work"]),
            ("def work(): pass\ndef f():\n    global work\n    work = 5\nf()", ["work"]),
            ("def work(): pass\nmatch [1, 2]:\n    case [_, *work]: pass", ["work"]),
        ]:
            with self.subTest(source):
                self.assertEqual(self.run_script(source), expected)

    def test_shows_a_definition_that_evaluate_replaced(self):
        source = "def work(): pass"
        self.assertEqual(self.run_script(source, "work = 5"), ["work"])
        self.assertEqual(self.run_script(source, "(work := 5)"), ["work"])
        self.assertEqual(self.run_script(source, "import math as m"), [])

    def test_reads_a_script_with_a_very_long_expression(self):
        _debug._Bindings().add(ast.parse("total = " + "+".join(["1"] * 1500)))


class DescriptionTests(unittest.TestCase):
    def describe(self, value):
        return _debug._describe(_debug._Pause(), value)

    def test_reading_a_class_runs_none_of_its_metaclass(self):
        ran = []

        class Compared(type):
            def __getattribute__(cls, name):
                ran.append(name)
                return super().__getattribute__(name)

            def __eq__(cls, other):
                ran.append("eq")
                return False

            def __hash__(cls):
                ran.append("hash")
                return 1

        def loud(name):
            def get(cls):
                ran.append(name)
                return "loud"

            return property(get)

        # `type.__getattribute__` calls these too.
        names = ("__name__", "__module__", "__mro__", "__dict__")
        Meta = type("Meta", (Compared,), {name: loud(name) for name in names})

        class Thing(metaclass=Meta):
            def __init__(self):
                self.x = 1

        class Items(list, metaclass=Meta):
            pass

        class Pair(tuple, metaclass=Meta):
            _fields = ("left",)

        class Odd(metaclass=Meta):
            __dict__ = Thing()

        thing, items, pair, odd = Thing(), Items([1]), Pair([1]), Odd()
        scope = {"thing": thing, "Thing": Thing, "Other": Thing, "both": Thing}
        debugger = inspector("class Thing: pass\nboth = 1\nclass both: pass")
        frame = types.SimpleNamespace(
            f_globals=scope, f_locals=scope, f_code=(lambda: 0).__code__
        )
        ran.clear()
        self.assertEqual(self.describe(thing)["value"], "Thing (1 fields)")
        self.assertEqual(self.describe(items)["value"], "Items (1 items)")
        self.assertEqual(self.describe(odd)["value"], "Odd object")
        self.assertEqual(self.describe(Thing)["value"], "class Thing")
        self.assertEqual(self.describe({thing: 1})["value"], "dict (1 fields)")
        self.assertEqual(_debug._items(thing, 0, 9), [("x", 1)])
        self.assertEqual(_debug._items(pair, 0, 9), [("left", 1)])
        self.assertEqual(_debug._key_text(thing), "Thing object")
        names = [name for name, _ in debugger._variables(scope, frame)]
        self.assertEqual(names, ["thing", "Other", "both"])
        with mock.patch.object(_debug, "_find_frame", lambda frame_id: frame):
            row = debugger._hover(_debug._Pause(), 1, "thing")
        self.assertEqual(row["type"], "Thing")
        self.assertEqual(ran, [])

    def test_a_class_that_claims_another_module_is_not_trusted(self):
        ran = []

        class Spoof:
            def __repr__(self):
                ran.append("repr")
                return "spoof"

            @property
            def dtype(self):
                ran.append("dtype")
                return self

            hasobject = False

        numpy = types.ModuleType("numpy")
        numpy.ndarray = type("ndarray", (), {})
        with mock.patch.dict(sys.modules, numpy=numpy):
            for module, name in [
                ("datetime", "Spoof"),
                ("datetime", "date"),
                ("pathlib._local", "PosixPath"),
                ("numpy", "Spoof"),
                ("numpy", "ndarray"),
                ("numpy.missing", "ndarray"),
            ]:
                with self.subTest(module=module, name=name):
                    kind = type(name, (Spoof,), {"__module__": module})
                    self.assertEqual(self.describe(kind())["value"], f"{name} object")
        self.assertEqual(ran, [])

    def test_shows_the_real_types_of_those_modules_by_their_repr(self):
        class Array:
            __module__ = "numpy"
            dtype = types.SimpleNamespace(hasobject=False)

            def __repr__(self):
                return "array([1])"

        numpy = types.ModuleType("numpy")
        numpy.Array = Array
        with mock.patch.dict(sys.modules, numpy=numpy):
            self.assertEqual(self.describe(Array())["value"], "array([1])")
        utc = datetime.datetime(2026, 1, 2, tzinfo=datetime.timezone.utc)
        for value in (datetime.date(2026, 1, 2), utc, Path("a"), range(3), 1j):
            self.assertEqual(self.describe(value)["value"], repr(value))
        self.assertEqual(self.describe(math.sqrt)["value"], "function sqrt")

    def test_a_date_does_not_run_the_repr_of_the_scripts_time_zone(self):
        class Zone(datetime.tzinfo):
            def __repr__(self):
                raise AssertionError("ran repr")

        self.assertEqual(
            self.describe(datetime.datetime(2026, 1, 2, 3, 4, tzinfo=Zone()))["value"],
            "datetime.datetime(2026, 1, 2, 3, 4, tzinfo=Zone object)",
        )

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
