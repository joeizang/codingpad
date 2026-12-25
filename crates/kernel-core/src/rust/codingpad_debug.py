"""CodingPad's part of CodeLLDB, imported into its Python for each debug run.

CodeLLDB's own "simple expressions" follow Python on LLDB's types, which gives
wrong answers for Rust: a bool variable is always false, 7 / 2 is 3.5, a char
never equals a char literal, and an index past the end of a Vec reads whatever
is there. This evaluates Rust syntax with Rust's rules instead. It only reads
memory: nothing here runs code in the script.

It also shows the entries of BTreeMap and BTreeSet, for which the Rust
toolchain has no LLDB formatters, and of HashMap and HashSet, for which it has
slow ones: a map of 200,000 entries takes them 17 seconds even to count, and
CodeLLDB then leaves out the variables after it. Chars and floats are written as
Rust writes them.
"""

import functools
import itertools
import json
import math
import re
import struct
import sys
import time

import lldb

# Windows debug information doesn't give the types of a map's entries.
TYPED_ENTRIES = sys.platform != "win32"
MAX_STRING = 1 << 20
# LLDB cuts off a string after 1,024 characters.
MAX_SHOWN = 1_000
MAX_NODES_DEEP = 40
# Well within the time CodingPad waits for an evaluation.
SEARCH_SECONDS = 5


class DebugError(Exception):
    """A problem to show to the user."""


# Expressions become tuples: an operation and its operands.

ESCAPES = {"n": "\n", "r": "\r", "t": "\t", "0": "\0", "\\": "\\", "'": "'", '"': '"'}
INTEGERS = {
    sign + str(bits): (sign == "i", bits) for sign in "iu" for bits in (8, 16, 32, 64, 128)
}
INTEGERS.update(isize=(True, 64), usize=(False, 64))
FLOATS = ("f32", "f64")
SUFFIX = r"(?:_*(" + "|".join([*INTEGERS, *FLOATS]) + r"))?(?!\w)"
RADIX = re.compile(r"0(?:x([\da-fA-F_]+?)|o([0-7_]+?)|b([01_]+?))" + SUFFIX)
NUMBER = re.compile(r"(\d[\d_]*?)(\.\d[\d_]*?|\.(?![.\w]))?([eE][+-]?[\d_]*\d)?" + SUFFIX)
RAW_STRING = re.compile(r'r(#*)"(.*?)"\1', re.S)
STRING = re.compile(r'"((?:[^"\\]|\\.)*)"', re.S)
CHAR = re.compile(r"(b?)'([^'\\]|\\(?:x[\da-fA-F]{2}|u\{[\da-fA-F_]+\}|.))'", re.S)
ESCAPE = re.compile(r"\\(?:x([\da-fA-F]{2})|u\{([\da-fA-F_]+)\}|\n\s*|(.))", re.S)
NAME = re.compile(r"(?:r#)?([^\W\d]\w*)")
# Loosest first. Comparisons can't be chained, as in Rust.
BINARY = [
    ("||",),
    ("&&",),
    ("==", "!=", "<=", ">=", "<", ">"),
    ("|",),
    ("^",),
    ("&",),
    ("<<", ">>"),
    ("+", "-"),
    ("*", "/", "%"),
]
COMPARISONS = 2
OPERATOR = re.compile(r"\|\||&&|<<=|>>=|<<|>>|[-+*/%&|^=!<>]=|=>|\.\.=?|[-+*/%&|^<>=!]")


def unescape(text):
    def replace(match):
        code = match[1] or (match[2] or "").replace("_", "")
        if code:
            return chr(int(code, 16)) if int(code, 16) < 0x110000 else "\ufffd"
        if match[3] is None:
            return ""
        if match[3] not in ESCAPES:
            raise DebugError(f"Unknown escape `\\{match[3]}`.")
        return ESCAPES[match[3]]

    return ESCAPE.sub(replace, text)


