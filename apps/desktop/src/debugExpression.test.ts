import { expect, test } from "vitest";
import { debugExpressionAt, type DebugLanguage } from "./debugExpression";

/** The name under the `^` marker, which sits before the hovered character. */
function at(marked: string, language?: DebugLanguage) {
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
  ["let x = ^people;", "people"],
  ["let x = peo^ple.len();", "people"],
  ["se^lf.count + 1", "self"],
  ["let ch^eck = 1;", "check"],
  ["let ^r#type = 1;", "r#type"],
  ["let r#ty^pe = 1;", "r#type"],
  ["let r = 1; ^r", "r"],
  ["items[start..en^d]", "end"],
  ["items[start..=en^d]", "end"],
  ["Config { size: 1, ..ba^se }", "base"],
  ["Point { x: ag^e }", "age"],
  ["Point { ag^e, name }", "age"],
  ["fn f(a: i32, co^unt: i32) {}", "count"],
  ["{ items.map(|a: i32, co^unt: i32| a) }", "count"],
  ["{ let f = |a: i32, co^unt: i32| a; }", "count"],
  ["{ let f = move |a: i32, co^unt: i32| a; }", "count"],
  ["{ tot^al = 1; }", "total"],
  ["if rea^dy != other {}", "ready"],
  ["if rea^dy!=other {}", "ready"],
  ["pair @ (fir^st, _)", "first"],
  // Raw, byte and C strings end where Rust says they do.
  ['r"C:\\" ; pat^h', "path"],
  ['r#"say "hi" \\"#; na^me', "name"],
  ['r##"a "# b"##; na^me', "name"],
  ['br#"a " b"#; na^me', "name"],
  ['b"a \\" b"; na^me', "name"],
  ['c"a"; na^me', "name"],
  ['"two\nlines"; na^me', "name"],
  ['"// no comment"; na^me', "name"],
  // Characters and lifetimes.
  ["let c = 'a'; na^me", "name"],
  ["let c = '\\''; na^me", "name"],
  ["let c = '\"'; na^me", "name"],
  ["let c = '\\n'; na^me", "name"],
  ["let c = '\\x41'; na^me", "name"],
  ["let c = '\\u{1f600}'; na^me", "name"],
  ["let c = '😀'; na^me", "name"],
  ["let c = b'\"'; na^me", "name"],
  ["fn f<'a>(na^me: &'a str) {}", "name"],
  ["fn f<'a,'b>(a: &'a str, na^me: &'b str) {}", "name"],
  ["let s: &'static str = na^me;", "name"],
  ["'outer: loop { break 'outer; } na^me", "name"],
  // Comments nest.
  ["/* a /* b */ c */ na^me", "name"],
  ["// it's\nna^me", "name"],
])("reads the Rust %j as the name %j", (source, expected) => {
  expect(at(source, "rust")).toMatchObject({ text: expected, member: false });
});

test("a raw identifier starts at its prefix", () => {
  expect(at("let r#ty^pe = 1;", "rust")?.start).toBe(4);
});

test.each([
  "person.na^me",
  "self.na^me + 1",
  "people\n    .na^me",
  "people. /* all /* of */ them */ na^me",
  "items[0].na^me",
  "pair.0.na^me",
  "make()?.na^me",
  "Color::Re^d",
  "std::f64::consts::P^I",
  "Point { na^me: value }",
  "Point { age: 2, na^me: value }",
  "Point { f: |a| a, na^me: value }",
  "Point { bits: a | b, na^me: value }",
])("takes the Rust %j to name a member", (source) => {
  expect(at(source, "rust")).toMatchObject({ member: true });
});

test.each([
  "// peo^ple",
  "/* peo^ple */",
  "/* a /* b */ peo^ple */",
  "/* never closed peo^ple",
  '"peo^ple"',
  '"{peo^ple}"',
  '"a \\" peo^ple"',
  'r"peo^ple"',
  'r#"a " peo^ple"#',
  '^r#"a"#',
  'b"peo^ple"',
  'br#"a " peo^ple"#',
  '^br"a"',
  "'p^'",
  "b'p^'",
  "'\\u{1f6^00}'",
  "&'li^fe str",
  "&'sta^tic str",
  "'out^er: loop {}",
  "people.it^er()",
  "mak^e(1)",
  "pars^e::<i32>()",
  "printl^n!(\"{}\", 1)",
  "ve^c![1]",
  "Ve^c<i32>",
  "Col^or::Red",
  "1^2",
  "1^2u8",
  "l^et x = 1;",
  "let m^ut x = 1;",
  "x.awa^it",
  "Se^lf",
  "let ^_ = 1;",
])("has nothing to show in the Rust %j", (source) => {
  expect(at(source, "rust")).toBeNull();
});

test("a name is read by the rules of its language", () => {
  // `'a` opens a character in C#, and `check` is no keyword in Rust.
  expect(at("f<'a>(na^me)")).toBeNull();
  expect(at("f<'a>(na^me)", "rust")).toMatchObject({ text: "name" });
  expect(at("var fn^ = 1;")).toBeNull();
  expect(at("var f^n = 1;")).toMatchObject({ text: "fn" });
  expect(at("var f^n = 1;", "rust")).toBeNull();
  expect(at("let str^ing = 1;", "rust")).toMatchObject({ text: "string" });
  expect(at("let str^ing = 1;")).toBeNull();
});
