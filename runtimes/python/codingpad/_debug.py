"""The debugger's view of a paused script. Loaded by debug runs only.

The supervisor calls `Inspector.call` through a DAP `evaluate` request, which
debugpy runs on the paused thread. debugpy's own variables request isn't used:
it calls `__repr__` and property getters, stops at 500 items and can't page.
Here, Variables and hover run none of the script's code. Only Evaluate and
breakpoint conditions do.
"""

import ast
import base64
import collections
import ctypes
import datetime
import dis
import enum
import functools
import inspect
import json
import signal
import sys
import threading
import types
import weakref
from itertools import count, islice

import codingpad

NAME = "__codingpad_debug__"

# How long an evaluation may run. The supervisor waits longer than this before
# it gives up on the session.
_LIMIT = 5
_MAX_TEXT = 1000
_NO_VALUE = "(no value)"
_TIMED_OUT = (
    "The evaluation took too long and was stopped. If it waits for another "
    "thread, that can't run while the debugger is paused."
)
_MISSING = object()

_DEBUGGER_PREFIXES = ("__codingpad_", "__pydevd", "_pydev")
# Names that Python itself puts in a namespace.
_PYTHON_NAMES = frozenset(
    "__annotate__ __annotate_func__ __annotations__ __builtins__ __class__ "
    "__classdict__ __conditional_annotations__ __doc__ __firstlineno__ "
    "__module__ __qualname__ __static_attributes__ __type_params__".split()
)

_SEQUENCES = (list, tuple, set, frozenset, collections.deque)
_FUNCTIONS = (types.FunctionType, types.BuiltinFunctionType)
# Types to show by their repr, which runs no script code.
_PLAIN_TYPES = (complex, range, memoryview)
_PLAIN_MODULES = frozenset(
    "datetime decimal fractions ipaddress pathlib re uuid zoneinfo".split()
)


class EvaluationTimeout(BaseException):
    """Raised inside an evaluation to stop it."""


class _Unavailable(Exception):
    """A failure to explain to the user as it is."""


def _interrupt_main():
    """Send SIGINT to the main thread, so that it also ends a `time.sleep`."""
    if sys.platform == "win32":
        signal.raise_signal(signal.SIGINT)  # `interrupt_main` wouldn't wake it.
    else:
        signal.pthread_kill(threading.main_thread().ident, signal.SIGINT)


class Deadline:
    """Runs work on the paused thread and interrupts it after `_LIMIT` seconds."""

    def __init__(self, thread_type, handler):
        self._thread_type = thread_type
        self._handler = handler
        self._gate = threading.Lock()
        self._expired = False

    def check(self):
        """Called by the kernel's SIGINT handler, on the main thread."""
        if self._expired:
            self._expired = False
            raise EvaluationTimeout

    def run(self, work):
        thread = threading.get_ident()
        done = threading.Event()

        def interrupt():
            # Only a signal ends a blocking call, and only on the main thread.
            if (
                thread == threading.main_thread().ident
                and signal.getsignal(signal.SIGINT) is self._handler
            ):
                self._expired = True
                _interrupt_main()
            else:
                ctypes.pythonapi.PyThreadState_SetAsyncExc(
                    ctypes.c_ulong(thread), ctypes.py_object(EvaluationTimeout)
                )

        def watch():
            wait = _LIMIT
            while not done.wait(wait):
                with self._gate:
                    if not done.is_set():
                        interrupt()
                wait = 1  # Script code can catch the exception and carry on.

        self._thread_type(target=watch, daemon=True).start()
        try:
            return work()
        finally:
            finished = False
            while not finished:
                try:
                    with self._gate:
                        self._expired = False
                        done.set()
                    # Python raises one that is still pending no later than when
                    # a loop repeats. Withdrawing it instead hangs Python 3.11.
                    for _ in range(3):
                        pass
                    finished = True
                except EvaluationTimeout:
                    pass


class _Reply(str):
    """An answer to the supervisor. debugpy keeps what an evaluation returned
    until the script resumes, and with it the values the answer refers to."""

    __slots__ = ("pause",)


