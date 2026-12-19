import { expect, test } from "vitest";
import { allowed, city, firstFree, flags, price } from "../src/orders";

test("first free", () => {
  expect(firstFree([true, false, false])).toBe(1);
  expect(firstFree([true])).toBe(-1);
});

test("price", () => {
  expect(price("child")).toBe(5);
  expect(price("adult")).toBe(10);
});

test("city", () => {
  expect(city({ address: { city: "Breda" } })).toBe("Breda");
  expect(city({})).toBe("unknown");
});

test("flags", () => {
  expect(flags(1)).toBe(-6);
});

test("allowed", () => {
  expect(allowed(true, false, false)).toBe(true);
  expect(allowed(false, true, false)).toBe(false);
});
