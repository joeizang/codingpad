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

test.each([
  ["const x = peo^ple.length;", "people"],
  ["th^is.hidden + 1", "this"],
  ["let $pr^ice = 1;", "$price"],
  ["let ^$ = 1;", "$"],
  ["naïve_^é = 1", "naïve_é"],
  ["let ty^pe = 1;", "type"],
  ["// Done.\npeo^ple", "people"],
  ["/* // */ peo^ple", "people"],
  ["const s = \"//\" + pat^h;", "path"],
  ["const s = 'it\\'s' + pat^h;", "path"],
  // An unterminated string ends with its line.
  ["const s = 'oops\nb^b", "bb"],
  // Templates.
  ["`total ${cou^nt} items`", "count"],
  ["`${`${cou^nt}`}`", "count"],
  ["`${{ a: 1 }.a} ${cou^nt}`", "count"],
  ["`\\${a} ${cou^nt}`", "count"],
  ["`a` + pat^h", "path"],
  ["`${a}` + pat^h", "path"],
  // Regular expressions, and what only looks like one.
  ["/[/'\"]`/g.test(na^me)", "name"],
  ["return /'/.test(na^me)", "name"],
  ["f(/\"/, na^me)", "name"],
  ["if (ok) /'/.test(na^me)", "name"],
  ["a / b^b / c", "bb"],
  ["f(a) / na^me / '", "name"],
  ["a[0]! / na^me / 2", "name"],
  ["x++ / na^me / 2", "name"],
  // A regular expression comes after these, whatever the spaces and lines.
  ["for (const m of /'/.exec(s)) { cou^nt }", "count"],
  ["for (const [a] of /'/.exec(s)) { cou^nt }", "count"],
  ["for (const { a } of /'/.exec(s)) { cou^nt }", "count"],
  ["for (of of /'/.exec(s)) { cou^nt }", "count"],
  ["for(const m of/'/.exec(s)) cou^nt", "count"],
  ["for await (const x of ys) /'/.test(x); cou^nt", "count"],
  ["for await (const m of /'/.exec(s)) { cou^nt }", "count"],
  ["export default /'/.test(s); cou^nt", "count"],
  ["if(x) /'/.test(s); cou^nt", "count"],
  ["{ if(x) /'/.test(s); cou^nt }", "count"],
  ["while(x) /'/.test(s); cou^nt", "count"],
  ["if (x) { } /'/.test(s); cou^nt", "count"],
  ["if (x) { } else { } /'/.test(s); cou^nt", "count"],
  ["try { } finally { } /'/.test(s); cou^nt", "count"],
  ["function f() { } /'/.test(s); cou^nt", "count"],
  ["class A extends B { } /'/.test(s); cou^nt", "count"],
  ["class A<T> { if(x) { } } /'/.test(s); cou^nt", "count"],
  ["interface A { b: { c: 1 } } /'/.test(s); cou^nt", "count"],
  ["switch (x) { case 1: { } /'/.test(s); cou^nt }", "count"],
  ["switch (x) { default: { } /'/.test(s); cou^nt }", "count"],
  ["label: { } /'/.test(s); cou^nt", "count"],
  ["f(() => { }); { } /'/.test(s); cou^nt", "count"],
  ["const f = () => { }\r\n/'/.test(s); cou^nt", "count"],
  // And a division after these.
  ["const of = 4; of / cou^nt / 2", "count"],
  ["for (let i = of / 2; i < cou^nt / 2; i++) {}", "count"],
  ["for (const x of of / cou^nt / 2) {}", "count"],
  ["f(of / cou^nt / 2)", "count"],
  ["x.of / cou^nt / 2", "count"],
  ["x.default / cou^nt / 2", "count"],
  ["x?.default / cou^nt / 2", "count"],
  ["x.if(y) / cou^nt / 2", "count"],
  ["await (x) / cou^nt / 2", "count"],
  ["({ a: 4 }) / cou^nt / 2", "count"],
  ["x = { a: 4 } / cou^nt / 2", "count"],
  ["x = { a: { b: 4 } / cou^nt / 2 }", "count"],
  ["f({ a: 4 } / cou^nt / 2)", "count"],
  ["`${{ a: 4 } / cou^nt / 2}`", "count"],
  // Names of variables where members can be too.
  ["f(...re^st)", "rest"],
  ["{ ...re^st }", "rest"],
  ["({ size: wid^th })", "width"],
  ["({ siz^e, name })", "size"],
  ["ok ? fir^st : second", "first"],
  ["f({ a: ok ? fir^st : second })", "first"],
  ["{ ok\n  ? fir^st\n  : second }", "first"],
  ["ok ? first : sec^ond", "second"],
  ["function f(a: number, nam^e: string) {}", "name"],
  ["function f(nam^e?: string) {}", "name"],
  ["class A { f() { siz^e = 1; } }", "size"],
  ["class A { size = wid^th; }", "width"],
  ["switch (x) { case siz^e: }", "size"],
  ["if (siz^e < 3) {}", "size"],
  ["(siz^e as number)", "size"],
  ["siz^e!.toFixed", "size"],
])("reads the TypeScript %j as the name %j", (source, expected) => {
  expect(at(source, "typescript")).toMatchObject({ text: expected, member: false });
});

test.each([
  "people.na^me",
  "people?.na^me",
  "people!.na^me",
  "people\n  .na^me",
  "people. /* all */ na^me",
  "items[0].na^me",
  "'abc'.len^gth",
  "`${people.na^me}`",
  "this.#na^me",
  "({ na^me: 1 })",
  "({ age: 2, na^me: 1 })",
  "const { na^me: other } = person;",
  "interface P { age: number; na^me: string }",
  "interface P {\n  age: number\n  na^me?: string\n}",
  "type P = {\n  na^me: string\n}",
  "class A {\n  private readonly na^me = 1;\n}",
  "class A extends B {\n  na^me;\n}",
])("takes the TypeScript %j to name a member", (source) => {
  expect(at(source, "typescript")).toMatchObject({ member: true });
});

test.each([
  "// peo^ple",
  "/* a\n peo^ple */",
  "/* never closed peo^ple",
  "'peo^ple'",
  '"peo^ple"',
  '"a \\" peo^ple"',
  "`peo^ple ${x}`",
  "`${x} peo^ple`",
  "`\npeo^ple",
  "`\\${peo^ple}`",
  "/peo^ple/",
  "for (const m of /peo^ple/.exec(s)) {}",
  "for await (const x of ys) /peo^ple/.test(x);",
  "export default /peo^ple/",
  "if(x) /peo^ple/.test(s)",
  "if (x) { } /peo^ple/.test(s)",
  "/[/]peo^ple/",
  "/a/g^i",
  "peo^ple(1)",
  "people.fi^nd(1)",
  "con^st x = 1;",
  "x instance^of Y",
  "nu^ll",
  "tr^ue",
  "awa^it x",
  "1^2",
  "a ^+ b",
])("has nothing to show in the TypeScript %j", (source) => {
  expect(at(source, "typescript")).toBeNull();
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