class _Pause:
    """What the replies during one pause refer to. Lives as long as they do, so
    they keep none of a script's values alive while it runs. Before Python 3.13 a
    function's frame may: Python stores the `f_locals` it returned in the frame."""

    _numbers = count(1)

    def __init__(self):
        self.containers = []
        self.references = {}
        # Its own registry, so handles from another pause or the run don't match.
        self.registry = codingpad._Registry()
        self.registry.reset(f"debug{next(self._numbers)}")

    def refer(self, container):
        reference = self.references.get(id(container))
        if reference is None:
            self.containers.append(container)
            reference = self.references[id(container)] = len(self.containers)
        return reference

    def container(self, reference):
        if not 0 < reference <= len(self.containers):
            raise _Unavailable("Variables are not available for this pause.")
        return self.containers[reference - 1]

    def dump(self, build, *arguments):
        """Build a dump node whose handles belong to this pause."""
        run = codingpad._registry
        codingpad._registry = self.registry
        try:
            return build(*arguments)
        finally:
            codingpad._registry = run


class _Bindings:
    """The names that code binds at a script's top level, by how it binds them."""

    _DEFINITIONS = (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)

    def __init__(self):
        self._defined = set()
        self._imported = {}  # Each name's possible (module, attribute) origins.
        self._starred = set()  # The modules of `from … import *`.
        self._assigned = set()

    def add(self, tree, names=None):
        """Record what `tree` binds, or only `names` if other names are local."""
        # Not a recursive visitor: a long expression is deeper than Python allows.
        pending = [(tree, names)]
        while pending:
            node, names = pending.pop()
            self._record(node, names)
            body = names
            if isinstance(node, (*self._DEFINITIONS, ast.Lambda)):
                body = set()  # A `global` statement adds to it.
            elif isinstance(node, ast.Global) and names is not None:
                names.update(node.names)
            children = []
            for field, value in ast.iter_fields(node):
                if isinstance(node, ast.comprehension) and field == "target":
                    continue  # Local to the comprehension.
                for child in value if isinstance(value, list) else [value]:
                    if isinstance(child, ast.AST):
                        children.append((child, body if field == "body" else names))
            pending.extend(reversed(children))

    def _record(self, node, names):
        def is_ours(name):
            return name is not None and (names is None or name in names)

        if isinstance(node, self._DEFINITIONS):
            if is_ours(node.name):
                self._defined.add(node.name)
        elif isinstance(node, (ast.Import, ast.ImportFrom)):
            module = getattr(node, "module", None)
            for alias in node.names:
                name = alias.asname or alias.name.partition(".")[0]
                if name == "*":
                    self._starred.add(module)
                elif is_ours(name):
                    self._imported.setdefault(name, []).append((module, alias.name))
        else:
            if isinstance(node, ast.Name):
                name = node.id if isinstance(node.ctx, ast.Store) else None
            elif isinstance(node, ast.MatchMapping):
                name = node.rest
            elif isinstance(node, (ast.ExceptHandler, ast.MatchAs, ast.MatchStar)):
                name = node.name
            else:
                return
            if is_ours(name):
                self._assigned.add(name)

    def defines(self, name, value, namespace):
        """Whether `value` is there because of a definition or an import."""
        kind = type(value)
        if kind is types.ModuleType:
            return True
        if name not in self._assigned:
            return (
                name in self._defined
                or name in self._imported
                or self._is_import(name, value)
            )
        # The script does both, so look at which of them it did last.
        if issubclass(kind, type):
            origin = (_class_text(value, "__qualname__"), _class_module(value))
            is_definition = origin == (name, "__main__")
        elif kind is types.FunctionType:
            is_definition = (
                str.__str__(value.__qualname__) == name
                and value.__globals__ is namespace
            )
        elif kind is types.BuiltinFunctionType:
            is_definition = False
        else:
            return False
        return (is_definition and name in self._defined) or self._is_import(name, value)

    def _is_import(self, name, value):
        origins = [(module, name) for module in self._starred]
        return any(
            _module_names(module).get(attribute) is value
            for module, attribute in origins + self._imported.get(name, [])
        )


class _Scope:
    """The names of one of a frame's scopes, as they were when it was read."""

    def __init__(self, variables):
        self.variables = variables


