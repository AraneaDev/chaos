import { beforeEach, describe, expect, it } from "vitest";
import { Cart, Level } from "../src/cart";

describe("a cart with two lines", () => {
  let cart: Cart;

  beforeEach(() => {
    cart = new Cart(Level.Gold, "Ann");
    cart.lines.push({ name: "tea", price: 12 }, { name: "jam", price: 3 });
  });

  it("has a total", () => {
    expect(cart.total).toBe(5);
  });

  it("has a label", () => {
    expect(cart.label()).toBe("Ann: 5");
  });

  it("finds by name and by index", () => {
    expect(cart.find("jam")?.price).toBe(3);
    expect(cart.find(0)?.name).toBe("tea");
  });
});

it("can be empty", () => {
  expect(Cart.empty().total).toBe(-5);
});
