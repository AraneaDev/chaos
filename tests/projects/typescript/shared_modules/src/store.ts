const kept = new Map<string, number>();
let count = 0;

export function remember(key: string, make: () => number): number {
  if (!kept.has(key)) {
    kept.set(key, make() + 1);
  }
  return kept.get(key)!;
}

export function next(): number {
  count += 1;
  return count;
}