class Inspector:
    """Answers the supervisor about the paused script. `scope` holds the
    script's globals before it runs, `tree` is its syntax tree, `labelled` marks
    output as Evaluate's, and `report` sends the supervisor a failed breakpoint
    condition."""

    __slots__ = (
        "_initial", "_bindings", "_deadline", "_labelled", "_report", "_pause", "_conditions"
    )

    def __init__(self, scope, tree, deadline, labelled, report):
        self._initial = dict(scope)
        self._bindings = _Bindings()
        self._bindings.add(tree)
        self._deadline = deadline
        self._labelled = labelled
        self._report = report
        self._pause = lambda: None
        self._conditions = {}

    def __repr__(self):
        return "<CodingPad debugger>"

    def call(self, payload):
        """Run one of the methods below: base64 JSON in, base64 JSON out."""
        pause = self._pause()
        if pause is None:
            pause = _Pause()
            self._pause = weakref.ref(pause)
        try:
            method, *arguments = json.loads(base64.b64decode(payload))
            reply = {"result": self._METHODS[method](self, pause, *arguments)}
        except EvaluationTimeout:
            reply = {"error": _TIMED_OUT}
        except _Unavailable as error:
            reply = {"error": str(error)}
        except BaseException as error:
            reply = {"error": _message(error)}
        text = json.dumps(reply, ensure_ascii=False).encode("utf-8", "replace")
        result = _Reply(base64.b64encode(text).decode("ascii"))
        result.pause = pause
        return result

    # Variables and hover. None of these may run the script's code.

    def _scopes(self, pause, frame_id):
        frame = _find_frame(frame_id)
        scopes = [("Locals", self._variables(frame.f_locals, frame), False)]
        if frame.f_locals is not frame.f_globals:
            # Collapsed at first.
            scopes.append(("Globals", self._variables(frame.f_globals, frame), True))
        return [
            {
                "name": name,
                "expensive": expensive,
                "variablesReference": pause.refer(_Scope(variables)),
                "namedVariables": len(variables),
            }
            for name, variables, expensive in scopes
        ]

    def _children(self, pause, reference, start, size):
        container = pause.container(reference)
        return [
            {"name": name, **_describe(pause, value)}
            for name, value in _items(container, start, start + size)
        ]

    def _hover(self, pause, frame_id, name):
        frame = _find_frame(frame_id)
        # A local without a value yet still hides a global of that name.
        namespace = frame.f_locals
        if name not in namespace and name not in _local_names(frame):
            namespace = frame.f_globals
        value = namespace.get(name, _MISSING)
        if value is _MISSING or not self._is_shown(name, value, namespace, frame):
            return None
        return _describe(pause, value)

    def _variables(self, namespace, frame):
        return [
            (name, value)
            for name, value in list(namespace.items())
            if self._is_shown(name, value, namespace, frame)
        ]

    def _is_shown(self, name, value, namespace, frame):
        # Python and debugpy also store values under names no script can use.
        if (
            type(name) is not str
            or not name.isidentifier()
            or name in _PYTHON_NAMES
            or name.startswith(_DEBUGGER_PREFIXES)
        ):
            return False
        if namespace is not frame.f_globals:
            return True
        if self._initial.get(name, _MISSING) is value:
            return False  # `dump`, `db` and so on, unless the script replaced it.
        # The script's imports, functions and classes aren't its data.
        return not self._bindings.defines(name, value, namespace)

    # Evaluate.

    def _evaluate(self, pause, frame_id, text):
        frame = _find_frame(frame_id)

        def work():
            try:
                tree = ast.parse(text, "<evaluate>", "eval")
                code = compile(tree, "<evaluate>", "eval", dont_inherit=True)
            except SyntaxError:
                tree = ast.parse(text, "<evaluate>")
                code = _compile_statement(tree, frame)
            # What it assigns to the script's globals is data from now on.
            is_top_level = frame.f_locals is frame.f_globals
            self._bindings.add(
                tree, None if is_top_level else set(frame.f_globals) - _local_names(frame)
            )
            value = _run(code, frame)
            if isinstance(tree, ast.Module):
                return {"message": _NO_VALUE}
            return {"node": pause.dump(codingpad._tree, value)}

        return self._limited(work)

    def _expand(self, pause, handle, cursor, size):
        def work():
            try:
                return {"node": pause.dump(codingpad._expand, handle, cursor, size)}
            except KeyError:
                if handle in pause.registry.values:
                    raise  # The script's own.
                raise _Unavailable(
                    "That result is no longer available. Evaluate the expression again."
                ) from None

        return self._limited(work)

    def _limited(self, work):
        def described():
            try:
                return work()
            except (EvaluationTimeout, _Unavailable):
                raise
            except BaseException as error:
                # Describing it runs code too.
                raise _Unavailable(_message(error)) from None

        with self._labelled():
            return self._deadline.run(described)

    _METHODS = {
        "scopes": _scopes,
        "variables": _children,
        "hover": _hover,
        "evaluate": _evaluate,
        "expand": _expand,
    }

    # Breakpoint conditions.

    def stops(self, payload):
        """Whether to stop at a line, given its breakpoints. debugpy calls this
        as the condition, and would itself stop at a condition that fails."""
        caller = sys._getframe(1)
        checked = self._conditions.get(payload)
        if checked is None:
            decoded = json.loads(base64.b64decode(payload))
            breakpoints = [[item, None] for item in decoded["breakpoints"]]
            checked = self._conditions[payload] = decoded["version"], breakpoints
        version, breakpoints = checked
        stop = False
        for entry in list(breakpoints):
            breakpoint, code = entry
            condition = (breakpoint.get("condition") or "").strip()
            if not condition:
                stop = True
                continue
            try:
                if code is None:
                    code = entry[1] = compile(
                        condition, "<condition>", "eval", dont_inherit=True
                    )
                if eval(code, _visible_names(caller)):
                    stop = True
            except BaseException as error:
                # Report it once. It stays off, as the supervisor doesn't send
                # the line again while other breakpoints are set.
                if entry in breakpoints:
                    breakpoints.remove(entry)
                self._report(breakpoint, version, _message(error))
        return stop