class Parser:
    def __init__(self, text):
        self.text = text
        self.at = 0

    def parse(self):
        result = self.binary(0)
        self.space()
        if self.at < len(self.text):
            self.unexpected()
        return result

    def space(self):
        while self.at < len(self.text) and self.text[self.at].isspace():
            self.at += 1

    def take(self, pattern):
        self.space()
        match = pattern.match(self.text, self.at)
        if match:
            self.at = match.end()
        return match

    def symbol(self, symbol):
        self.space()
        found = self.text.startswith(symbol, self.at)
        if found:
            self.at += len(symbol)
        return found

    def operator(self, choices):
        self.space()
        match = OPERATOR.match(self.text, self.at)
        if not match or match[0] not in choices:
            return None
        self.at = match.end()
        return match[0]

    def expect(self, symbol):
        if not self.symbol(symbol):
            self.unexpected()

    def unexpected(self):
        self.space()
        rest = self.text[self.at :]
        if not rest:
            raise DebugError("The expression is incomplete.")
        operator = OPERATOR.match(rest)
        if operator and operator[0].endswith("=") and operator[0] not in ("..=", "=="):
            raise DebugError("Values can't be changed while debugging Rust.")
        name = NAME.match(rest)
        found = name[0] if name else operator[0] if operator else rest[0]
        raise DebugError(f"Syntax error: `{found}` was not expected here.")

    def binary(self, level):
        if level == len(BINARY):
            return self.cast()
        left = self.binary(level + 1)
        while operator := self.operator(BINARY[level]):
            left = ("binary", operator, left, self.binary(level + 1))
            if level == COMPARISONS:
                break
        return left

    def cast(self):
        value = self.unary()
        while self.take(re.compile(r"as\b")):
            name = self.take(NAME)
            if not name:
                self.unexpected()
            value = ("cast", value, name[1])
        return value

    def unary(self):
        self.space()
        # `&&x` borrows twice.
        if self.symbol("&"):
            self.take(re.compile(r"mut\b"))
            return self.unary()
        for operator in "-!*":
            if self.symbol(operator):
                return ("unary", operator, self.unary())
        return self.postfix()

    def postfix(self):
        value = self.primary()
        while True:
            self.space()
            if self.text.startswith("..", self.at):
                return value
            if self.symbol("."):
                # Not a number: `pair.0.1` is two fields.
                index = self.take(re.compile(r"\d+"))
                name = index or self.take(NAME)
                if not name:
                    self.unexpected()
                name = index[0] if index else name[1]
                if self.symbol("("):
                    if not self.symbol(")"):
                        raise DebugError(NO_CALLS.format(name))
                    value = ("method", value, name)
                else:
                    value = ("field", value, name)
            elif self.symbol("["):
                value = ("index", value, self.binary(0))
                self.expect("]")
            elif self.text.startswith("(", self.at):
                raise DebugError(NO_CALLS.format(value[1][-1] if value[0] == "path" else "this"))
            else:
                return value

    def primary(self):
        if self.symbol("("):
            value = self.binary(0)
            self.expect(")")
            return value
        if match := self.take(RAW_STRING):
            return ("literal", "str", match[2].encode())
        if match := self.take(STRING):
            return ("literal", "str", unescape(match[1]).encode())
        if match := self.take(CHAR):
            code = ord(unescape(match[2]))
            return ("literal", "u8" if match[1] else "char", code)
        if match := self.take(RADIX):
            digits, base = next((match[i], b) for i, b in ((1, 16), (2, 8), (3, 2)) if match[i])
            digits = digits.replace("_", "")
            if not digits or match[4] in FLOATS:
                self.unexpected()
            return ("literal", match[4] or "int", int(digits, base))
        if match := self.take(NUMBER):
            digits = "".join(match[i] or "" for i in (1, 2, 3)).replace("_", "")
            if match[2] or match[3] or match[4] in FLOATS:
                if match[4] in INTEGERS:
                    self.unexpected()
                return ("literal", match[4] or "float", float(digits))
            return ("literal", match[4] or "int", int(digits))
        match = self.take(NAME)
        if not match:
            self.unexpected()
        if match[0] in ("true", "false"):
            return ("literal", "bool", match[0] == "true")
        path = [match[1]]
        while self.symbol("::"):
            segment = self.take(NAME)
            if not segment:
                self.unexpected()
            path.append(segment[1])
        if re.match(r"!(?!=)", self.text[self.at :]):
            raise DebugError(NO_CALLS.format(path[-1] + "!"))
        return ("path", path)


NO_CALLS = (
    "Can't call `{}`. The debugger reads values without running code; it knows len(), "
    "is_empty(), is_some(), is_none(), is_ok(), is_err() and unwrap()."
)


@functools.lru_cache(256)
def parsed(text):
    return Parser(text).parse()


# Evaluation. A value is an SBValue, or one of these for a computed one.


class Scalar:
    """A number, bool, char or string. The kind is a Rust type, or `int` or
    `float` for a literal whose type isn't settled."""

    def __init__(self, kind, value):
        if kind == "f32":
            try:
                value = struct.unpack("<f", struct.pack("<f", value))[0]
            except OverflowError:
                value = math.copysign(math.inf, value)
        self.kind = kind
        self.value = value


class Variant:
    def __init__(self, name, path):
        self.name = name
        self.path = path


BASIC_TYPES = {
    "bool": lldb.eBasicTypeBool,
    "char": lldb.eBasicTypeChar32,
    "i8": lldb.eBasicTypeSignedChar,
    "u8": lldb.eBasicTypeUnsignedChar,
    "i16": lldb.eBasicTypeShort,
    "u16": lldb.eBasicTypeUnsignedShort,
    "i32": lldb.eBasicTypeInt,
    "u32": lldb.eBasicTypeUnsignedInt,
    "i64": lldb.eBasicTypeLongLong,
    "u64": lldb.eBasicTypeUnsignedLongLong,
    "i128": lldb.eBasicTypeInt128,
    "u128": lldb.eBasicTypeUnsignedInt128,
    "f32": lldb.eBasicTypeFloat,
    "f64": lldb.eBasicTypeDouble,
}
KINDS = {basic: kind for kind, basic in BASIC_TYPES.items()}
KINDS[lldb.eBasicTypeChar] = "i8"
STRINGS = re.compile(
    r"(&(mut )?str|ref(_mut)?\$<str\$>|alloc::string::String|std::path::PathBuf"
    r"|std::ffi::os_str::OsString|alloc::boxed::Box<(str|str\$), ?.*>)$"
)
MAPS = re.compile(r"(std::collections::hash::map::HashMap|(alloc::.*::)BTreeMap)<")
# Since Rust 1.101 these are in alloc::rcs.
SHARED = re.compile(r"alloc::(rc::Rc|sync::Arc|rcs::rc::Rc|rcs::arc::Arc)<")
# The crate generated for a script is codingpad_<hash>.
SCRIPT_CRATE = re.compile(r"codingpad_[0-9a-f]{24}::")
OPTIONS = re.compile(r"(enum2\$<)?core::(option::Option|result::Result)<")


class Context:
    """Where to evaluate. LLDB clears lldb.frame and the like whenever it calls
    one of its formatters, so take them at the start."""

    frame = None
    target = None

    @classmethod
    def enter(cls):
        cls.frame, cls.target = lldb.frame, lldb.target


