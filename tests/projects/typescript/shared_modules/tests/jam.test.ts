import { expect, test } from "vitest";
import { remember } from "../src/store";

test("makes once", () => {
  expect(remember("jam", () => 4)).toBe(5);
  expect(remember("jam", () => 9)).toBe(5);
});
