type Order = { address?: { city: string } };

export function firstFree(taken: boolean[]): number {
  let free = -1;
  for (let index = 0; index < taken.length; index++) {
    if (taken[index]) {
      continue;
    }
    free = index;
    break;
  }
  return free;
}

export function price(kind: string): number {
  switch (kind) {
    case "child": return 5;
    case "adult": return 10;
    default: return 0;
  }
}

export function city(order?: Order): string {
  return order?.address?.city ?? "unknown";
}

export function flags(bits: number): number {
  bits |= 4;
  return ~bits;
}

export function allowed(member: boolean, closed: boolean, invited: boolean): boolean {
  return (member && !closed) || invited;
}
