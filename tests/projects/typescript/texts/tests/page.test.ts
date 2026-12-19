import { expect, test } from "vitest";
import { EMPTY, greeting, NOTE, Page, path } from "../src/page";

test("constants", () => {
  expect(EMPTY).toHaveLength(0);
  expect(NOTE).toBeTypeOf("string");
});

test("greeting", () => {
  expect(greeting("Ann")).toBe("Hello Ann");
});

test("path", () => {
  expect(path("a")).toBe("files/a");
});

test("title", () => {
  expect(new Page().title()).toBe("Home");
});
