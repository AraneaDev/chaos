import { expect, test } from "vitest";
import { code, isDraft, ranked, ready, smallest } from "../src/scan";

test("ready", () => {
  expect(ready([true, false])).toBe(false);
  expect(ready([true])).toBe(true);
});

test("smallest", () => {
  expect(smallest([2])).toBe(2);
});

test("code", () => {
  expect(code("  abcd ")).toBe("ABC");
});

test("is draft", () => {
  expect(isDraft("draft 1")).toBe(true);
});

test("ranked", () => {
  expect(ranked([10, 9, 1])).toEqual([1, 9, 10]);
});
