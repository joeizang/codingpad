import { describe, expect, test } from "vitest";
import {
  FINAL_DUMP_PREFIX, SourceMap, bunToEditor, decodeMappings, escapeRegExp, externalScripts, firstPauseLine, sameScript,
  withFirstPause,
} from "../../../kernels/typescript/debugSource";

describe("Just My Code", () => {
  test("escapes everything that is special in a pattern", () => {
    const text = "/a+b/(c) [d]{2}/^x$ y|z*?.ts\\";
    expect(new RegExp(`^${escapeRegExp(text)}$`).test(text)).toBe(true);
  });

  test.each([
    "/home/ada/a+b/script.ts",
    "/home/ada/notes (1) [old]/two+two %20 #é.ts",
    "C:\\Users\\Ada\\a+b\\script.ts",
  ])("matches every script but %s", (url) => {
    const external = new RegExp(externalScripts(url));
    expect(external.test(url)).toBe(false);
    for (const other of [
      `${url}x`, `/x${url}`, url.replace(".ts", "_ts"), "/home/ada/aab/script.ts", "node:fs", "", "/tmp/kernel/run.ts",
    ]) {
      expect(external.test(other), other).toBe(true);
    }
  });
});

describe("the script's URL", () => {
  test.each([
    ["/a+b/x #1.ts", "/a+b/x #1.ts", false],
    ["file:///a+b/x%20%231.ts", "/a+b/x #1.ts", false],
    // Not a URL, so its percent sign is only that.
    ["/a/%20.ts", "/a/%20.ts", false],
    ["c:\\Users\\Ada\\x.ts", "C:\\Users\\Ada\\x.ts", true],
    ["c:/Users/Ada/x.ts", "C:\\Users\\Ada\\x.ts", true],
    ["file:///C:/Users/Ada/a%20b.ts", "c:\\Users\\Ada\\a b.ts", true],
  ])("%s is %s", (url, path, windows) => {
    expect(sameScript(url, path, windows)).toBe(true);
  });

  test.each([
    ["/a/X.ts", "/a/x.ts", false],
    ["/a/b\\x.ts", "/a/b/x.ts", false],
    ["/a/x.ts", "/b/x.ts", false],
    ["C:\\a\\x.ts", "D:\\a\\x.ts", true],
    ["", "/a/x.ts", false],
  ])("%s is not %s", (url, path, windows) => {
    expect(sameScript(url, path, windows)).toBe(false);
  });
});

describe("the first pause", () => {
  test.each([
    ["let a = 1;\n", "debugger;let a = 1;\n", 1],
    ["", "debugger;", 1],
    ["#!/usr/bin/env bun\nlet a;", "#!/usr/bin/env bun\ndebugger;let a;", 2],
    ["#!/usr/bin/env bun\r\nlet a;", "#!/usr/bin/env bun\r\ndebugger;let a;", 2],
    // For Bun, U+2028 ends the shebang and its line.
    ["#!bun\u2028let a;", "#!bun\u2028debugger;let a;", 2],
    ["#!/usr/bin/env bun\n", "#!/usr/bin/env bun\ndebugger;", 2],
    // A header is a comment, which can follow the pause.
    ["// codingpad: connection=a\nlet a;", "debugger;// codingpad: connection=a\nlet a;", 1],
    // Only the start of a script can be a shebang.
    ["\n#!x", "debugger;\n#!x", 1],
  ])("of %j", (source, expected, line) => {
    expect(withFirstPause(source)).toBe(expected);
    expect(firstPauseLine(source)).toBe(line);
    expect(firstPauseLine(expected)).toBe(line);
    // Every line stays where it is.
    expect(expected.split("\n")).toHaveLength(source.split("\n").length);
  });

  test("has no place in a script that is only a shebang", () => {
    expect(withFirstPause("#!/usr/bin/env bun")).toBe("#!/usr/bin/env bun");
    expect(firstPauseLine("#!/usr/bin/env bun")).toBeNull();
  });
});

