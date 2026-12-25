/** The name under the pointer in a script. */
export type HoverExpression = {
  text: string;
  start: number;
  /** It names a member of something (`a.b`), so no local of that name is it. */
  member: boolean;
};

type Syntax = {
  /** A character of a name. */
  identifier: RegExp;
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

const SYNTAX: Record<string, Syntax | undefined> = {
  csharp: {
    identifier: /[\p{L}\p{N}\p{M}\p{Pc}@]/u,
    keywords: CSHARP_KEYWORDS,
    typeArguments: true,
    codeBefore: csharpCodeBefore,
    isMember: isCsharpMember,
  },
  python: {
    identifier: /[\p{L}\p{N}\p{M}\p{Pc}]/u,
    keywords: PYTHON_KEYWORDS,
    typeArguments: false,
    codeBefore: pythonCodeBefore,
    isMember: isPythonMember,
  },
};

/**
 * The name at `offset`. Null for keywords, calls, type arguments, literals and
 * comments.
 */
export function debugExpressionAt(
  source: string,
  offset: number,
  language: string,
): HoverExpression | null {
  const syntax = SYNTAX[language];
  if (!syntax?.identifier.test(source[offset] ?? "")) return null;
  const code = syntax.codeBefore(source, offset);
  if (code === null) return null;
  let start = offset;
  while (start > 0 && syntax.identifier.test(source[start - 1])) start -= 1;
  let end = offset;
  while (end < source.length && syntax.identifier.test(source[end])) end += 1;
  const word = source.slice(start, end);
  if (/^\p{N}/u.test(word) || syntax.keywords.has(word)) return null;
  if (syntax.typeArguments && source[end] === "<") return null;
  if (/^\s*\(/.test(source.slice(end, end + 100))) return null;
  const member = syntax.isMember(code.slice(0, start), source.slice(end, end + 100));
  return { text: word, start, member };
}
