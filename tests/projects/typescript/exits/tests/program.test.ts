import { expect, test } from "vitest";
import { leave } from "../src/program";

test("stays without a problem", () => {
  expect(leave(0)).toBe(0);
});
