import { expect, test } from "vitest";
import { withTax } from "../src/invoice";

test("with tax", () => {
  expect(withTax(50)).toBe(60);
});
