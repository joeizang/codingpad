import { describe, expect, test } from "vitest";
import { Syntax, returnsCall } from "../../../kernels/typescript/debugSyntax";

/** The statement on the line with `text`, at that text. */
function statement(script: string, text: string) {
  const before = script.slice(0, script.indexOf(text)).split("\n");
  return new Syntax(script).statement(before.length - 1, before.at(-1)!.length);
}

describe("a statement", () => {
  // All as Bun prints them.
  test.each([
    'return "yield";',
    "return 'await yield';",
    "return `await yield`;",
    'return "\\"await\\" yield";',
    "return 1; // await yield",
    "return /* await yield */ 1;",
    "return /[/\"`]await yield/.test(x);",
    "f(o.await, o.yield, { await: 1, yield: 2 });",
    "const o = { await() {}, yield() {} };",
    "f(awaited, $await, yield_, #yield);",
    "f(`\nawait\nyield`);",
    // What another function waits for doesn't hold this one up.
    "return list.map(async (item) => await item);",
    "return list.map(async (item) => {\n  await item;\n});",
    "const o = { async *m() {\n  yield await 1;\n} };",
    "const f = x ? async (y) => y ? await 1 : await 2 : 3;",
  ])("%j neither awaits nor yields", (code) => {
    expect(statement(code, code)).toMatchObject({ awaits: false, yields: false });
  });

  test.each([
    "return await f();",
    'const s = "a" + await f();',
    "f([...await g()]);",
    "return `await ${await f()}`;",
    "return `${`${await f()}`}`;",
    "f(`\n`, await g());",
    "const n = a / b / await c;",
    "const n = i++ / await c / 2;",
    "for await (const item of list) {\n  f(item);\n}",
    "if (await f()) {\n  g();\n}",
    "const f = x ? (y) => y ? 1 : 2 : await 3;",
    "f((x) => x, await g());",
  ])("%j awaits", (code) => {
    expect(statement(code, code)).toMatchObject({ awaits: true, yields: false });
  });

  test.each(["yield;", "yield 1;", "const x = yield* f();", "return `${yield 1}`;"])("%j yields", (code) => {
    expect(statement(code, code)).toMatchObject({ awaits: false, yields: true });
  });

  test("is only the head of one with a block, and ends before the next one", () => {
    const script = "if (x) {\n  await 1;\n} else if (y) {\n  f(); // {\n  yield 2;\n}";
    expect(statement(script, "if (x)")).toMatchObject({ awaits: false, yields: false });
    expect(statement(script, "await 1")).toMatchObject({ awaits: true, yields: false });
    expect(statement(script, "else if")).toMatchObject({ awaits: false, yields: false });
    expect(statement(script, "f();")).toMatchObject({ awaits: false, yields: false });
    expect(statement(script, "yield 2")).toMatchObject({ awaits: false, yields: true });
  });

  test("in an arrow function is that function's, and not the one around it", () => {
    const script = "const f = async (x) => await g(x), h = (x) => x;";
    expect(statement(script, "const f")).toMatchObject({ awaits: false, yields: false });
    expect(statement(script, "await g")).toMatchObject({ awaits: true, yields: false });
    expect(statement(script, "x;")).toMatchObject({ awaits: false, yields: false });
  });
});

describe("a call that replaces the function returning it", () => {
  test.each([
    "return f(1);",
    "return list.map((x) => x + 1);",
    "return list.map(async (x) => {\n  await x;\n});",
    "return a ? f(b) : 1;",
    "return a && b.c[0](d);",
    "return a, f();",
    "return `\n`.concat(a);",
  ])("%j has one", (code) => {
    expect(statement(code, code).tailCalls).toBe(true);
  });

  test.each([
    "return;",
    "return a;",
    'return "f()";',
    "return f(1) + f(2);",
    "return f().length;",
    "return new Shape(1);",
    "return await f();",
    "return [f()];",
    "return { a: f() };",
    "return (a) => f(a);",
    "f(1);",
    "const a = f(1);",
  ])("%j has none", (code) => {
    expect(statement(code, code).tailCalls).toBe(false);
  });

  test("can be all of an arrow function", () => {
    const script = "const f = (x) => g(x), h = async (x) => x;";
    expect(statement(script, "g(x)").tailCalls).toBe(true);
    expect(statement(script, "x;").tailCalls).toBe(false);
    expect(statement(script, "const f").tailCalls).toBe(false);
  });
});