def checked(value):
    if not value.IsValid():
        raise DebugError("That value can't be read here.")
    # Members of an unformatted value are otherwise unformatted too.
    value.SetPreferSyntheticValue(True)
    error = value.GetError()
    if error.Fail():
        raise DebugError(error.GetCString() or "That value can't be read here.")
    return value


def type_name(value):
    return value.GetType().GetUnqualifiedType().GetName() or ""


def followed(value):
    """What a reference, Box or raw pointer points to. Rust does this itself in
    most places, so nothing here tells the two apart."""
    for _ in range(MAX_NODES_DEEP):
        if not isinstance(value, lldb.SBValue) or not value.GetType().IsPointerType():
            break
        value = checked(value.Dereference())
    return value


def shared(value):
    """The value in an Rc or Arc."""
    if SHARED.match(type_name(value)) and value.GetNumChildren():
        return followed(value.GetChildAtIndex(0))
    return None


def raw_bytes(value):
    data = checked(value).GetData()
    error = lldb.SBError()
    result = data.ReadRawData(error, 0, data.GetByteSize())
    if error.Fail():
        raise DebugError(error.GetCString() or "That value can't be read here.")
    return result


def string_bytes(value):
    if type_name(value) in ("std::path::PathBuf", "std::ffi::os_str::OsString"):
        text = value.GetSummary() or '""'
        return text[1:-1].encode()
    length = value.GetNumChildren()
    if length > MAX_STRING:
        raise DebugError("That string is too long to use in an expression.")
    if length == 0:
        return b""
    error = lldb.SBError()
    address = value.GetChildAtIndex(0).GetLoadAddress()
    result = value.GetProcess().ReadMemory(address, length, error)
    if error.Fail():
        raise DebugError(error.GetCString() or "That string can't be read here.")
    return result


def scalar(value):
    """The number, bool, char or string in a value, or None."""
    if isinstance(value, Scalar):
        return value
    if not isinstance(value, lldb.SBValue):
        return None
    if STRINGS.match(type_name(value)):
        return Scalar("str", string_bytes(value))
    value = followed(value)
    if STRINGS.match(type_name(value)):
        return Scalar("str", string_bytes(value))
    ty = value.GetType().GetCanonicalType()
    basic = ty.GetBasicType()
    size = ty.GetByteSize()
    if basic in (lldb.eBasicTypeLong, lldb.eBasicTypeUnsignedLong):
        kind = ("i" if basic == lldb.eBasicTypeLong else "u") + str(size * 8)
    else:
        kind = KINDS.get(basic)
    if kind is None:
        inner = shared(value)
        return scalar(inner) if inner else None
    data = raw_bytes(value)
    if kind in FLOATS:
        return Scalar(kind, struct.unpack("<f" if kind == "f32" else "<d", data)[0])
    number = int.from_bytes(data, "little", signed=kind[0] == "i")
    return Scalar(kind, number != 0 if kind == "bool" else number)


def described(value):
    if isinstance(value, Scalar):
        kind = {"int": "integer", "float": "float", "str": "&str"}.get(value.kind, value.kind)
        return f"`{kind}`"
    if isinstance(value, Variant):
        return f"`{value.path}`"
    found = scalar(value)
    return described(found) if found else "this value"


def is_collection(value):
    return value.GetType().IsArrayType() or (value.GetSummary() or "").startswith("size=")


def collection(value):
    """The Vec, slice, array, map or similar behind any references, or None."""
    value = followed(value)
    if isinstance(value, lldb.SBValue):
        value = shared(value) or value
        if is_collection(value):
            return value
    return None


def variable(path):
    frame = Context.frame
    name = "::".join(path)
    if len(path) == 1:
        found = frame.FindVariable(name)
        if found.IsValid():
            return checked(found)
    while len(path) > 1 and path[0] in ("crate", "self", "super"):
        path = path[1:]
    static = "::".join(path)
    # In Windows debug information LLDB finds them by the last part of their name.
    query = path[-1] if sys.platform == "win32" else static
    # Only the script's own.
    statics = [
        value
        for value in Context.target.FindGlobalVariables(query, 1_000)
        if SCRIPT_CRATE.match(value.GetName().removeprefix("::"))
        and value.GetName().endswith("::" + static)
    ]
    if statics:
        return checked(min(statics, key=lambda value: len(value.GetName())))
    if len(path) > 1 or name == "None":
        return Variant(path[-1], name)
    raise unknown(name)


def unknown(name):
    hint = " The debugger can't see constants." if name.rsplit("::", 1)[-1].isupper() else ""
    return DebugError(f"Cannot find `{name}` in this scope.{hint}")


def variants(value):
    """An enum's current variant and the names of all of them, if known."""
    value = followed(value)
    if not isinstance(value, lldb.SBValue):
        return None
    ty = value.GetType()
    if ty.GetTypeClass() == lldb.eTypeClassEnumeration:
        return value.GetValue(), [member.GetName() for member in ty.GetEnumMembers()]
    layout = value.GetNonSyntheticValue().GetChildMemberWithName("$variants$")
    if not layout.IsValid() and not ty.GetName().startswith("enum2$<"):
        return None
    current = NAME.match(value.GetSummary() or "")
    names = (layout.GetChildAtIndex(i).GetTypeName() for i in range(layout.GetNumChildren()))
    names = [name.rsplit("::", 1)[-1].removesuffix("$Variant") for name in names]
    return (current[0], names) if current else None


