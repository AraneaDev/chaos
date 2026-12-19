import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { debounce, isOver } from "../src/wait";

beforeEach(() => {
  vi.useFakeTimers();
});

afterEach(() => {
  vi.useRealTimers();
});

test("runs once, after the last call", () => {
  const run = vi.fn();
  const call = debounce(run);
  call();
  vi.advanceTimersByTime(30);
  call();
  vi.advanceTimersByTime(49);
  expect(run).toHaveBeenCalledTimes(0);
  vi.advanceTimersByTime(1);
  expect(run).toHaveBeenCalledTimes(1);
});

test("is over", () => {
  vi.setSystemTime(1000);
  expect(isOver(999)).toBe(true);
});
