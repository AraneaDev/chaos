import { discount, total } from "@shop/core";

export const invoice = (a: number, b: number) => discount(total(a, b));
