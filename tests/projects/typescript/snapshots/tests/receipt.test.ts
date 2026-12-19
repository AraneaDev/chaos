import { describe, expect, test } from "vitest";
import { entry, euro, receipt } from "../src/receipt";

describe.each([
  [100, "💶 1.00"],
  [250, "💶 2.50"],
])("%i cents", (cents, text) => {
  test("in euros", () => {
    expect(euro(cents)).toBe(text);
  });
});

test("receipt", () => {
  expect(receipt([["tea", 250], ["jam", 300]])).toMatchSnapshot();
});

test("entry", () => {
  expect(entry("tea")).toMatchInlineSnapshot(
    { at: expect.any(Number) },
    `
    {
      "at": Any<Number>,
      "name": "tea",
    }
  `,
  );
});
