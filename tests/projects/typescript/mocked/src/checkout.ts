import { charge } from "./gateway";

export function pay(amount: number): string {
  const receipt = charge(amount * 100);
  return receipt.ok ? receipt.id : "refused";
}
