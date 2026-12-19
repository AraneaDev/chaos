import { expect, test } from "vitest";
import { ask, countdown } from "../src/countdown";

test("countdown", () => {
  expect(countdown(3)).toBe(0);
});

test("ask", () => {
  expect(ask(() => 7)).toBe(7);
});
