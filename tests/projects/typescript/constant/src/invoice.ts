import { tax } from "./rates";

export const withTax = (amount: number) => amount + tax(amount);
