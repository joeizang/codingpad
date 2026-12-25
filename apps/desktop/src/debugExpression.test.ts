import { expect, test } from "vitest";
import { debugExpressionAt } from "./debugExpression";

/** The name under the `^` marker, which sits before the hovered character. */
function at(marked: string, language = "csharp") {
  const offset = marked.indexOf("^");
  return debugExpressionAt(marked.replace("^", ""), offset, language);
}

test.each([
  ["var x = ^people;", "people"],
  ["var x = peo^ple.Count;", "people"],
  ["var w^hen = 1;", "when"],
  ["th^is.hidden + 1", "this"],
  ['$"total {cou^nt} items"', "count"],
  ['$"{cou^nt:N2}"', "count"],
  ['$$"""{ {{cou^nt}} }"""', "count"],
  ['$"{a}" + ^b', "b"],
  ['var s = "x"; ^s', "s"],
  ['@"C:\\" + pat^h', "path"],
  ["// Done.\npeo^ple", "people"],
  ["array[start..en^d]", "end"],
  ["ok ? fir^st : second", "first"],
  ["ok ? first : sec^ond", "second"],
  ["{ tot^al = 1; }", "total"],
  ["int a = 1, ^b = 2;", "b"],
  ["if (x == new Foo()) { tot^al = 1; }", "total"],
  ["new Person { Age = ag^e }", "age"],
  ["f(na^me)", "name"],
])("reads %j as the name %j", (source, expected) => {
  expect(at(source)).toMatchObject({ text: expected, member: false });
});

test.each([
  "var x = people.Cou^nt;",
  "a.b?.^c",
  "this.hid^den + 1",
  "people\n  .Cou^nt",
  "people. /* all of them */ Cou^nt",
  "people. // all\n  Cou^nt",
  "Get().Na^me",
  "items[0].Na^me",
  '"abc".Len^gth',
  "node->Ne^xt",
  "global::Sys^tem.Math",
  "new Person { Na^me = name }",
  "new Person(1) { Age = 2, Na^me = name }",
  "new() { Na^me = name }",
  'new { Label = "}", Tot^al = 3 }',
  "person with { Na^me = name }",
  "Make(na^me: 1)",
  "x is { Ag^e: > 3 }",
])("takes %j to name a member", (source) => {
  expect(at(source)).toMatchObject({ member: true });
});

test.each([
  "// peo^ple",
  "/* a\n peo^ple */",
  '"peo^ple"',
  '@"say ""peo^ple"""',
  '"""\n peo^ple\n """',
  '$"peo^ple {x}"',
  "'p^'",
  "people.Wh^ere(p => p)",
  "Make (^)",
  "new Li^st<int>()",
  "i^nt x",
  "1^2",
])("has nothing to show in %j", (source) => {
  expect(at(source)).toBeNull();
});

test.each([
  ["total = ^people", "people"],
  ["print(peo^ple.name)", "people"],
  ["mat^ch = 1", "match"],
  ["^self.hidden", "self"],
  ["naïve_^é = 1", "naïve_é"],
  ["# Done.\npeo^ple", "people"],
  ["s = 'it\\'s' + ^s", "s"],
  ['s = "C:\\\\"; ^s', "s"],
  ['"""a "quoted" word""" + ^b', "b"],
  ["'''it's''' + ^b", "b"],
  ['x = 1 if"a"else ^b', "b"],
  // An unterminated string ends with its line.
  ["s = 'oops\n^b", "b"],
  ["s = 'oops\r\n^b", "b"],
  // A backslash continues it, whichever way the script's lines end.
  ['s = "a\\\nb" + ^b', "b"],
  ['s = "a\\\r\nb" + ^b', "b"],
  ['s = r"a\\\r\nb" + ^b', "b"],
  ['s = f"a\\\r\n{^b}"', "b"],
  ["a <^b", "b"],
  ["^a<b", "a"],
  ["{^key: 1}", "key"],
  ["items[^start:end]", "start"],
  ["items[start:^end]", "end"],
  ["f(^name)", "name"],
  ["f(name=^name)", "name"],
  ["f(^name == 1)", "name"],
  ["a, ^b = 1, 2", "b"],
  ["f(x)\na, ^b = 1, 2", "b"],
  ["[a, ^b] = pair", "b"],
  ['f"total {cou^nt} items"', "count"],
  ['F"{cou^nt}"', "count"],
  ['rf"\\d{cou^nt}"', "count"],
  ['f"\\{cou^nt}"', "count"],
  ['f"\\N{BULLET} {cou^nt}"', "count"],
  ['f"{{{cou^nt}}}"', "count"],
  ['f"{cou^nt!r:>10}"', "count"],
  ['f"{cou^nt=}"', "count"],
  ['f"{cou^nt:%H:%M}"', "count"],
  ['f"{value:>{wid^th}}"', "width"],
  ['f"{value:>{width}} {cou^nt}"', "count"],
  ['f"{items[a:^b]}"', "b"],
  ['f"{ {1: ^b}[1] }"', "b"],
  ['f"{a != ^b}"', "b"],
  ['f"""\n{cou^nt}\n"""', "count"],
  ["f\"{names['a']} {cou^nt}\"", "count"],
  ['f"{a}" + ^b', "b"],
])("reads the Python %j as the name %j", (source, expected) => {
  expect(at(source, "python")).toMatchObject({ text: expected, member: false });
});

test.each([
  "people.na^me",
  "people . na^me",
  "(people\n  .na^me)",
  "(people.  # all\n  na^me)",
  "people.\\\n  na^me",
  '"abc".up^per',
  "items[0].na^me",
  'f"{people.na^me}"',
  "Person(na^me=1)",
  "Person(1, na^me = 2)",
  "Person(\n  1,  # first\n  na^me=2)",
  "Person([1, 2], na^me=2)",
])("takes the Python %j to name a member", (source) => {
  expect(at(source, "python")).toMatchObject({ member: true });
});

test.each([
  "# peo^ple",
  "x = 1  # peo^ple",
  '"peo^ple"',
  "'peo^ple'",
  '"it\'s peo^ple"',
  '"""\npeo^ple\n"""',
  "'''\n\"peo^ple\"\n'''",
  'r"peo^ple"',
  'r"\\" peo^ple"',
  '"a\\\r\npeo^ple"',
  '^f"{x}"',
  'b"peo^ple"',
  '"{peo^ple}"',
  'f"peo^ple {x}"',
  'f"{{peo^ple}}"',
  'f"\\N{BUL^LET}"',
  'f"{x:peo^ple}"',
  'f"{x!^r}"',
  'f"{x} peo^ple"',
  "f\"{names['peo^ple']}\"",
  "people.app^end(1)",
  "pr^int (1)",
  "imp^ort os",
  "x is No^ne",
  "Tr^ue",
  "wh^ile x:",
  "1^2",
  "a ^+ b",
])("has nothing to show in the Python %j", (source) => {
  expect(at(source, "python")).toBeNull();
});

test("has nothing to show in a language without a debugger", () => {
  expect(at("peo^ple", "typescript")).toBeNull();
});
