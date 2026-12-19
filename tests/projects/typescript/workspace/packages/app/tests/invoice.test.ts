import { expect, test } from "vitest";
import { invoice } from "../src/invoice";

test("invoice", () => {
  const { order } = globalThis as unknown as { order: [number, number] };
  expect(invoice(...order)).toBe(15);
});
