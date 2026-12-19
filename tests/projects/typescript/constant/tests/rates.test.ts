import { expect, test } from "vitest";

test("loads the rates when it needs them", async () => {
  const { RATE } = await import("../src/rates");
  expect(RATE).toBeGreaterThan(0);
});
