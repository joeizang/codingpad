/** The name or member chain to evaluate when the pointer rests on C# source. */
export type HoverExpression = { text: string; start: number };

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

/** False inside comments and string or char literals. Interpolation holes are code. */
function isCode(source: string, offset: number): boolean {
  type Literal = { quotes: number; verbatim: boolean; dollars: number };
  // Each open literal, with the brace depth of the code around and inside it.
  const stack: { literal?: Literal; braces: number }[] = [{ braces: 0 }];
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
      if (offset < next) return false;
    } else if (rest("//") || rest("/*")) {
      const end = source.indexOf(rest("//") ? "\n" : "*/", index + 2);
      next = end < 0 ? source.length : end + (rest("//") ? 0 : 2);
      if (offset < next) return false;
    } else if (rest("'")) {
      while (next < source.length && source[next] !== "'" && source[next] !== "\n") {
        next += source[next] === "\\" ? 2 : 1;
      }
      next += 1;
      if (offset < next) return false;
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
        if (offset < next) return false;
      } else if (rest("{")) {
        top.braces += 1;
      } else if (rest("}")) {
        if (top.braces > 0) top.braces -= 1;
        else if (stack.length > 1) {
          stack.pop();
          next = index + Math.max(1, stack[stack.length - 1].literal?.dollars ?? 1);
        }
      }
    }
    index = next;
  }
  return true;
}

function identifierStart(source: string, end: number): number {
  let start = end;
  while (start > 0 && IDENTIFIER.test(source[start - 1])) start -= 1;
  return start;
}

function skipSpaceBack(source: string, end: number): number {
  while (end > 0 && /\s/.test(source[end - 1])) end -= 1;
  return end;
}

/**
 * The identifier at `offset`, with the members leading to it (`a.b.c` for `c`).
 * Null for keywords, calls, type arguments, literals and comments, and for a
 * member of something that would have to be run to evaluate (`f().x`).
 */
export function debugExpressionAt(source: string, offset: number): HoverExpression | null {
  if (!IDENTIFIER.test(source[offset] ?? "") || !isCode(source, offset)) return null;
  let start = identifierStart(source, offset);
  let end = offset;
  while (end < source.length && IDENTIFIER.test(source[end])) end += 1;
  const word = source.slice(start, end);
  if (/^\p{N}/u.test(word) || KEYWORDS.has(word) && word !== "this") return null;
  if (source[end] === "<" || /^\s*\(/.test(source.slice(end, end + 100))) return null;

  const parts = [word];
  for (;;) {
    let before = skipSpaceBack(source, start);
    // `..` is a range, not a member access.
    if (source[before - 1] !== "." || source[before - 2] === ".") break;
    before -= 1;
    const conditional = source[before - 1] === "?";
    if (conditional) before -= 1;
    before = skipSpaceBack(source, before);
    start = identifierStart(source, before);
    const owner = source.slice(start, before);
    if (!owner || /^\p{N}/u.test(owner)) return null;
    parts.unshift(owner + (conditional ? "?" : ""));
  }
  return { text: parts.join("."), start };
}