def _message(error):
    name = type(error).__name__
    try:
        # A SyntaxError's text also names the file, which isn't the script.
        text = error.msg if isinstance(error, SyntaxError) else str(error)
    except Exception:
        text = "<exception str() failed>"
    return f"{name}: {text}"[: codingpad._MAX_STRING] if text else name


def _find_frame(frame_id):
    """The frame that debugpy calls `frame_id`. This runs on the paused thread,
    so the script's frames are among its callers."""
    # debugpy numbers the objects it mentions, and has no public way back.
    schema = sys.modules["_pydevd_bundle._debug_adapter.pydevd_base_schema"].BaseSchema
    identity = schema._translate_id_from_dap(frame_id)
    frame = sys._getframe(1)
    while frame is not None:
        if id(frame) == identity:
            return frame
        frame = frame.f_back
    raise _Unavailable("CodingPad can't read this frame.")


def _local_names(frame):
    return _code_local_names(frame.f_code)


@functools.lru_cache
def _code_local_names(code):
    names = frozenset((*code.co_varnames, *code.co_cellvars, *code.co_freevars))
    if names.isdisjoint(code.co_names):
        return names
    # Since Python 3.12 they include the variables of comprehensions, while the
    # rest of the function may use a global of the same name.
    return names - {
        instruction.argval
        for instruction in dis.get_instructions(code)
        if instruction.opname in ("LOAD_GLOBAL", "STORE_GLOBAL", "DELETE_GLOBAL")
    }


def _visible_names(frame):
    """One namespace with the globals and locals that code in `frame` sees. At the
    top level it is the script's own. Elsewhere it is a copy."""
    if frame.f_locals is frame.f_globals:
        return frame.f_globals
    local = dict(frame.f_locals)
    names = {**frame.f_globals, **local}
    # A local without a value yet still hides a global of that name.
    for name in _local_names(frame) - local.keys():
        names.pop(name, None)
    return names


def _compile_statement(tree, frame):
    if frame.f_locals is not frame.f_globals and any(
        isinstance(target, ast.Name)
        for node in ast.walk(tree)
        if isinstance(node, ast.Delete)
        for target in node.targets
    ):
        raise _Unavailable("Deleting a variable isn't supported in this frame.")
    return compile(tree, "<evaluate>", "exec", dont_inherit=True)


