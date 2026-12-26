import { expect, test } from "vitest";
import { inspectorUrl, withoutBanner } from "../../../kernels/typescript/debugBanner";

const URL = "ws://127.0.0.1:44061/0123456789abcdef";

test.each(["\n", "\r\n"])("finds the inspector's URL however its output is split, with %j", (lineEnd) => {
  const banner = [
    "--------------------- Bun Inspector ---------------------",
    "Listening:",
    `  ${URL}`,
    "Inspect in browser:",
    `  https://debug.bun.sh/#${URL.slice("ws://".length)}`,
    "--------------------- Bun Inspector ---------------------",
    "",
  ].join(lineEnd);
  const lineEnded = banner.indexOf(URL) + URL.length + lineEnd.length;
  for (let length = 0; length <= banner.length; length++) {
    // Never a part of it, such as `ws://127.0.0.1:44061/01`.
    expect(inspectorUrl(banner.slice(0, length)), String(length)).toBe(length < lineEnded ? null : URL);
  }
  expect(withoutBanner(`${banner}error: no such file\n`)).toBe("error: no such file\n");
});

test("takes no other URL for the inspector's", () => {
  expect(inspectorUrl(`see ${URL}\n${URL} there\nws://example.com/ab\n`)).toBeNull();
});
