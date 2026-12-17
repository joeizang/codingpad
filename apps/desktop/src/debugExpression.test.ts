import { expect, test } from "vitest";
import { debugExpressionAt } from "./debugExpression";

/** The expression under the `^` marker, which sits before the hovered character. */
function at(marked: string): string | undefined {
  const offset = marked.indexOf("^");
  return debugExpressionAt(marked.replace("^", ""), offset)?.text;
}

test.each([
  ["var x = ^people;", "people"],
  ["var x = peo^ple.Count;", "people"],
  ["var x = people.Cou^nt;", "people.Count"],
  ["a.b?.^c.d", "a.b?.c"],
  ["this.hid^den + 1", "this.hidden"],
  ["people\n  .Cou^nt", "people.Count"],
  ["var w^hen = 1;", "when"],
  ['$"total {cou^nt} items"', "count"],
  ['$$"""{ {{cou^nt}} }"""', "count"],
  ['$"{a}" + ^b', "b"],
  ['var s = "x"; ^s', "s"],
  ['@"C:\\" + pat^h', "path"],
])("reads %j as %j", (source, expected) => {
  expect(at(source)).toBe(expected);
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
  "Get().Na^me",
  "items[0].Na^me",
  "i^nt x",
  "1^2",
])("has nothing to evaluate in %j", (source) => {
  expect(at(source)).toBeUndefined();
});

test("a range bound is not a member of the other bound", () => {
  expect(at("array[start..en^d]")).toBe("end");
});
