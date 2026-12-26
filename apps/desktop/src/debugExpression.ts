/** A language whose scripts can be debugged. */
export type DebugLanguage = InspectableLanguage | "typescript";

/** A language whose values can also be read at a pause. */
export type InspectableLanguage = "csharp" | "rust" | "python";

/** The name under the pointer in a script. */
export type HoverExpression = {
  text: string;
  start: number;
  /** It names a member of something (`a.b`), so no local of that name is it. */
  member: boolean;
};

/** A character of a name. */
const IDENTIFIER = /[\p{L}\p{N}\p{M}\p{Pc}]/u;
const CSHARP_IDENTIFIER = /[\p{L}\p{N}\p{M}\p{Pc}@]/u;

/** How to read a language. Rust has its own reader, for raw identifiers and macros. */
type Syntax = {
  /** Reserved words that can't name a variable. */
  keywords: Set<string>;
  /** Whether `name<` begins type arguments. */
  typeArguments: boolean;
  /**
   * `source` before `offset` with comments and literals blanked, or null when
   * `offset` is in a comment or literal.
   */
  codeBefore: (source: string, offset: number) => string | null;
  /** Whether the name between `before` and `after` belongs to a member, not a local. */
  isMember: (before: string, after: string) => boolean;
};

// `when`, `value` and the like can name a variable.
const CSHARP_KEYWORDS = new Set(
  ("abstract as base bool break byte case catch char checked class const continue decimal default " +
    "delegate do double else enum event explicit extern false finally fixed float for foreach goto " +
    "if implicit in int interface internal is lock long namespace new null object operator out " +
    "override params private protected public readonly ref return sbyte sealed short sizeof " +
    "stackalloc static string struct switch throw true try typeof uint ulong unchecked unsafe " +
    "ushort using virtual void volatile while").split(" "),
);
// Without `self`, which has a value.
const RUST_KEYWORDS = new Set(
  ("Self _ abstract as async await become box break const continue crate do dyn else enum extern " +
    "false final fn for gen if impl in let loop macro match mod move mut override priv pub ref " +
    "return static struct super trait true try type typeof unsafe unsized use virtual where while " +
    "yield").split(" "),
);

/** Also blanks the braces of interpolation holes. */
function csharpCodeBefore(source: string, offset: number): string | null {
  type Literal = { quotes: number; verbatim: boolean; dollars: number };
  // Each open literal, with the brace depth of the code around and inside it.
  const stack: { literal?: Literal; braces: number }[] = [{ braces: 0 }];
  const code = source.slice(0, offset).split("");
  const blank = (from: number, to: number) => {
    for (let at = from; at < Math.min(to, offset); at += 1) code[at] = " ";
  };
  let index = 0;
  while (index <= offset && index < source.length) {
    const top = stack[stack.length - 1];
    const rest = (text: string) => source.startsWith(text, index);
    let next = index + 1;
    const literal = top.literal;
    if (literal) {
      const braces = "{".repeat(Math.max(1, literal.dollars));
      if (literal.quotes >= 3) {
        if (rest('"'.repeat(literal.quotes))) {
          stack.pop();
          next = index + literal.quotes;
        }
      } else if (literal.verbatim && rest('""')) {
        next = index + 2;
      } else if (!literal.verbatim && rest("\\")) {
        next = index + 2;
      } else if (rest('"') || (!literal.verbatim && rest("\n"))) {
        stack.pop();
      }
      if (stack[stack.length - 1] === top && literal.dollars > 0) {
        if (literal.quotes < 3 && (rest("{{") || rest("}}"))) {
          next = index + 2;
        } else if (rest(braces)) {
          stack.push({ braces: 0 });
          next = index + braces.length;
        }
      }
      if (offset < next) return null;
      blank(index, next);
    } else if (rest("//") || rest("/*")) {
      const end = source.indexOf(rest("//") ? "\n" : "*/", index + 2);
      next = end < 0 ? source.length : end + (rest("//") ? 0 : 2);
      if (offset < next) return null;
      blank(index, next);
    } else if (rest("'")) {
      while (next < source.length && source[next] !== "'" && source[next] !== "\n") {
        next += source[next] === "\\" ? 2 : 1;
      }
      next += 1;
      if (offset < next) return null;
      blank(index, next);
    } else {
      const opening = /(\$+@?|@\$*)?("{3,}|")/y;
      opening.lastIndex = index;
      const match = opening.exec(source);
      if (match) {
        const prefix = match[1] ?? "";
        const verbatim = prefix.includes("@");
        const quotes = verbatim ? 1 : match[2].length;
        next = index + prefix.length + quotes;
        stack.push({
          literal: { quotes, verbatim, dollars: prefix.split("$").length - 1 },
          braces: 0,
        });
        if (offset < next) return null;
        blank(index, next);
      } else if (rest("{")) {
        top.braces += 1;
      } else if (rest("}")) {
        if (top.braces > 0) top.braces -= 1;
        else if (stack.length > 1) {
          stack.pop();
          next = index + Math.max(1, stack[stack.length - 1].literal?.dollars ?? 1);
          blank(index, next);
        }
      }
    }
    index = next;
  }
  return code.join("");
}

