import { expect, test } from "vitest";
import { count } from "../src/pages";

test("finds the pages", () => {
  expect(count).toBe(2);
});
