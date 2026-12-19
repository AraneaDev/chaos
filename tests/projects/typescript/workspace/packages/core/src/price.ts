export function total(a: number, b: number): number {
  return a + b;
}

export function discount(amount: number): number {
  return amount - 10;
}

export function isFree(amount: number): boolean {
  return amount <= 0;
}
