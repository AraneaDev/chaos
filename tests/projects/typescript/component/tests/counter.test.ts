import { beforeEach, expect, test } from "vitest";
import { mountCounter } from "../src/counter";

let button: HTMLButtonElement;

beforeEach(() => {
  document.body.innerHTML = `<main id="app"></main>`;
  mountCounter(document.querySelector<HTMLElement>("#app")!);
  button = document.querySelector("button")!;
});

test("shows the start", () => {
  expect(button.textContent).toBe("Clicked 0 times");
  expect(button.disabled).toBe(false);
});

test("counts a click", () => {
  button.click();
  expect(button.textContent).toBe("Clicked 1 times");
});
