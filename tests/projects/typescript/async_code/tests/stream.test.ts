import { describe, expect, test } from "vitest";
import { load, loadAll, pages } from "../src/stream";

const slowly = async (id: number) => {
  await new Promise((done) => setTimeout(done, 10 * id));
  if (id > 2) {
    throw new Error("no such page");
  }
  return `page ${id}`;
};

describe.concurrent("at the same time", () => {
  test("one", async ({ expect }) => {
    expect(await load(slowly, 1)).toBe("page 1");
  });

  test("one that fails", async ({ expect }) => {
    expect(await load(slowly, 3)).toBe("failed");
  });

  test("all", async ({ expect }) => {
    expect(await loadAll(slowly, [2, 1])).toEqual(["page 2", "page 1"]);
  });
});

test("pages", async () => {
  const found = pages(2);
  expect((await found.next()).value).toBe(1);
  expect((await found.next()).value).toBe(2);
  expect((await found.next()).done).toBe(true);
});