describe("the source map", () => {
  /**
   * What Bun 1.4.5 reported for this script, whose types it removes:
   *
   *      1 #!/usr/bin/env bun                      0 debugger;
   *      2 // codingpad: tag=test                  1 function total(list) {
   *      3 interface Item {                        2   return list.length;
   *      4   name: string;                         3 }
   *      5 }                                       4 const items = [{ name: "a" }];
   *      6 function total(list: Item[]): number {  5 const extra = 1;
   *      7   return list.length;                   6 (await import(…)).dumpFinal(total(items) + extra);
   *      8 }
   *      9 const items: Item[] = [{ name: "a" }]; const extra = 1;
   *     10   total(items) + extra
   */
  const mappings = "AACA;AAIA,SAAS,KAAK,CAAC,MAAsB;AAAA,EACnC,OAAO,KAAK;AAAA;AAEd,MAAM,QAAgB,CAAC,EAAE,MAAM,IAAI,CAAC;AAAG,MAAM,QAAQ;"
    + "AAAA,CACjD,MAAM,8BAA8B,UAAW,MAAM,KAAK,IAAI,KAAM";
  const contents = [
    "#!/usr/bin/env bun",
    "debugger;// codingpad: tag=test",
    "interface Item {",
    "  name: string;",
    "}",
    "function total(list: Item[]): number {",
    "  return list.length;",
    "}",
    'const items: Item[] = [{ name: "a" }]; const extra = 1;',
    `  ${FINAL_DUMP_PREFIX}total(items) + extra))`,
  ].join("\n");
  const map = new SourceMap(mappings, contents);

  test.each([
    // Neither the first pause nor what has no code can be broken on.
    [1, 1],
    [2, 1],
    [5, 1],
    [6, 1],
    [7, 2],
    [8, 4],
    [9, 4],
    [10, 6],
  ])("puts a breakpoint on editor line %i at generated line %i", (line, generated) => {
    expect(map.toGenerated(line)).toEqual({ line: generated, column: 0 });
  });

  test("knows the names that the script has", () => {
    expect(["items", "Item", "extra"].map((name) => map.mentions(name))).toEqual([true, true, true]);
    expect(["item", "_init", "ext"].map((name) => map.mentions(name))).toEqual([false, false, false]);
  });

  test("has nowhere for a breakpoint after the last statement", () => {
    expect(map.toGenerated(11)).toBeNull();
  });

  test.each([
    [0, 0, 2, 0],
    [1, 0, 6, 0],
    [2, 2, 7, 2],
    [4, 0, 9, 0],
    // A second statement on a line gets a line of its own.
    [5, 0, 9, 39],
    // What dumps the last expression starts where the expression does.
    [6, 0, 10, 2],
    [6, 47, 10, 2],
    [6, 53, 10, 8],
  ])("shows generated %i:%i at %i:%i", (line, column, editorLine, editorColumn) => {
    expect(map.toEditor(line, column)).toEqual({ line: editorLine, column: editorColumn });
  });

  test("moves code after the first pause on its line back", () => {
    // `debugger;let a = 1;` becomes two lines.
    const moved = new SourceMap("AAAA;AAAS", "debugger;let a = 1;");
    expect(moved.toEditor(0, 0)).toEqual({ line: 1, column: 0 });
    expect(moved.toEditor(1, 0)).toEqual({ line: 1, column: 0 });
    expect(moved.toGenerated(1)).toEqual({ line: 1, column: 0 });
  });

  test("leaves an imported script, which has no first pause, as it is", () => {
    // `let a = f(1);`, with a mapping for the call.
    expect(new SourceMap("AAAA,QAAQ", "let a = f(1);").toEditor(0, 8)).toEqual({ line: 1, column: 8 });
  });

  test("counts lines as the editor does, not at U+2028 and U+2029", () => {
    // What Bun 1.4.5 reported, which ends a line at each of those:
    //   0 debugger;
    //   1 const s = "a\u2028b";
    //   2 console.log("a\u2028b");
    //   3 console.log("a\u2028b".length);
    //   4 console.log(3);
    const source = 'const s = "a\u2028b"; console.log(s);\nconsole.log(s.length);\n/* \u2029 */ console.log(3);';
    const separated = new SourceMap(
      "AAAA;AAAS,MAAM,IAAI;AACf,QAAQ,IADO,UACF;AACjB,QAAQ,IAFW,WAEL,MAAM;AAEhB,QAAQ,IAAI,CAAC",
      withFirstPause(source),
    );
    const lines = source.split("\n");
    expect(separated.toEditor(1, 0)).toEqual({ line: 1, column: 0 });
    expect(separated.toEditor(2, 0)).toEqual({ line: 1, column: lines[0].indexOf("console") });
    expect(separated.toEditor(3, 0)).toEqual({ line: 2, column: 0 });
    expect(separated.toEditor(4, 0)).toEqual({ line: 3, column: lines[2].indexOf("console") });
    expect([1, 2, 3, 4].map((line) => separated.toGenerated(line)?.line)).toEqual([1, 3, 4, undefined]);
  });

  test("finds the place of code after U+2028 in the editor's line", () => {
    const toEditor = bunToEditor("a\u2028bc\u2029d\r\ne\n\u2028f");
    expect([[1, 0], [2, 1], [3, 0], [4, 0], [5, 0], [6, 0], [7, 2]].map(([line, column]) => toEditor({ line, column })))
      .toEqual([
        { line: 1, column: 0 },
        { line: 1, column: 3 },
        { line: 1, column: 5 },
        { line: 2, column: 0 },
        { line: 3, column: 0 },
        { line: 3, column: 1 },
        // Past the end, where the kernel adds lines.
        { line: 4, column: 2 },
      ]);
  });

  test("decodes values of any size and sign, and drops what Bun repeats", () => {
    expect(decodeMappings("AAAA,gBAw+BC;AAAA;;CAx+BD")).toEqual([
      { generatedLine: 0, generatedColumn: 0, line: 0, column: 0 },
      { generatedLine: 0, generatedColumn: 16, line: 1000, column: 1 },
      { generatedLine: 3, generatedColumn: 1, line: 0, column: 0 },
    ]);
  });

  test("comes from the URL that Bun gives, if it is one", () => {
    const encode = (value: object) =>
      `data:application/json;base64,${btoa(String.fromCharCode(...new TextEncoder().encode(JSON.stringify(value))))}`;
    const read = SourceMap.fromUrl(encode({ version: 3, sourcesContent: [contents], mappings }));
    expect(read?.toGenerated(10)).toEqual({ line: 6, column: 0 });
    for (const url of [undefined, "", "script.js.map", "data:application/json;base64,e30=", "data:application/json;base64,?"]) {
      expect(SourceMap.fromUrl(url)).toBeNull();
    }
  });
});
