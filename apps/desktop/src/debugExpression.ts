/** The name under the pointer on C# source. */
export type HoverExpression = {
  text: string;
  start: number;
  /** It names a member of something (`a.b`), so no local of that name is it. */
  member: boolean;
};

const IDENTIFIER = /[\p{L}\p{N}\p{M}\p{Pc}@]/u;
// Reserved words only: `when`, `value` and the like can name a variable.
const KEYWORDS = new Set(
  ("abstract as base bool break byte case catch char checked class const continue decimal default " +
    "delegate do double else enum event explicit extern false finally fixed float for foreach goto " +
    "if implicit in int interface internal is lock long namespace new null object operator out " +
    "override params private protected public readonly ref return sbyte sealed short sizeof " +
    "stackalloc static string struct switch throw true try typeof uint ulong unchecked unsafe " +
    "ushort using virtual void volatile while").split(" "),
);

/**
 * `source` before `offset` with comments, literals and the braces of
 * interpolation holes blanked, or null when `offset` is in a comment or literal.
 */
function codeBefore(source: string, offset: number): string | null {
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

function identifierStart(source: string, end: number): number {
  let start = end;
  while (start > 0 && IDENTIFIER.test(source[start - 1])) start -= 1;
  return start;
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

/** Whether the name between `before` and `after` belongs to a member, not a local. */
function isMember(before: string, after: string): boolean {
  const code = before.trimEnd();
  // `a.b`, `a?.b`, `p->b` and `global::b`, but not the range `a..b`.
  if (/(^|[^.])\.$|->$|::$/.test(code)) return true;
  // A named argument or a property pattern.
  if (/^\s*:(?!:)/.test(after)) return /[({,]$/.test(code);
  if (!/^\s*=(?![=>])/.test(after) || !/[{,]$/.test(code)) return false;
  const brace = openBrace(code);
  return brace >= 0 && INITIALIZER.test(code.slice(0, brace));
}

/**
 * The name at `offset`. Null for keywords, calls, type arguments, literals and
 * comments.
 */
export function debugExpressionAt(source: string, offset: number): HoverExpression | null {
  if (!IDENTIFIER.test(source[offset] ?? "")) return null;
  const code = codeBefore(source, offset);
  if (code === null) return null;
  const start = identifierStart(source, offset);
  let end = offset;
  while (end < source.length && IDENTIFIER.test(source[end])) end += 1;
  const word = source.slice(start, end);
  if (/^\p{N}/u.test(word) || (KEYWORDS.has(word) && word !== "this")) return null;
  if (source[end] === "<" || /^\s*\(/.test(source.slice(end, end + 100))) return null;
  const member = isMember(code.slice(0, start), source.slice(end, end + 100));
  return { text: word, start, member };
}