describe("an expression's value", () => {
  // All as Bun prints them.
  test.each([
    "f()",
    "(f(a))",
    "(async () => fail())()",
    "a.b[0](c)",
    "a?.b()",
    "f(a).then(b)",
    "new Promise((resolve) => resolve(1))",
    "new Job",
    'import("a")',
    "query`a ${b}`",
    "a || f()",
    '"" || f()',
    "f() ?? a",
    "a && f()",
    "a && (b || f())",
    "a ? b : f()",
    "a ? b ? c : f() : d",
    "a ? (b) => b ? 1 : 2 : f()",
    "a, f()",
    "a = f()",
    "a.b ??= f()",
  ])("%j can be what a call gave", (code) => {
    expect(returnsCall(code)).toBe(true);
  });

  test.each([
    "p",
    "(p)",
    "a.p",
    'a["p()"]',
    "a[f()]",
    "f().p",
    "new Job().p",
    "f(1) && p",
    "f(), p",
    "(f(1), p)",
    "f() ? p : q",
    "a || (b ? p : q)",
    "a = p",
    "(a) => f(a)",
    "async () => f()",
    "function() {\n  f();\n}",
    "class {\n  a = f();\n}",
  ])("%j is something there was", (code) => {
    expect(returnsCall(code)).toBe(false);
  });
});

test("finds the innermost function, from its parameters on, and whether it is async", () => {
  const script = [
    "async function outer(a = first()) {",
    "  if (a) {",
    "    second();",
    "  }",
    "  return [1].map((x) => third(x));",
    "}",
    "class Shape {",
    "  static async *[Symbol.iterator]() {",
    "    fourth();",
    "  }",
    "  catch() {",
    "    fifth();",
    "  }",
    '  async "a b"() {',
    "    sixth();",
    "  }",
    "}",
    "seventh(async () => eighth());",
    "class Large extends mixin(Shape) {",
    "  size = ninth();",
    "}",
    "for await (const x of y) {",
    "  tenth();",
    "}",
  ].join("\n");
  const syntax = new Syntax(script);
  const at = (text: string) => {
    const before = script.slice(0, script.indexOf(text)).split("\n");
    return syntax.functionAt(before.length - 1, before.at(-1)!.length);
  };
  expect(["first", "second", "third", "fourth", "fifth", "sixth", "seventh", "eighth", "ninth", "tenth"].map((name) => at(name)?.async))
    .toEqual([true, true, false, true, false, true, undefined, true, undefined, undefined]);
  expect(at("first")).toBe(at("second"));
});

describe("the top level", () => {
  const declared = (script: string) => new Syntax(script).topLevel().map(({ name, kind }) => `${kind} ${name}`);

  test.each([
    ["let a, b = 1, c;", ["variable a", "variable b", "variable c"]],
    ["const { a, b: c, d = x ? y : z, ...e } = f, [g, , [h] = [i], ...j] = k;", "acdeghj".split("").map((name) => `variable ${name}`)],
    ["const { [key()]: a, \"b c\": { d } } = e;", ["variable a", "variable d"]],
    ["let a = (b, c) => b, d = { e: 1, f() {} };", ["variable a", "variable d"]],
    ["function a() {\n  let b;\n  var c;\n}\nasync function* d(e) {}", ["function a", "function d"]],
    ["class A extends B {\n  static {\n    var c;\n  }\n}\nlet D = class E {\n};", ["class A", "variable D"]],
    ["export const a = 1;\nexport default function b() {}\nexport default class extends C {\n}", ["variable a", "function b"]],
    // `var` belongs to the module wherever it is, and the others to their block.
    ["for (var i = 0, n = 2; i < n; i++) {\n  let a;\n  var b;\n}", ["variable i", "variable n", "variable b"]],
    ["for (const a of b) {\n  const c = a;\n}", []],
    ["await using a = b();\nusing c = d;", ["variable a", "variable c"]],
    ['const s = "let a;", t = `const b ${1}`; // let c;', ["variable s", "variable t"]],
    ["const o = { let: 1, class: 2 };\no.const = o.function;", ["variable o"]],
    ["let $a, \\u{e9}t\\u{e9}, _b;", ["variable $a", "variable été", "variable _b"]],
  ])("of %j", (script, names) => {
    expect(declared(script)).toEqual(names);
  });
});

test("knows where a function catches what is thrown", () => {
  const script = [
    "try {",
    "  first();",
    "  list.map(() => second());",
    "} catch {",
    "  third();",
    "}",
    "try {",
    "  fourth();",
    "} finally {",
    "  fifth();",
    "}",
    "function f() {",
    "  try {",
    "    try {",
    "      sixth();",
    "    } finally {",
    "    }",
    "  } catch (error) {",
    "  }",
    "}",
  ].join("\n");
  const syntax = new Syntax(script);
  const caught = ["first", "second", "third", "fourth", "fifth", "sixth"].filter((name) => {
    const before = script.slice(0, script.indexOf(name)).split("\n");
    return syntax.catches(before.length - 1, before.at(-1)!.length);
  });
  expect(caught).toEqual(["first", "sixth"]);
});

test("tells a `throw` from other statements", () => {
  expect(statement('throw new Error("x");', "throw").throws).toBe(true);
  expect(statement("f(() => {\n  throw 1;\n});", "f(").throws).toBe(false);
});