def _run(code, frame):
    """Run `code` as if it were in `frame`, keeping its assignments."""
    if frame.f_locals is frame.f_globals:
        return eval(code, frame.f_globals)
    # Nested functions and comprehensions only see globals, so one namespace has
    # to hold the frame's locals too. Copy what the code assigned back from it.
    before = _visible_names(frame)
    names = dict(before)
    try:
        return eval(code, names)
    finally:
        assigned = {
            name: value
            for name, value in names.items()
            if before.get(name, _MISSING) is not value
        }
        if assigned:
            _assign(frame, assigned)


def _assign(frame, assigned):
    local_names = _local_names(frame)
    # Read again: the code may have changed locals through a closure.
    namespace = frame.f_locals
    for name, value in assigned.items():
        is_global = (
            name in frame.f_globals and name not in namespace and name not in local_names
        )
        (frame.f_globals if is_global else namespace)[name] = value
    if sys.version_info < (3, 13) and frame.f_code.co_flags & inspect.CO_OPTIMIZED:
        # `f_locals` is only a copy there.
        ctypes.pythonapi.PyFrame_LocalsToFast(ctypes.py_object(frame), ctypes.c_int(0))


# Reading values without running the script's code. `len(value)`, `vars(value)`
# or `isinstance(value, …)` could each call something the script defines, so use
# the built-in type's own methods, on the value's real type. A metaclass can do the
# same to a class: `kind.__name__`, `type.__getattribute__(kind, "__name__")`, `==`
# and `in` could all call it, so read a class through `type`'s own descriptors and
# compare classes with `is`.


def _class_attribute(kind, name):
    return type.__dict__[name].__get__(kind)


def _class_text(kind, name="__name__"):
    # A plain copy, as a class can be named by a subclass of `str`.
    return str.__str__(_class_attribute(kind, name))


def _class_module(kind):
    try:
        module = _class_attribute(kind, "__module__")
    except AttributeError:  # The script deleted it.
        return ""
    return module if type(module) is str else ""


def _is_any(kind, kinds):
    return any(kind is other for other in kinds)


def _module_names(name):
    """What an imported module contains, without calling its `__getattr__`."""
    module = sys.modules.get(name)
    if not issubclass(type(module), types.ModuleType):
        return {}
    return types.ModuleType.__dict__["__dict__"].__get__(module) or {}


def _package(kind):
    """The top-level package that `kind` comes from. Empty for a class that isn't
    where it says it is, as a script can set any `__module__`."""
    module = _class_module(kind)
    if _module_names(module).get(_class_text(kind)) is not kind:
        return ""
    return module.partition(".")[0]


def _builtin_base(kind, bases):
    return next((base for base in bases if issubclass(kind, base)), None)


def _describe(pause, value):
    """A value's type, text and children, as a DAP variable. A string's text is
    a JSON string, with its `length` if it had to be cut."""
    kind = type(value)
    type_name = _class_text(kind)
    row = {"type": type_name, "variablesReference": 0}
    if issubclass(kind, str):
        text = str.__str__(value)
        if len(text) > codingpad._MAX_STRING:
            row["length"] = len(text)
        row["value"] = json.dumps(text[: codingpad._MAX_STRING], ensure_ascii=False)
        return row
    try:
        row["value"] = _plain_text(value, kind)
    except Exception:
        row["value"] = f"{type_name} object"
    if row["value"] is not None:
        return row
    size = _size(value, kind)
    noun = "items" if _builtin_base(kind, _SEQUENCES) else "fields"
    row["value"] = f"{type_name} ({size} {noun})"
    if size:
        row["variablesReference"] = pause.refer(value)
        row["indexedVariables" if noun == "items" else "namedVariables"] = size
    return row


