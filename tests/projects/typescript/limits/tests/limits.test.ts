import { expect, test } from "vitest";
import { hasLeft, isFull, isKnown, isSoldOut, seatsLeft } from "../src/limits";

test("full at the limit", () => {
  expect(isFull(2, 3)).toBe(false);
  expect(isFull(3, 3)).toBe(true);
});

test("has left", () => {
  expect(hasLeft(0)).toBe(false);
  expect(hasLeft(1)).toBe(true);
});

test("seats left", () => {
  expect(seatsLeft(3, 1)).toBe(2);
  expect(seatsLeft(3, 3)).toBe(0);
});

test("sold out", () => {
  expect(isSoldOut(0)).toBe(true);
  expect(isSoldOut(1)).toBe(false);
});

test("known", () => {
  expect(isKnown("Ann")).toBe(true);
  expect(isKnown(null)).toBe(false);
});
