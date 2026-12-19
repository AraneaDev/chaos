import { expect, test, vi } from "vitest";
import { pay } from "../src/checkout";

vi.mock("../src/gateway", () => ({
  charge: vi.fn((cents: number) => ({ ok: cents < 5000, id: `receipt ${cents}` })),
}));

test("pays", () => {
  expect(pay(2)).toBe("receipt 200");
});

test("is refused", () => {
  expect(pay(60)).toBe("refused");
});