def field(value, name):
    value = followed(value)
    for _ in range(MAX_NODES_DEEP):
        if not isinstance(value, lldb.SBValue):
            break
        for view in (value, value.GetNonSyntheticValue()):
            child = view.GetChildMemberWithName(name)
            if child.IsValid():
                return checked(child)
        value = shared(value)
    raise DebugError(f"There is no field `{name}` here.")


def index(value, key, positional):
    """One item. Positional is how CodeLLDB names a map's entries in a path."""
    found = collection(value)
    if found is None:
        raise DebugError("Only arrays, slices and collections can be indexed.")
    if not positional and MAPS.match(type_name(found)):
        return map_entry(found, key)
    key = scalar(key)
    if key is None or not (key.kind == "int" or key.kind in INTEGERS):
        raise DebugError("The index must be an integer.")
    length = found.GetNumChildren()
    if not 0 <= key.value < length:
        raise DebugError(
            f"index out of bounds: the len is {length} but the index is {key.value}"
        )
    return checked(found.GetChildAtIndex(key.value))


def map_entry(value, key):
    if not TYPED_ENTRIES:
        raise DebugError("Maps can't be searched on Windows.")
    if "BTreeMap<" in type_name(value).split("HashMap<")[0]:
        key_type, value_type = btree_types(value)
        entries = btree_entries(value)
    else:
        table = HashTable(value)
        (key_type, key_offset), (value_type, value_offset) = table.fields()
        entries = (
            (address + key_offset, address + value_offset) for address in table.entries()
        )
    deadline = time.monotonic() + SEARCH_SECONDS
    matches = None
    for key_address, value_address in entries:
        matches = matches or key_test(value, key_address, key_type, key)
        if matches(key_address):
            return checked(value.CreateValueFromAddress("value", value_address, value_type))
        if time.monotonic() > deadline:
            raise DebugError("That map has too many entries to search.")
    raise DebugError("There is no entry with that key.")


def key_test(value, address, key_type, wanted):
    """A test of whether the key at an address is the wanted one, given where one
    of them is. LLDB takes long to make a value for each, so read memory if the
    keys are plain numbers or strings."""
    sample = value.CreateValueFromAddress("key", address, key_type)
    # This fails if the types don't match.
    compare("==", sample, wanted)
    process = value.GetProcess()
    found, target = scalar(sample), scalar(wanted)
    kind = found.kind if found else None

    def read(address, size):
        error = lldb.SBError()
        result = process.ReadMemory(address, size, error) if size else b""
        if error.Fail():
            raise DebugError("The map can't be read.")
        return result

    layout = string_layout(sample) if kind == "str" else None
    if layout:
        pointer, length = layout
        size = process.GetAddressByteSize()

        def same_string(address):
            if int.from_bytes(read(address + length, size), "little") != len(target.value):
                return False
            text = int.from_bytes(read(address + pointer, size), "little")
            return read(text, len(target.value)) == target.value

        return same_string
    if kind in INTEGERS and not key_type.IsPointerType():
        size, signed = key_type.GetByteSize(), INTEGERS[kind][0]
        if size * 8 == INTEGERS[kind][1]:
            return lambda address: (
                int.from_bytes(read(address, size), "little", signed=signed) == target.value
            )
    return lambda address: compare(
        "==", value.CreateValueFromAddress("key", address, key_type), wanted
    )


def string_layout(value):
    """Where a &str or String has its pointer and its length."""
    raw = value.GetNonSyntheticValue()
    vec = raw.GetChildMemberWithName("vec")
    if vec.IsValid():
        length = vec.GetChildMemberWithName("len")
        pointer = vec.GetChildMemberWithName("buf")
        for name in ("inner", "ptr", "pointer"):
            pointer = pointer.GetChildMemberWithName(name)
        # Before Rust 1.101 a `Unique` held the `NonNull` that has the pointer.
        if pointer.IsValid() and not pointer.GetType().IsPointerType():
            pointer = pointer.GetChildMemberWithName("pointer")
    else:
        pointer = raw.GetChildMemberWithName("data_ptr")
        length = raw.GetChildMemberWithName("length")
    if not pointer.IsValid() or not length.IsValid():
        return None
    start = value.GetLoadAddress()
    return pointer.GetLoadAddress() - start, length.GetLoadAddress() - start


def variant_method(variant, name):
    """A method of a variant that isn't in a variable. Only `None` has enough in
    its name to answer."""
    if variant.path.split("::")[-2:] not in (["None"], ["Option", "None"]):
        if variant.name.isupper():
            raise unknown(variant.path)
        raise DebugError(
            f"Can't call `{name}` on `{variant.path}`: the debugger has no value for it."
        )
    if name in ("is_none", "is_some"):
        return Scalar("bool", name == "is_none")
    if name == "unwrap":
        raise DebugError("unwrap() would panic: the value is `None`.")
    raise DebugError(NO_CALLS.format(name))


def method(value, name):
    if isinstance(value, Variant):
        return variant_method(value, name)
    if name in ("len", "is_empty"):
        text = scalar(value)
        found = collection(value)
        if text and text.kind == "str":
            length = len(text.value)
        elif isinstance(found, lldb.SBValue):
            length = found.GetNumChildren()
        else:
            raise DebugError(NO_CALLS.format(name))
        return Scalar("usize", length) if name == "len" else Scalar("bool", length == 0)
    value = followed(value)
    known = isinstance(value, lldb.SBValue) and OPTIONS.match(type_name(value))
    if known and (state := variants(value)):
        if name in ("is_some", "is_none", "is_ok", "is_err") and (
            name[3:].capitalize() in state[1] or not state[1]
        ):
            return Scalar("bool", state[0].lower() == name[3:])
        if name == "unwrap":
            if state[0] in ("Some", "Ok"):
                return field(value, "0")
            raise DebugError(f"unwrap() would panic: the value is `{value.GetSummary()}`.")
    raise DebugError(NO_CALLS.format(name))


