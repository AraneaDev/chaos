import { expect, test } from "vitest";
import { next, remember } from "../src/store";

test("makes", () => {
  expect(remember("tea", () => 1)).toBe(2);
});

test("next", () => {
  expect(next()).toBeGreaterThan(0);
});
