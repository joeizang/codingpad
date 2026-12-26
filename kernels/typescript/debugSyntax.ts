// What the bridge has to know about the syntax of a script, read from the
// JavaScript that Bun printed for it and that its pauses are in. Nothing here
// depends on Bun, so the desktop's tests can import it.

/** A function, from its parameters to the end of its body. */
export type FunctionCode = { start: number; end: number; async: boolean };

/** What the bridge asks about the statement that a pause is at. */
export type Statement = {
  /** Whether it can wait for something, which leaves its function for a while. */
  awaits: boolean;
  /** Whether it can give a value to whatever reads from its generator. */
  yields: boolean;
  /** Whether it can return what it calls, without coming back to its function in between. */
  tailCalls: boolean;
};

type Open = {
  text: "(" | "[" | "{" | "${" | "=>";
  start: number;
  /** Of a parenthesis: whether it belongs to a statement such as `if`, not to a call or a function. */
  control: boolean;
  body?: FunctionCode;
  /** Of an arrow function's expression: the conditions in it whose `:` is yet to come. */
  conditions: number;
};

const WORD = /[\p{ID_Continue}$\u200C\u200D]+/uy;
const NUMBER = /\d(?:[eE][+-]|[\w.])*/y;
/** A regular expression can follow these, though it can't follow another word. */
const OPERATORS = new Set([
  "await", "case", "delete", "do", "else", "in", "instanceof", "new", "return", "throw", "typeof", "void", "yield",
]);
/** What has parentheses before a block that isn't a function's body. `await` is that of `for await`. */
const CONTROLS = new Set(["await", "catch", "for", "if", "switch", "while", "with"]);
const HEAD = /(?:[\p{ID_Continue}$]+: )?(?:for await|if|for|while|do|switch|try|else|catch|finally)\b/uy;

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

export class Syntax {
  /**
   * The script with a space for each character of its comments, strings, regular
   * expressions and templates, though not of the code within a template.
   */
  readonly code: string;
  /** In the order of their bodies, so a function comes after the one around it. */
  readonly #functions: FunctionCode[] = [];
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
    return { awaits: has("await"), yields: has("yield"), tailCalls: tailCalls(code) };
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

    const keep = (length: number, isValue: boolean) => {
      last = script.slice(index, index + length);
      value = isValue;
      code += last;
      index += length;
    };
    const blank = (end: number) => {
      code += script.slice(index, end).replace(/[^\n]/g, " ");
      index = end;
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
        open.push({ text: "${", start: index, control: false, conditions: 0 });
        keep(1, false);
      } else {
        blank(Math.min(end + 1, script.length));
        value = true;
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
        open.push({ text: "=>", start: index, control: false, body: startBody(), conditions: 0 });
        last = "";
        continue;
      }
      if (character === '"' || character === "'") {
        blank(endOf(character));
        last = "";
        value = true;
        continue;
      }
      if (character === "`") {
        blank(index + 1);
        last = "";
        template();
        continue;
      }
      if (character === "/" && !value) {
        // What follows, such as its flags, isn't told apart from a word.
        blank(endOf("/"));
        last = "";
        value = true;
        continue;
      }
      NUMBER.lastIndex = WORD.lastIndex = index;
      const word = NUMBER.exec(script) ?? WORD.exec(script);
      if (word) {
        const property = last === "." && !script.startsWith("...", index - 3);
        keep(word[0].length, property || !OPERATORS.has(word[0]));
        continue;
      }
      if (character === "(" || character === "[") {
        // A method can have such a name too, which Bun prints without a space.
        const control = CONTROLS.has(last) && script[index - 1] === " ";
        open.push({ text: character, start: index, control, conditions: 0 });
        keep(1, false);
        continue;
      }
      if (character === "{") {
        const body = last === "=>" || last === ")" && !closed?.control ? startBody() : undefined;
        open.push({ text: "{", start: index, control: false, body, conditions: 0 });
        keep(1, false);
        continue;
      }
      if (character === ")" || character === "]" || character === "}") {
        endExpressions();
        const opened = open.pop();
        if (opened?.text === "${") {
          keep(1, false);
          last = "";
          template();
          continue;
        }
        if (opened?.body) opened.body.end = index + 1;
        if (character === ")") closed = opened;
        // Bun starts a new line after a block, but not to divide an object.
        keep(1, character !== "}" || script[index + 1] !== "\n");
        continue;
      }
      const pair = script.slice(index, index + 2);
      if (character === "," || character === ";") endExpressions();
      else if (character === ":") endExpressions(false);
      const top = open.at(-1);
      if (top?.text === "=>" && character === ":") top.conditions--;
      if (pair === "=>" || pair === "??" || /^\?\.\D/.test(script.slice(index, index + 3))) keep(2, false);
      else if (pair === "++" || pair === "--") keep(2, value);
      else {
        if (top?.text === "=>" && character === "?") top.conditions++;
        keep(1, false);
      }
    }
    endExpressions();
    return code;
  }
}
