import { expect, test } from "vitest";
import { isFree, total } from "../src/price";

test("total", () => {
  expect(total(0, 0)).toBe(0);
});

test("is free", () => {
  expect(isFree(0)).toBe(true);
});
