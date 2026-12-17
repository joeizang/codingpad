import { expect, test } from "vitest";
import { debugExpressionAt } from "./debugExpression";

/** The name under the `^` marker, which sits before the hovered character. */
function at(marked: string) {
  const offset = marked.indexOf("^");
  return debugExpressionAt(marked.replace("^", ""), offset);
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