def truth(value):
    found = scalar(value)
    if found is None or found.kind != "bool":
        raise DebugError(f"Expected a `bool`, found {described(value)}.")
    return found.value


def is_integer(value):
    return value.kind == "int" or value.kind in INTEGERS


def is_float(value):
    return value.kind == "float" or value.kind in FLOATS


def mismatched(left, right):
    return DebugError(f"Mismatched types: {described(left)} and {described(right)}.")


def same_type(left, right):
    """Whether two settled types can be one. LLDB shows a usize variable as the
    unsigned integer of its size, and an isize as the signed one."""
    bits = Context.target.GetAddressByteSize() * 8
    fixed = {"usize": f"u{bits}", "isize": f"i{bits}"}
    return fixed.get(left, left) == fixed.get(right, right)


def numbers(left, right):
    """Give two numbers one kind. Only a literal takes the other one's."""
    settled = [value.kind for value in (left, right) if value.kind not in ("int", "float")]
    if len(settled) == 2 and not same_type(*settled):
        raise mismatched(left, right)
    if is_integer(left) and is_integer(right):
        return settled[0] if settled else "int", left.value, right.value
    if any(value.kind in INTEGERS for value in (left, right)):
        raise mismatched(left, right)
    if not all(is_integer(value) or is_float(value) for value in (left, right)):
        raise mismatched(left, right)
    typed = settled[0] if settled else "float"
    return typed, Scalar(typed, float(left.value)).value, Scalar(typed, float(right.value)).value


def compare(operator, left, right):
    named = [value for value in (left, right) if isinstance(value, Variant)]
    if named:
        state = variants(right if isinstance(left, Variant) else left)
        if len(named) > 1 or state is None or operator not in ("==", "!="):
            raise unknown(named[0].path)
        if state[1] and named[0].name not in state[1]:
            raise DebugError(f"There is no variant `{named[0].path}`.")
        return (state[0] == named[0].name) == (operator == "==")
    first, second = scalar(left), scalar(right)
    if first is None or second is None:
        raise DebugError(
            "Only numbers, bools, chars, strings and variants of an enum can be compared."
        )
    if first.kind == second.kind:
        first, second = first.value, second.value
    else:
        _, first, second = numbers(first, second)
    return {
        "==": first == second,
        "!=": first != second,
        "<": first < second,
        "<=": first <= second,
        ">": first > second,
        ">=": first >= second,
    }[operator]


def fitted(kind, value, action):
    if kind in INTEGERS:
        signed, bits = INTEGERS[kind]
        low = -(1 << (bits - 1)) if signed else 0
        if not low <= value < low + (1 << bits):
            raise DebugError(f"attempt to {action} with overflow")
    return Scalar(kind, value)


def wrapped(kind, value):
    signed, bits = INTEGERS[kind]
    value &= (1 << bits) - 1
    return Scalar(kind, value - (1 << bits) if signed and value >> (bits - 1) else value)


ACTIONS = {
    "+": "add",
    "-": "subtract",
    "*": "multiply",
    "/": "divide",
    "%": "calculate the remainder",
    "<<": "shift left",
    ">>": "shift right",
}


def arithmetic(operator, left, right):
    first, second = scalar(left), scalar(right)
    if first is None or second is None or "str" in (first.kind, second.kind):
        raise DebugError(f"`{operator}` needs numbers.")
    if operator in "&|^" and first.kind == second.kind == "bool":
        a, b = first.value, second.value
        return Scalar("bool", {"&": a and b, "|": a or b, "^": a != b}[operator])
    if operator in ("<<", ">>"):
        if not is_integer(first) or not is_integer(second):
            raise mismatched(left, right)
        kind = "i32" if first.kind == "int" else first.kind
        if not 0 <= second.value < INTEGERS[kind][1]:
            raise DebugError(f"attempt to {ACTIONS[operator]} with overflow")
        if operator == ">>":
            return Scalar(first.kind, first.value >> second.value)
        # Still a literal if it was one, so that it can take another type.
        return Scalar(first.kind, wrapped(kind, first.value << second.value).value)
    kind, a, b = numbers(first, second)
    if kind in FLOATS or kind == "float":
        if operator in "&|^":
            raise DebugError(f"`{operator}` needs integers.")
        return Scalar(kind, float_result(operator, a, b))
    if operator in "/%" and b == 0:
        raise DebugError(
            "attempt to divide by zero"
            if operator == "/"
            else "attempt to calculate the remainder with a divisor of zero"
        )
    if operator in "/%":
        # Rust rounds towards zero and Python down.
        quotient = abs(a) // abs(b) * (1 if (a < 0) == (b < 0) else -1)
        value = quotient if operator == "/" else a - quotient * b
        fitted(kind, quotient, ACTIONS[operator])
        return Scalar(kind, value)
    value = {
        "+": lambda: a + b,
        "-": lambda: a - b,
        "*": lambda: a * b,
        "&": lambda: a & b,
        "|": lambda: a | b,
        "^": lambda: a ^ b,
    }[operator]()
    return fitted(kind, value, ACTIONS.get(operator, "calculate"))


def float_result(operator, a, b):
    try:
        if operator == "/":
            return a / b
        if operator == "%":
            return math.fmod(a, b)
        return {"+": a + b, "-": a - b, "*": a * b}[operator]
    except (ZeroDivisionError, ValueError):
        if operator == "/" and a and not math.isnan(a):
            return math.copysign(math.inf, a) * math.copysign(1, b)
        return math.nan


