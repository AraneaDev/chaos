import { expect, test } from "vitest";
import { isLarge, total } from "../src/price";

test("total", () => {
  expect(total(1, 2)).toBe(3);
});

test("is large", () => {
  expect(isLarge(500)).toBe(true);
});
