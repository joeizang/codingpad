export const MAX_TEXT = 10_000;

export function dumpString(text: string, limit = MAX_TEXT) {
  const v = text.slice(0, limit);
  return { kind: "string" as const, v, truncated: v.length < text.length, total: text.length };
}