def _plain_text(value, kind):
    """The text for a value with nothing to expand, or None."""
    if value is None:
        return "None"
    if issubclass(type(kind), enum.EnumMeta):
        name = _attributes(value, kind).get("_name_")
        if type(name) is str:
            return f"{_class_text(kind)}.{name}"
    if kind is bool:
        return bool.__repr__(value)
    if issubclass(kind, int):
        try:
            return _cut(int.__repr__(value))
        except ValueError:  # Python limits how many digits it converts.
            return f"<int with {int.bit_length(value)} bits>"
    if issubclass(kind, float):
        return float.__repr__(value)
    base = _builtin_base(kind, (bytes, bytearray))
    if base is not None:
        shown = base.__repr__(base.__getitem__(value, slice(_MAX_TEXT)))
        return _cut(shown) if base.__len__(value) <= _MAX_TEXT else f"{shown[:_MAX_TEXT]}…"
    package = _package(kind)
    if kind is datetime.datetime or kind is datetime.time:
        zone = value.tzinfo
        if zone is not None and _package(type(zone)) not in _PLAIN_MODULES:
            # The script's own time zone, whose repr is the script's too.
            text = repr(value.replace(tzinfo=None))
            return f"{text[:-1]}, tzinfo={_class_text(type(zone))} object)"
    if _is_any(kind, _PLAIN_TYPES) or package in _PLAIN_MODULES:
        return _cut(repr(value))
    if package == "numpy" and not value.dtype.hasobject:
        return _cut(repr(value))
    if _is_any(kind, _FUNCTIONS):
        return f"function {str.__str__(value.__name__)}"
    if issubclass(kind, type):
        return f"class {_class_text(value)}"
    if kind is types.ModuleType:
        return "module"
    if _size(value, kind) == 0 and _builtin_base(kind, (*_SEQUENCES, dict)) is None:
        return f"{_class_text(kind)} object"
    return None


def _cut(text):
    return text if len(text) <= _MAX_TEXT else f"{text[:_MAX_TEXT]}…"


def _size(value, kind):
    base = _builtin_base(kind, (*_SEQUENCES, dict))
    return base.__len__(value) if base else len(_attributes(value, kind))


def _items(container, start, stop):
    """The (name, value) pairs from `start` up to `stop` of a container."""
    if type(container) is _Scope:
        return container.variables[start:stop]
    kind = type(container)
    if issubclass(kind, dict):
        pairs = islice(dict.items(container), start, stop)
        return [(_key_text(key), value) for key, value in pairs]
    base = _builtin_base(kind, _SEQUENCES)
    if base is None:
        return list(_attributes(container, kind).items())[start:stop]
    fields = _class_attribute(kind, "__dict__").get("_fields") if base is tuple else None
    named = (
        type(fields) is tuple
        and len(fields) == tuple.__len__(container)
        and all(type(field) is str for field in fields)
    )
    return [
        (fields[index] if named else f"[{index}]", value)
        for index, value in enumerate(
            islice(base.__iter__(container), start, stop), start
        )
    ]


def _key_text(key):
    kind = type(key)
    if issubclass(kind, str):
        return _cut(str.__repr__(key))
    if kind is tuple:
        items = ", ".join(_key_text(item) for item in key[:10])
        return _cut(f"({items}, …)" if len(key) > 10 else f"({items})")
    try:
        text = _plain_text(key, kind)
    except Exception:
        text = None
    return text or f"{_class_text(kind)} object"


def _attributes(value, kind):
    """An object's own attributes: its slots and `__dict__`, not properties."""
    found = {}
    if issubclass(kind, BaseException):
        found["args"] = BaseException.args.__get__(value)
    dictionary = _MISSING
    for owner in _class_attribute(kind, "__mro__"):
        own = _class_attribute(owner, "__dict__")
        if "__slots__" in own:
            for name, member in own.items():
                if type(member) is types.MemberDescriptorType:
                    try:
                        found.setdefault(name, member.__get__(value))
                    except AttributeError:
                        pass  # Not assigned yet.
        if dictionary is _MISSING and "__dict__" in own:
            dictionary = own["__dict__"]
    if _is_any(type(dictionary), (types.GetSetDescriptorType, types.MemberDescriptorType)):
        dictionary = dictionary.__get__(value)
        if isinstance(dictionary, dict):
            for name, item in dict.items(dictionary):
                if type(name) is str:  # Any other key's `__hash__` could be the script's.
                    found[name] = item
    # SQLAlchemy's bookkeeping is hidden in dumps too.
    return {name: item for name, item in found.items() if not name.startswith("_sa_")}