def unary(operator, value):
    if operator == "*":
        if isinstance(value, lldb.SBValue):
            if value.GetType().IsPointerType():
                return checked(value.Dereference())
            inner = shared(value)
            if inner or scalar(value):
                return inner or value
        raise DebugError("Only references and smart pointers can be dereferenced.")
    found = scalar(value)
    if operator == "!":
        if found and found.kind == "bool":
            return Scalar("bool", not found.value)
        if found and found.kind == "int":
            return Scalar("int", ~found.value)
        if found and is_integer(found):
            return wrapped(found.kind, ~found.value)
        raise DebugError("`!` needs a `bool` or an integer.")
    if found and is_float(found):
        return Scalar(found.kind, -found.value)
    if found and is_integer(found):
        return fitted(found.kind, -found.value, "negate")
    raise DebugError("`-` needs a number.")


def cast(value, target):
    if target not in BASIC_TYPES and target not in INTEGERS:
        raise DebugError(f"Can't convert to `{target}`. Use a number type or `char`.")
    found = scalar(value)
    if found is None:
        state = followed(value)
        if not isinstance(state, lldb.SBValue) or (
            state.GetType().GetTypeClass() != lldb.eTypeClassEnumeration
        ):
            raise DebugError("Only numbers, bools, chars and plain enums can be converted.")
        found = Scalar("int", state.GetValueAsSigned())
    source = found.kind
    allowed = (
        source == target
        or (source not in ("str",) and target in INTEGERS)
        or (target in FLOATS and (is_integer(found) or is_float(found)))
        or (target == "char" and (source == "u8" or source == "int" and 0 <= found.value < 256))
    )
    if not allowed:
        raise DebugError(f"Can't convert {described(found)} to `{target}`.")
    if source == target or target == "char":
        return Scalar(target, found.value)
    if target in FLOATS:
        return Scalar(target, float(found.value))
    if not is_float(found):
        return wrapped(target, int(found.value))
    if math.isnan(found.value):
        return Scalar(target, 0)
    signed, bits = INTEGERS[target]
    low = -(1 << (bits - 1)) if signed else 0
    high = low + (1 << bits) - 1
    if math.isinf(found.value):
        return Scalar(target, high if found.value > 0 else low)
    return Scalar(target, min(max(int(found.value), low), high))


def compute(node, positional=False):
    operation = node[0]
    if operation == "literal":
        return Scalar(node[1], node[2])
    if operation == "path":
        return variable(node[1])
    if operation == "binary" and node[1] in ("&&", "||"):
        left = truth(compute(node[2], positional))
        if left == (node[1] == "||"):
            return Scalar("bool", left)
        return Scalar("bool", truth(compute(node[3], positional)))
    first = compute(node[2] if operation in ("binary", "unary") else node[1], positional)
    if isinstance(first, Variant) and operation not in ("binary", "method"):
        raise unknown(first.path)
    if operation == "field":
        return field(first, node[2])
    if operation == "index":
        return index(first, compute(node[2], positional), positional)
    if operation == "method":
        return method(first, node[2])
    if operation == "cast":
        return cast(first, node[2])
    if operation == "unary":
        return unary(node[1], first)
    second = compute(node[3], positional)
    if node[1] in BINARY[COMPARISONS]:
        return Scalar("bool", compare(node[1], first, second))
    return arithmetic(node[1], first, second)