const RUST_TOKENS = {
  lineComment: /\/\/[^\n]*/uy,
  rawString: /[bc]?r(#*)"/uy,
  string: /[bc]?"[^"\\]*(?:\\.[^"\\]*)*(?:"|$)/suy,
  char: /b?'(?:\\(?:u\{[^}'\n]*\}|x[^'\n]{2}|.)|[^\\'\n])'/uy,
  // `'a`, which nothing closes.
  lifetime: /'(?:r#)?[\p{L}_][\p{L}\p{N}\p{M}_]*/uy,
  word: /[\p{L}\p{N}\p{M}\p{Pc}]+/uy,
};

/** Where the Rust block comment at `start` ends. They nest. */
function rustCommentEnd(source: string, start: number): number {
  const edge = /\/\*|\*\//g;
  edge.lastIndex = start;
  let depth = 0;
  for (let match = edge.exec(source); match; match = edge.exec(source)) {
    depth += match[0] === "/*" ? 1 : -1;
    if (depth === 0) return edge.lastIndex;
  }
  return source.length;
}

/**
 * Rust `source` before `offset` with comments, literals and lifetimes blanked,
 * or null when `offset` is in one.
 */
function rustCodeBefore(source: string, offset: number): string | null {
  let code = "";
  let index = 0;
  while (index <= offset && index < source.length) {
    const match = (token: keyof typeof RUST_TOKENS) => {
      const pattern = RUST_TOKENS[token];
      pattern.lastIndex = index;
      return pattern.exec(source);
    };
    let next: number | undefined;
    const raw = match("rawString");
    if (raw) {
      const close = `"${raw[1]}`;
      const end = source.indexOf(close, index + raw[0].length);
      next = end < 0 ? source.length : end + close.length;
    } else if (source.startsWith("/*", index)) {
      next = rustCommentEnd(source, index);
    } else {
      const token = match("lineComment") ?? match("string") ?? match("char") ?? match("lifetime");
      if (token) next = index + token[0].length;
    }
    if (next !== undefined) {
      if (offset < next) return null;
      code += " ".repeat(next - index);
    } else {
      // A whole word at a time, so that the end of one can't start a literal.
      const text = match("word")?.[0] ?? source[index];
      code += text;
      next = index + text.length;
    }
    index = next;
  }
  return code.slice(0, offset);
}

/** The `{` still open at the end of `code`, or -1. */
function openBrace(code: string): number {
  let depth = 0;
  for (let index = code.length - 1; index >= 0; index -= 1) {
    if (code[index] === "}") depth += 1;
    else if (code[index] === "{" && depth-- === 0) return index;
  }
  return -1;
}

/** `new T {`, `new T(…) {`, `new {` and `with {`: what follows sets members. */
const INITIALIZER = /(\bnew\b\s*[\p{L}\p{N}_.<>[\], ?]*(\([^;{}()]*\))?|\bwith)\s*$/u;

