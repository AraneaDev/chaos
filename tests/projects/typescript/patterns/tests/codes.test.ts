import { expect, test } from "vitest";
import { isVisible, isZip, words } from "../src/codes";

test("zip", () => {
  expect(isZip("1234 AB")).toBe(true);
  expect(isZip("12345 AB")).toBe(false);
});

test("visible", () => {
  expect(isVisible("a.txt")).toBe(true);
  expect(isVisible(".env")).toBe(false);
});

test("words", () => {
  expect(words("ab cd")).toEqual(["ab", "cd"]);
});
