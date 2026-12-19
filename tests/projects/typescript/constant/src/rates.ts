export const RATE = 10 * 2;
export const SPARE = 3 + 4;

if (RATE > 50) {
  throw new Error("too high");
}

export function tax(amount: number): number {
  return (amount * RATE) / 100;
}