function isCsharpMember(before: string, after: string): boolean {
  const code = before.trimEnd();
  // `a.b`, `a?.b`, `p->b` and `global::b`, but not the range `a..b`.
  if (/(^|[^.])\.$|->$|::$/.test(code)) return true;
  // A named argument or a property pattern.
  if (/^\s*:(?!:)/.test(after)) return /[({,]$/.test(code);
  if (!/^\s*=(?![=>])/.test(after) || !/[{,]$/.test(code)) return false;
  const brace = openBrace(code);
  return brace >= 0 && INITIALIZER.test(code.slice(0, brace));
}

const PYTHON_KEYWORDS = new Set(
  ("False None True and as assert async await break class continue def del elif else except " +
    "finally for from global if import in is lambda nonlocal not or pass raise return try while " +
    "with yield").split(" "),
);

/** Keeps the braces around an f-string's expressions, which separate them from the code outside. */
function pythonCodeBefore(source: string, offset: number): string | null {
  type Context =
    | { kind: "code"; brackets: number }
    | { kind: "string"; quote: string; raw: boolean; format: boolean }
    /** What follows the `:` in `{value:>{width}}`. */
    | { kind: "spec" };
  const stack: Context[] = [{ kind: "code", brackets: 0 }];
  const code = source.slice(0, offset).split("");
  let index = 0;
  while (index <= offset && index < source.length) {
    const top = stack[stack.length - 1];
    const rest = (text: string) => source.startsWith(text, index);
    let next = index + 1;
    let literal = top.kind !== "code";
    if (top.kind === "string") {
      if (rest(top.quote)) {
        stack.pop();
        next = index + top.quote.length;
      } else if (rest("\n") && top.quote.length === 1) {
        stack.pop();
      } else if (rest("\\")) {
        const name = top.format && !top.raw ? /\\N\{[^{}\n]*\}/y : undefined;
        if (name) name.lastIndex = index;
        const named = name?.exec(source);
        // A backslash doesn't escape the brace of an f-string's expression.
        if (named) next = index + named[0].length;
        else if (rest("\\\r\n")) next = index + 3;
        else if (!top.format || !/[{}]/.test(source[next] ?? "")) next = index + 2;
      } else if (top.format && (rest("{{") || rest("}}"))) {
        next = index + 2;
      } else if (top.format && rest("{")) {
        stack.push({ kind: "code", brackets: 0 });
        literal = false;
      }
    } else if (top.kind === "spec") {
      if (rest("{")) stack.push({ kind: "code", brackets: 0 });
      else if (rest("}")) stack.splice(-2);
      literal = !rest("{") && !rest("}");
    } else if (rest("#")) {
      const end = source.indexOf("\n", index);
      next = end < 0 ? source.length : end;
      literal = true;
    } else {
      // Letters are a prefix only as a whole word: `if"a"` holds no f-string.
      const opening = /(?:(?<![\p{L}\p{N}\p{M}\p{Pc}])([bfrtu]{1,2}))?("""|'''|"|')/iuy;
      opening.lastIndex = index;
      const match = opening.exec(source);
      const inString = stack.length > 1;
      if (match) {
        const prefix = (match[1] ?? "").toLowerCase();
        stack.push({
          kind: "string",
          quote: match[2],
          raw: prefix.includes("r"),
          format: /[ft]/.test(prefix),
        });
        next = index + match[0].length;
        literal = true;
      } else if (/[([{]/.test(source[index])) {
        top.brackets += 1;
      } else if (/[)\]}]/.test(source[index])) {
        if (top.brackets > 0) top.brackets -= 1;
        else if (inString && rest("}")) stack.pop();
      } else if (inString && top.brackets === 0 && rest(":")) {
        stack.push({ kind: "spec" });
      } else if (inString && top.brackets === 0 && /^![rsa]\s*[:}]/.test(source.slice(index, index + 20))) {
        next = index + 2;
        literal = true;
      }
    }
    if (literal) {
      if (offset < next) return null;
      for (let at = index; at < Math.min(next, offset); at += 1) code[at] = " ";
    }
    index = next;
  }
  return code.join("");
}

function isPythonMember(before: string, after: string): boolean {
  const code = before.replace(/[\s\\]+$/, "");
  if (code.endsWith(".")) return true;
  // A keyword argument, but not `a, b = 1, 2` or an f-string's `{name=}`.
  if (!/^\s*=(?!=)/.test(after) || !/[(,]$/.test(code)) return false;
  let depth = 0;
  for (let index = code.length - 1; index >= 0; index -= 1) {
    if (/[)\]}]/.test(code[index])) depth += 1;
    else if (/[([{]/.test(code[index]) && depth-- === 0) return code[index] === "(";
  }
  return false;
}

const SYNTAX: Record<Exclude<InspectableLanguage, "rust">, Syntax> = {
  csharp: {
    keywords: CSHARP_KEYWORDS,
    typeArguments: true,
    codeBefore: csharpCodeBefore,
    isMember: isCsharpMember,
  },
  python: {
    keywords: PYTHON_KEYWORDS,
    typeArguments: false,
    codeBefore: pythonCodeBefore,
    isMember: isPythonMember,
  },
};
/** The bracket still open at the end of Rust `code`. */
function openRustBracket(code: string): string | undefined {
  let depth = 0;
  for (let index = code.length - 1; index >= 0; index -= 1) {
    if (")]}".includes(code[index])) depth += 1;
    else if ("([{".includes(code[index]) && depth-- === 0) return code[index];
  }
  return undefined;
}

/** `|a: i32,`: the parameters of a closure, still open. */
const CLOSURE_PARAMETERS = /(?:^|[=(,{;:[]|=>|\b(?:move|return))\s*\|[^|{};]*,$/u;

/** `isMember` for Rust. */
function isRustMember(before: string, after: string): boolean {
  const code = before.trimEnd();
  // `a.b` and `a::b`, but not the range `a..b`.
  if (/(^|[^.])\.$|::$/.test(code)) return true;
  // A field of `Point { x: 1 }`, but not the parameter of `fn f(x: i32)`.
  return /^\s*:(?!:)/.test(after) && /[{,]$/.test(code) &&
    openRustBracket(code) === "{" && !CLOSURE_PARAMETERS.test(code);
}

function rustExpressionAt(source: string, offset: number, start: number, end: number): HoverExpression | null {
  // `r#type` names a variable called `type`.
  if (source.slice(start, end) === "r" && source[end] === "#") {
    end += 1;
    start = end;
    while (IDENTIFIER.test(source[end] ?? "")) end += 1;
  }
  const raw = /(?:^|[^\p{L}\p{N}\p{M}\p{Pc}])r#$/u.test(source.slice(Math.max(0, start - 3), start));
  const word = source.slice(start, end);
  if (raw) start -= 2;
  const code = rustCodeBefore(source, offset);
  if (code === null) return null;
  if (!word || /^\p{N}/u.test(word) || (RUST_KEYWORDS.has(word) && !raw)) return null;
  const after = source.slice(end, end + 100);
  // Type arguments, calls, macros, and the `a` of the path `a::b`.
  if (/^<|^\s*(?:\(|::)|^!\s*[([{]/.test(after)) return null;
  return { text: source.slice(start, end), start, member: isRustMember(code.slice(0, start), after) };
}

/**
 * The name at `offset`. Null for keywords, calls, type arguments, literals and
 * comments.
 */
export function debugExpressionAt(
  source: string,
  offset: number,
  language: InspectableLanguage = "csharp",
): HoverExpression | null {
  const identifier = language === "csharp" ? CSHARP_IDENTIFIER : IDENTIFIER;
  if (!identifier.test(source[offset] ?? "")) return null;
  let start = offset;
  while (start > 0 && identifier.test(source[start - 1])) start -= 1;
  let end = offset;
  while (end < source.length && identifier.test(source[end])) end += 1;
  if (language === "rust") return rustExpressionAt(source, offset, start, end);
  const syntax = SYNTAX[language];
  const code = syntax.codeBefore(source, offset);
  if (code === null) return null;
  const word = source.slice(start, end);
  if (/^\p{N}/u.test(word) || syntax.keywords.has(word)) return null;
  if (syntax.typeArguments && source[end] === "<") return null;
  if (/^\s*\(/.test(source.slice(end, end + 100))) return null;
  const member = syntax.isMember(code.slice(0, start), source.slice(end, end + 100));
  return { text: word, start, member };
}
