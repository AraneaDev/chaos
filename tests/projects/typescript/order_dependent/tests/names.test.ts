import { expect, test } from "vitest";
import { add, has } from "../src/names";

test("adds", () => {
  expect(add("Ann")).toBe(1);
});

test("has what the test before this one added", () => {
  expect(has("Ann")).toBe(true);
});
