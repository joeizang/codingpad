// What the bridge has to know about the syntax of a script, read from the
// JavaScript that Bun printed for it and that its pauses are in. The desktop reads
// the script itself with it, for `code` alone: so telling a regular expression from
// a division can't rely on how Bun prints. Nothing here depends on Bun.

/** A function, from its parameters to the end of its body. */
export type FunctionCode = { start: number; end: number; async: boolean };

/** A name that the script declares at its top level. */
export type Declaration = { name: string; kind: "variable" | "function" | "class" };

/** What the bridge asks about the statement that a pause is at. */
export type Statement = {
  /** Whether it can wait for something, which leaves its function for a while. */
  awaits: boolean;
  /** Whether it can give a value to whatever reads from its generator. */
  yields: boolean;
  /** Whether it can return what it calls, without coming back to its function in between. */
  tailCalls: boolean;
  /** Whether it is a `throw`. */
  throws: boolean;
};

type Open = {
  text: "(" | "[" | "{" | "${" | "=>";
  start: number;
  /** Of a brace: whether it has statements, or else the members of a class or an object. */
  has?: "statements" | "members" | "properties";
  /** Of a parenthesis: the statement that it belongs to, such as `if`, unless it is a call's or a function's. */
  control?: string;
  /** The word before a brace, if it is one. */
  word?: string;
  body?: FunctionCode;
  /** Of an arrow function's expression: the conditions in it whose `:` is yet to come. */
  conditions: number;
};

const WORD = /[\p{ID_Continue}$\u200C\u200D]+/uy;
const NUMBER = /\d(?:[eE][+-]|[\w.])*/y;
/** A regular expression can follow these, though it can't follow another word. */
const OPERATORS = new Set([
  "await", "case", "default", "delete", "do", "else", "in", "instanceof", "new", "return", "throw", "typeof", "void", "yield",
]);
/** What has parentheses before a block that isn't a function's body. */
const CONTROLS = new Set(["catch", "for", "if", "switch", "while", "with"]);
/** Those whose parentheses a statement can follow. */
const BODIES = new Set(["for", "if", "while", "with"]);
/** What a name or a pattern follows. */
const DECLARATORS = new Set(["const", "export", "import", "let", "using", "var"]);
const HEAD = /(?:[\p{ID_Continue}$]+: )?(?:for await|if|for|while|do|switch|try|else|catch|finally)\b/uy;

