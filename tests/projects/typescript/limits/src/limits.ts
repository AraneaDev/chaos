export function isFull(current: number, limit: number): boolean {
  return current >= limit;
}

export function hasLeft(remaining: number): boolean {
  return remaining > 0;
}

export function seatsLeft(seats: number, taken: number): number {
  return Math.max(0, seats - taken);
}

export function isSoldOut(left: number): boolean {
  return left == 0;
}

export function isKnown(name?: string | null): boolean {
  return name != null;
}