def shown(value):
    """A result as something CodeLLDB can show."""
    if isinstance(value, Variant):
        raise unknown(value.path)
    if not isinstance(value, Scalar):
        return checked(value)
    kind = value.kind
    if kind == "str":
        # LLDB ends a string at a NUL, and escapes some characters in its own way.
        text = value.value.decode(errors="replace")
        literal = json.dumps(text)
        while len(literal) > MAX_SHOWN:
            text = text[: len(text) * 9 // 10]
            literal = json.dumps(text + "…")
        return literal
    if kind == "int":
        fits = (name for name in ("i32", "i64", "i128", "u128") if in_range(name, value.value))
        kind = next(fits, None)
        if kind is None:
            raise DebugError("That number is too large.")
    elif kind == "float":
        kind = "f64"
    if kind in FLOATS:
        content = struct.pack("<f" if kind == "f32" else "<d", value.value)
    elif kind in ("bool", "char"):
        content = int(value.value).to_bytes(1 if kind == "bool" else 4, "little")
    else:
        if not in_range(kind, value.value):
            raise DebugError(f"That number is out of range for `{kind}`.")
        signed, bits = INTEGERS[kind]
        content = value.value.to_bytes(bits // 8, "little", signed=signed)
        kind = {"isize": "i64", "usize": "u64"}.get(kind, kind)
    target = Context.target
    data = lldb.SBData()
    data.SetDataWithOwnership(
        lldb.SBError(), content, target.GetByteOrder(), target.GetAddressByteSize()
    )
    return target.CreateValueFromData("result", data, target.GetBasicType(BASIC_TYPES[kind]))


def in_range(kind, value):
    signed, bits = INTEGERS[kind]
    low = -(1 << (bits - 1)) if signed else 0
    return low <= value < low + (1 << bits)


# What CodingPad calls. Expressions arrive as hexadecimal UTF-8, because CodeLLDB
# rewrites some characters in a Python expression.


def decoded(expression):
    return bytes.fromhex(expression).decode()


def evaluate(expression):
    Context.enter()
    return shown(compute(parsed(decoded(expression))))


def condition(expression):
    Context.enter()
    return truth(compute(parsed(decoded(expression))))


def holds(expression):
    """A breakpoint's condition, or True if it fails so that CodingPad can ask
    for the reason."""
    try:
        return condition(expression)
    except Exception:
        return True


_collection = (None, None)


def _items(expression, positional):
    global _collection
    Context.enter()
    frame = Context.frame
    # Finding the collection again for each item would be slow.
    key = (Context.target.GetProcess().GetStopID(), frame.GetThread().GetThreadID(), frame.GetFrameID())
    key += (expression, positional)
    if _collection[0] != key:
        value = collection(compute(parsed(decoded(expression)), positional))
        if value is None:
            raise DebugError("That is not a collection.")
        _collection = (key, value)
    return _collection[1]


def item(expression, positional, position):
    return checked(_items(expression, positional).GetChildAtIndex(position))


def item_name(expression, positional, position):
    return _items(expression, positional).GetChildAtIndex(position).GetName()


# BTreeMap and BTreeSet.


def btree_root(value):
    """The node a BTreeMap starts at with its height, and its length."""
    value = value.GetNonSyntheticValue()
    length = value.GetChildMemberWithName("length").GetValueAsUnsigned()
    root = value.GetChildMemberWithName("root")
    root.SetPreferSyntheticValue(True)
    root = root.GetChildMemberWithName("0")
    if not length or not root.IsValid():
        return None, 0, 0
    node = root.GetChildMemberWithName("node").GetChildMemberWithName("pointer")
    height = root.GetChildMemberWithName("height").GetValueAsUnsigned()
    if not node.IsValid() or height > MAX_NODES_DEEP:
        return None, 0, 0
    return node, height, length


def btree_entries(value):
    """Where each key and value of a BTreeMap is, in order."""
    node, height, length = btree_root(value)
    if node is None:
        return iter(())
    key_type, value_type = btree_types(value)
    key_size, value_size = key_type.GetByteSize(), value_type.GetByteSize()
    leaf = node.GetType().GetPointeeType()
    fields = (leaf.GetFieldAtIndex(i) for i in range(leaf.GetNumberOfFields()))
    offsets = {field.GetName(): field.GetOffsetInBytes() for field in fields}
    process = value.GetProcess()
    pointer = process.GetAddressByteSize()

    def walk(address, height):
        error = lldb.SBError()
        count = process.ReadUnsignedFromMemory(address + offsets["len"], 2, error)
        if error.Fail() or count > 11:
            raise DebugError("The map can't be read.")
        if height:
            # An internal node is a leaf followed by its children.
            size = (count + 1) * pointer
            edges = process.ReadMemory(address + leaf.GetByteSize(), size, error)
            if error.Fail():
                raise DebugError("The map can't be read.")
        for position in range(count + 1):
            if height:
                edge = edges[position * pointer : (position + 1) * pointer]
                yield from walk(int.from_bytes(edge, "little"), height - 1)
            if position < count:
                yield (
                    address + offsets["keys"] + position * key_size,
                    address + offsets["vals"] + position * value_size,
                )

    return itertools.islice(walk(node.GetValueAsUnsigned(), height), length)


def btree_types(value):
    ty = value.GetType()
    return ty.GetTemplateArgumentType(0), ty.GetTemplateArgumentType(1)


class BTreeEntries:
    """Children for LLDB: a map's values named by their keys, or a set's keys."""

    def __init__(self, value, _):
        self.value = value
        self.is_set = is_btree_set(value)
        self.update()

    def update(self):
        self.map = self.value.GetNonSyntheticValue()
        if self.is_set:
            self.map = self.map.GetChildMemberWithName("map")
        self.length = btree_root(self.map)[2]
        self.types = btree_types(self.map)
        self.entries = btree_entries(self.map)
        self.found = []
        return False

    def has_children(self):
        return self.length > 0

    def num_children(self):
        return self.length

    def get_child_index(self, name):
        return next((i for i in range(len(self.found)) if self.name(i) == name), -1)

    def get_child_at_index(self, position):
        try:
            missing = max(0, position + 1 - len(self.found))
            self.found.extend(itertools.islice(self.entries, missing))
            key, value = self.found[position]
        except (DebugError, IndexError):
            return None
        address, ty = (key, self.types[0]) if self.is_set else (value, self.types[1])
        return self.map.CreateValueFromAddress(self.name(position), address, ty)

    def name(self, position):
        if self.is_set:
            return f"[{position}]"
        key = self.map.CreateValueFromAddress("key", self.found[position][0], self.types[0])
        name = key.GetSummary() or key.GetValue()
        return name if name and len(name) <= 80 else f"[{position}]"


def is_btree_set(value):
    return "BTreeSet<" in type_name(value).split("BTreeMap<")[0]


def btree_summary(value, _):
    raw = value.GetNonSyntheticValue()
    raw = raw.GetChildMemberWithName("map") if is_btree_set(value) else raw
    return f"size={raw.GetChildMemberWithName('length').GetValueAsUnsigned()}"


# HashMap and HashSet. Without the types of their entries, the toolchain's
# formatters stay in place.


class HashTable:
    """The table in a HashMap or HashSet: a control byte for each slot, preceded
    by the slots themselves in reverse order."""

    CHUNK = 1 << 16

    def __init__(self, value):
        value = value.GetNonSyntheticValue()
        self.is_set = is_hash_set(value)
        # A set holds hashbrown's set, which holds its map.
        base = value.GetChildAtIndex(0)
        base = base.GetChildAtIndex(0) if self.is_set else base
        table = base.GetChildMemberWithName("table")
        inner = table.GetChildMemberWithName("table")
        self.process = value.GetProcess()
        self.length = inner.GetChildMemberWithName("items").GetValueAsUnsigned()
        self.slots = inner.GetChildMemberWithName("bucket_mask").GetValueAsUnsigned() + 1
        self.control = (
            inner.GetChildMemberWithName("ctrl").GetChildAtIndex(0).GetValueAsUnsigned()
        )
        # A key and its value.
        self.type = table.GetType().GetTemplateArgumentType(0).GetCanonicalType()

    def fields(self):
        """The type and offset of the key and of the value."""
        members = {}
        for i in range(self.type.GetNumberOfFields()):
            member = self.type.GetFieldAtIndex(i)
            members[member.GetName().lstrip("_")] = member.GetType(), member.GetOffsetInBytes()
        return members["0"], members["1"]

    def entries(self):
        """Where each entry is."""
        size = self.type.GetByteSize()
        found = 0
        for start in range(0, self.slots, self.CHUNK):
            if found >= self.length:
                return
            error = lldb.SBError()
            count = min(self.CHUNK, self.slots - start)
            control = self.process.ReadMemory(self.control + start, count, error)
            if error.Fail():
                raise DebugError("The map can't be read.")
            for slot, byte in enumerate(control, start):
                if byte < 0x80:
                    found += 1
                    yield self.control - (slot + 1) * size


class HashEntries:
    """Children for LLDB: a map's entries as tuples, or a set's keys."""

    def __init__(self, value, _):
        self.value = value
        self.update()

    def update(self):
        self.table = HashTable(self.value)
        self.entries = self.table.entries()
        self.found = []
        return False

    def has_children(self):
        return self.table.length > 0

    def num_children(self):
        return self.table.length

    def get_child_index(self, name):
        index = name.strip("[]")
        return int(index) if index.isdigit() else -1

    def get_child_at_index(self, position):
        try:
            missing = max(0, position + 1 - len(self.found))
            self.found.extend(itertools.islice(self.entries, missing))
            address, ty = self.found[position], self.table.type
            if self.table.is_set:
                ty, offset = self.table.fields()[0]
                address += offset
        except (DebugError, IndexError, KeyError):
            return None
        return self.value.CreateValueFromAddress(f"[{position}]", address, ty)


def is_hash_set(value):
    return "HashSet<" in type_name(value).split("HashMap<")[0]


def hash_summary(value, _):
    return f"size={HashTable(value).length}"


def slice_summary(value, _):
    length = value.GetNonSyntheticValue().GetChildMemberWithName("length")
    return f"size={length.GetValueAsUnsigned()}"


# Chars and floats.

CHAR_ESCAPES = {character: "\\" + name for name, character in ESCAPES.items() if name != '"'}


def char_summary(value, _):
    code = value.GetValueAsUnsigned()
    if code > 0x10FFFF or 0xD800 <= code < 0xE000:
        return f"<invalid char {code:#x}>"
    character = chr(code)
    if character not in CHAR_ESCAPES and not character.isprintable():
        return f"'\\u{{{code:x}}}'"
    return f"'{CHAR_ESCAPES.get(character, character)}'"


def float_summary(value, _):
    data = value.GetData()
    if data.GetByteSize() == 4:
        number = data.GetFloat(lldb.SBError(), 0)
        # The shortest text that gives this f32 again.
        texts = (f"{number:.{digits}g}" for digits in range(1, 10))
        same = (float(text) for text in texts if Scalar("f32", float(text)).value == number)
        number = next(same, number)
    else:
        number = data.GetDouble(lldb.SBError(), 0)
    return "NaN" if math.isnan(number) else repr(number).replace("e+", "e")


def unset_variable(name):
    """Leave a variable out of the environment the script is about to start with.
    CodeLLDB doesn't apply LLDB's `target.unset-env-vars` to it."""
    target = lldb.debugger.GetSelectedTarget()
    info = target.GetLaunchInfo()
    environment = info.GetEnvironment()
    environment.Unset(name)
    info.SetEnvironment(environment, False)
    target.SetLaunchInfo(info)


def __lldb_init_module(debugger, _):
    # As CodeLLDB sets it, but with the methods of enums on Windows, such as
    # `enum2$<core::option::Option<i32> >::unwrap`.
    lldb.SBDebugger.SetInternalVariable(
        "target.process.thread.step-avoid-regexp",
        r"^(<|enum2\$<)?(std|core|alloc)::",
        debugger.GetInstanceName(),
    )
    names = r'"^alloc::([a-z_]+::)+BTree(Map|Set)<.+>$"'
    hashes = r'"^std::collections::hash::(map::HashMap|set::HashSet)<.+>$"'
    module = __name__
    commands = [
        f"type synthetic add -l {module}.BTreeEntries -x {names} -w CodingPad",
        f"type summary add -e -F {module}.btree_summary -x {names} -w CodingPad",
        f"type summary add -F {module}.char_summary -w CodingPad char32_t",
        f"type summary add -F {module}.float_summary -w CodingPad float double",
    ]
    # The toolchain lists the items of these, and gives only the length of others.
    slices = (
        r'"^((ref|ref_mut|ptr_const|ptr_mut)\$<slice2\$<.+> >'
        r'|alloc::boxed::Box<slice2\$<.+>,.*>)$"'
    )
    commands.append(f"type summary add -e -F {module}.slice_summary -x {slices} -w CodingPad")
    if TYPED_ENTRIES:
        commands += [
            f"type synthetic add -l {module}.HashEntries -x {hashes} -w CodingPad",
            f"type summary add -e -F {module}.hash_summary -x {hashes} -w CodingPad",
        ]
    for command in [*commands, "type category enable CodingPad"]:
        debugger.HandleCommand(command)