/** Bun prints any other character than ASCII in a name as an escape. */
const NAME = /(?:[\p{ID_Continue}$\u200C\u200D]|\\u\{[\da-fA-F]+\})+/uy;
const DECLARATION = /(?<![\p{ID_Continue}$.#\\])(var|let|const|using|function\*?|class) +(?=[\p{ID_Start}$_[{\\])/gu;
/** What can come before a declaration on its line. */
const BEFORE_DECLARATION = /^(?:export (?:default )?)?(?:async |await )?$/;

/** The name at the start of some code. */
function nameAt(code: string, index = 0) {
  NAME.lastIndex = index;
  return NAME.exec(code)?.[0]
    .replace(/\\u\{(.*?)\}/g, (_, digits: string) => String.fromCodePoint(parseInt(digits, 16)));
}

/** Where the first of some characters is that no bracket encloses, or the end if there is none. */
function indexOutside(code: string, characters: string, index = 0) {
  for (let depth = 0; index < code.length; index++) {
    const character = code[index];
    if (depth === 0 && characters.includes(character)) return index;
    if ("([{".includes(character)) depth++;
    else if (")]}".includes(character) && --depth < 0) return index;
  }
  return code.length;
}

/** The names that a declaration's target binds, which is a name or a pattern. */
function boundNames(target: string): string[] {
  target = target.trim().replace(/^\.\.\./, "").trimStart();
  if (target[0] !== "{" && target[0] !== "[") {
    const name = nameAt(target);
    return name === undefined ? [] : [name];
  }
  const names: string[] = [];
  for (let start = 1; start < target.length;) {
    const end = indexOutside(target, ",", start);
    const part = target.slice(start, end);
    // `{ key: target }`, but not the default in `{ name = x ? y : z }`.
    const colon = target[0] === "{" ? indexOutside(part, ":=") : part.length;
    names.push(...boundNames(part[colon] === ":" ? part.slice(colon + 1) : part));
    if (target[end] !== ",") break;
    start = end + 1;
  }
  return names;
}

/** Whether a statement returns a call's result as it is. An arrow function's expression does so too. */
function tailCalls(code: string) {
  let value = /^(?:return\b|\(.*?=>)([^]*?);?$/.exec(code.trim())?.[1];
  if (value === undefined) return false;
  for (let inner = ""; inner !== value;) {
    inner = value;
    value = value.replace(/\([^()[\]{}]*\)|\[[^()[\]{}]*\]|\{[^()[\]{}]*\}/g, (text) => text[0] === "(" ? "\0" : "");
  }
  // What the operators around a call still have to do keeps the function going.
  return value.split(/ (?:\?\??|:|&&|\|\|) |, /).some((part) => /^[^\s\0][^\s]*\0$/.test(part.trim()));
}

/**
 * Whether an expression's value can be what a call in it gave, as in `a || f()`,
 * rather than something there was before, as in `f(a) && b.c`.
 */
export function returnsCall(expression: string): boolean {
  expression = expression.trim();
  // Without what is in brackets, though these stay.
  let depth = 0;
  const outside = Array.from(new Syntax(expression).code.split(""), (character) => {
    if (")]}".includes(character)) depth--;
    const shown = depth === 0 ? character : "\0";
    if ("([{".includes(character)) depth++;
    return shown;
  }).join("");
  // Bun puts spaces around operators. From the ones that apply last on:
  const comma = outside.lastIndexOf(", ");
  if (comma >= 0) return returnsCall(expression.slice(comma + 2));
  const assignment = /^[^\s]+ (?:\?\?|\|\||&&)?= /.exec(outside);
  if (assignment) return returnsCall(expression.slice(assignment[0].length));
  if (/^(?:async )?(?:\(\0*\)|[^\s(]+) =>|^(?:async )?function\b|^class\b/.test(outside)) return false;
  const condition = outside.indexOf(" ? ");
  if (condition >= 0) {
    let conditions = 0;
    for (const { 0: operator, index } of outside.slice(condition).matchAll(/ [?:] /g)) {
      conditions += operator === " ? " ? 1 : -1;
      if (conditions > 0) continue;
      const otherwise = condition + index;
      return returnsCall(expression.slice(condition + 3, otherwise)) || returnsCall(expression.slice(otherwise + 3));
    }
  }
  const either = /^(.*?) (?:\?\?|\|\|) /s.exec(outside)?.[1].length;
  if (either !== undefined) return returnsCall(expression.slice(0, either)) || returnsCall(expression.slice(either + 4));
  const both = outside.lastIndexOf(" && ");
  if (both >= 0) return returnsCall(expression.slice(both + 4));
  if (/^\(\0*\)$/.test(outside)) return returnsCall(expression.slice(1, -1));
  // A template calls the function before it, and is no more than a string without.
  return /\)$|^new [^\s(]+$/.test(outside) || expression.endsWith("`");
}

export class Syntax {
  /**
   * The script with a space for each character of its comments, strings, regular
   * expressions and templates, though not of the code within a template.
   */
  readonly code: string;
  /** In the order of their bodies, so a function comes after the one around it. */
  readonly #functions: FunctionCode[] = [];
  /** The blocks of each `try` that has a `catch`. */
  readonly #tries: { start: number; end: number }[] = [];
  /** The `static` blocks of classes, whose variables are their own. */
  readonly #statics: { start: number; end: number }[] = [];
  readonly #lineStarts = [0];

  constructor(script: string) {
    this.code = this.#read(script);
    for (let end = script.indexOf("\n"); end >= 0; end = script.indexOf("\n", end + 1)) {
      this.#lineStarts.push(end + 1);
    }
  }

  #offset(line: number, column: number) {
    return (this.#lineStarts[line] ?? this.code.length) + column;
  }

  /** The innermost function at a position. There is none at the top level. */
  functionAt(line: number, column: number): FunctionCode | undefined {
    const offset = this.#offset(line, column);
    return this.#functions.filter(({ start, end }) => start <= offset && offset < end).at(-1);
  }

  /** Whether the function at a position catches what is thrown there. */
  catches(line: number, column: number): boolean {
    const offset = this.#offset(line, column);
    const own = this.functionAt(line, column)?.start ?? 0;
    return this.#tries.some(({ start, end }) => own <= start && start <= offset && offset < end);
  }

  /** What the top level declares, in order, though not what it imports. */
  topLevel(): Declaration[] {
    const { code } = this;
    const found = new Map<string, Declaration["kind"]>();
    let depth = 0;
    let counted = 0;
    for (const { 0: text, 1: keyword, index } of code.matchAll(DECLARATION)) {
      for (; counted < index; counted++) {
        if ("([{".includes(code[counted])) depth++;
        else if (")]}".includes(code[counted])) depth--;
      }
      const inside = ({ start, end }: { start: number; end: number }) => start <= index && index < end;
      if (this.#functions.some(inside)) continue;
      const target = index + text.length;
      if (keyword === "var") {
        // It belongs to the module from inside any block but one.
        if (this.#statics.some(inside)) continue;
      } else if (depth > 0 || !BEFORE_DECLARATION.test(code.slice(code.lastIndexOf("\n", index) + 1, index))) {
        // Something in a block, or an expression such as `x = class A {}`.
        continue;
      }
      if (keyword === "class" || keyword.startsWith("function")) {
        const name = nameAt(code, target);
        // `export default class extends A {}` has none.
        if (name && name !== "extends") found.set(name, keyword === "class" ? "class" : "function");
        continue;
      }
      for (let start = target; start < code.length;) {
        const end = indexOutside(code, "=,;", start);
        for (const name of boundNames(code.slice(start, end))) found.set(name, "variable");
        const next = code[end] === "=" ? indexOutside(code, ",;", end) : end;
        if (code[next] !== ",") break;
        start = next + 1;
      }
    }
    return [...found].map(([name, kind]) => ({ name, kind }));
  }

  /** The statement at a position, or only the head of one with a block. Both count from 0. */
  statement(line: number, column: number): Statement {
    const lineStart = this.#offset(line, 0);
    const own = this.functionAt(line, column);
    // Each statement has a line of its own, but a function can share its line.
    const start = Math.max(own?.start ?? 0, lineStart + /^[\s}]*/.exec(this.code.slice(lineStart))![0].length);
    HEAD.lastIndex = start;
    const end = Math.min(own?.end ?? this.code.length, this.#end(start, HEAD.test(this.code)));
    let code = this.code.slice(start, end);
    for (const inner of this.#functions) {
      if (inner === own || inner.start < start || inner.end > end) continue;
      // Its parentheses stay, to tell a method's name.
      const blank = "()".padEnd(inner.end - inner.start);
      code = code.slice(0, inner.start - start) + blank + code.slice(inner.end - start);
    }
    // Bun puts a space after an operator, but none after the name of a property.
    const has = (word: string) => new RegExp(`(?<![\\p{ID_Continue}$#]|(?<!\\.\\.)\\.)${word}(?![\\p{ID_Continue}$:(])`, "u").test(code);
    return { awaits: has("await"), yields: has("yield"), tailCalls: tailCalls(code), throws: /^throw\b/.test(code) };
  }

  /** Where a statement ends, or the head of one: after its parentheses. */
  #end(start: number, head: boolean) {
    let depth = 0;
    for (let index = start; index < this.code.length; index++) {
      const character = this.code[index];
      if (/[([{]/.test(character)) {
        if (head && depth === 0 && character === "{") return index;
        depth++;
      } else if (/[)\]}]/.test(character)) {
        if (--depth < 0) return index;
        if (head && depth === 0) return index + 1;
      } else if (character === ";" && depth === 0) {
        return index + 1;
      }
    }
    return this.code.length;
  }

  #read(script: string) {
    let code = "";
    let index = 0;
    const open: Open[] = [];
    /** The last word or character of code, and whether it ends a value, which `/` then divides. */
    let last = "";
    let value = false;
    /** What the last closing parenthesis closed. */
    let closed: Open | undefined;
    /** Whether the last word names a property, as in `a.if`. */
    let property = false;
    /** Whether a statement can start here, and whether one started with the last word. */
    let starts = true;
    let started = false;
    /** How many brackets are open around each `class` whose body is yet to come, and around the last `case`. */
    const classes: number[] = [];
    let cased = -1;

    const keep = (length: number, isValue: boolean, endsStatement = false) => {
      last = script.slice(index, index + length);
      value = isValue;
      started = starts;
      starts = endsStatement;
      property = false;
      code += last;
      index += length;
    };
    const blank = (end: number) => {
      code += script.slice(index, end).replace(/[^\n]/g, " ");
      index = end;
    };
    /** Leave out a literal, or the end of a template. */
    const blankValue = (end: number) => {
      blank(end);
      last = "";
      value = true;
      starts = started = property = false;
    };
    const inStatements = () => {
      const top = open.at(-1);
      return !top || top.has === "statements";
    };
    /** What a brace that comes next has in it. */
    const contents = (): Open["has"] => {
      if (classes.at(-1) === open.length && (last === "class" || last === ">" || value && last !== "extends")) {
        classes.pop();
        return "members";
      }
      // After a value it is that of `interface A`, `try` or `switch (a)`, for example.
      const follows = value || last === ">" || last === ")" || last === "=>";
      return starts || follows && !DECLARATORS.has(last) ? "statements" : "properties";
    };
    /** The end of a string or a regular expression, which starts here. */
    const endOf = (quote: string) => {
      let set = false;
      for (let end = index + 1; end < script.length; end++) {
        const character = script[end];
        if (character === "\\") end++;
        else if (character === "\n") return end;
        else if (quote === "/" && character === "[") set = true;
        else if (quote === "/" && character === "]") set = false;
        else if (character === quote && !set) return end + 1;
      }
      return script.length;
    };
    /** Read a template's text from here to its end or to its next expression. */
    const template = () => {
      let end = index;
      while (end < script.length && script[end] !== "`" && !script.startsWith("${", end)) {
        end += script[end] === "\\" ? 2 : 1;
      }
      if (script[end] === "$") {
        blank(end + 1);
        open.push({ text: "${", start: index, conditions: 0 });
        keep(1, false);
      } else {
        blankValue(Math.min(end + 1, script.length));
      }
    };
    /** A function's body starts here, after its parameters. */
    const startBody = () => {
      const start = closed?.start ?? index;
      const body = { start, end: script.length, async: isAsync(start) };
      this.#functions.push(body);
      return body;
    };
    const isAsync = (parameters: number) =>
      /(?<![\p{ID_Continue}$.#])async\s*(function\b\s*)?\*?\s*([\p{ID_Continue}$#]+|\[[^\n]*\])?\s*$/u
        .test(code.slice(Math.max(0, code.lastIndexOf("\n", parameters) + 1), parameters));
    /** An arrow function's expression ends before anything that can't be in it. */
    const endExpressions = (withConditions = true) => {
      for (let top = open.at(-1); top?.text === "=>"; top = open.at(-1)) {
        if (top.conditions && !withConditions) break;
        top.body!.end = index;
        open.pop();
      }
    };

    while (index < script.length) {
      const character = script[index];
      if (/\s/.test(character)) {
        blank(index + 1);
        continue;
      }
      if (script.startsWith("//", index) || script.startsWith("/*", index)) {
        const line = script[index + 1] === "/";
        const end = script.indexOf(line ? "\n" : "*/", index + 2);
        blank(end < 0 ? script.length : line ? end : end + 2);
        continue;
      }
      if (last === "=>" && character !== "{") {
        open.push({ text: "=>", start: index, body: startBody(), conditions: 0 });
        last = "";
        continue;
      }
      if (character === '"' || character === "'") {
        blankValue(endOf(character));
        continue;
      }
      if (character === "`") {
        blank(index + 1);
        template();
        continue;
      }
      if (character === "/" && !value) {
        // What follows, such as its flags, isn't told apart from a word.
        blankValue(endOf("/"));
        continue;
      }
      NUMBER.lastIndex = WORD.lastIndex = index;
      const word = NUMBER.exec(script) ?? WORD.exec(script);
      if (word) {
        const [text] = word;
        const isProperty = last === "?." || last === "." && !script.startsWith("...", index - 3);
        const next = script.slice(index + text.length, index + text.length + 100);
        const top = open.at(-1);
        // `for await (` is a `for`, and not a call after `await`.
        const isFor = text === "await" && last === "for" && !property;
        // The operator of a `for`. Elsewhere `of` is a name.
        const isOf = text === "of" && !isProperty && top?.control === "for"
          && (last === "}" || value && !DECLARATORS.has(last));
        if (!isProperty && text === "class" && !/^\s*[(:,;=})]/.test(next)) classes.push(open.length);
        if (!isProperty && starts && (text === "case" || text === "default")) cased = open.length;
        const clause = !isProperty && (text === "else" || text === "do");
        keep(text.length, isProperty || !(isOf || OPERATORS.has(text)), clause);
        property = isProperty;
        if (isFor) last = "for";
        continue;
      }
      if (character === "(" || character === "[") {
        // A method can have such a name too, which Bun prints without a space.
        const named = CONTROLS.has(last) && !property;
        const control = named && (script[index - 1] === " " || inStatements()) ? last : undefined;
        open.push({ text: character, start: index, control, conditions: 0 });
        keep(1, false);
        continue;
      }
      if (character === "{") {
        const has = contents();
        const body = last === "=>" || last === ")" && !closed?.control && has !== "members" ? startBody() : undefined;
        open.push({ text: "{", start: index, word: last, body, has, conditions: 0 });
        keep(1, false, has === "statements");
        continue;
      }
      if (character === ")" || character === "]" || character === "}") {
        endExpressions();
        const opened = open.pop();
        while (classes.length && classes.at(-1)! > open.length) classes.pop();
        if (opened?.text === "${") {
          keep(1, false);
          template();
          continue;
        }
        if (opened?.body) opened.body.end = index + 1;
        const block = { start: opened?.start ?? 0, end: index + 1 };
        if (opened?.word === "static") this.#statics.push(block);
        else if (opened?.word === "try" && /^\s*catch\b/.test(script.slice(index + 1, index + 100))) this.#tries.push(block);
        if (character === ")") closed = opened;
        // Nobody divides a class or a function. An object is divided on its own line.
        const ends = character === "}"
          ? opened?.has !== "properties" || /^[^\S\n]*\n/.test(script.slice(index + 1, index + 100))
          : BODIES.has(opened?.control ?? "");
        keep(1, !ends, ends);
        continue;
      }
      const pair = script.slice(index, index + 2);
      if (character === "," || character === ";") endExpressions();
      else if (character === ":") endExpressions(false);
      const top = open.at(-1);
      if (top?.text === "=>" && character === ":") top.conditions--;
      // After a `case` or a label.
      const labels = character === ":" && (cased === open.length || started && inStatements());
      if (labels) cased = -1;
      if (pair === "=>" || pair === "??" || /^\?\.\D/.test(script.slice(index, index + 3))) keep(2, false);
      else if (pair === "++" || pair === "--") keep(2, value);
      else {
        if (top?.text === "=>" && character === "?") top.conditions++;
        // The desktop also reads TypeScript, where `!` can follow a value.
        keep(1, character === "!" && value && script[index + 1] !== "=", labels || character === ";" && inStatements());
      }
    }
    endExpressions();
    return code;
  }
}
