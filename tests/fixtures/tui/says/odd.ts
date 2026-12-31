const LIMIT = 65;
export const names = ['a', 'b'];

export function age(total: number, items: number[], n = 3): number | null {
  const each = items.map((x) => { return x + 1; });
  items.forEach(function (x) { log(x); });
  if (!total || total > LIMIT && items) {
    return null;
  }
  if (!(total > 3) || !items.length) return -total;
  if (total) { log(total, 'x'); } else { stop(); }
  for (let i = 0; i < items.length; i++) {
    if (items[i] === 3) continue;
    if (items[i] !== 4) break;
    total += items[i];
  }
  for (const x of items) {
    switch (x) {
      case 1: continue;
      default: log(x);
    }
    stop();
  }
  if (items.length > 3) { log(0); }
  outer: for (const x of items) {
    for (;;) {
      if (x > 2) continue outer;
      break outer;
    }
  }
  while (true) {
    total--;
    if (total <= 1) break;
  }
  do { total -= 1; } while (total >= 5);
  return items ? total * 2 : 0;
}

export class Cart {
  size = 3;
  #open = false;

  constructor(private readonly store: Store) {
    super();
  }

  total(a: any, b: any) {
    this.count += 1;
    try {
      this.load();
    } catch (error) {
      throw new CartError('none');
    } finally {
      this.close();
    }
    switch (a) {
      case 1:
        return 'few';
      case 2: {
        b();
        break;
      }
      default:
        return `x ${b} y`;
    }
  }

  get rows() {
    const a = this.a, b = this.b;
    const ok = [a == b, a != b, a === b, a !== b, a in b, a instanceof Date];
    const both = [a && b, a || b, a ?? b, !(a && b), a > 0 && !b, a && b && ok];
    const sums = [a + b, a - b, a * b, a / b, a % b, a ** b, a & b, a | b, a ^ b, a << b, a >> b, a >>> b];
    const signs = [-a, +a, ~a, -1, !a, a++, --b];
    const chains = [a?.b, a?.[0], a?.(), a?.b.c(1)?.d];
    const some = [a.some((x) => x > 1), a.every(b), Math.min(a, 1), Math.max(b), a.filter((x) => x.ok), a.slice(1), a.sort(), a.trim(), a.startsWith('a'), a.toUpperCase()];
    const text = ['', "x", /^a+[bc]?\d$/i, new Date(), { a: 1, b: 2 }, [], {}, new Map(), new Array(3), new Array(1, 2)];
    let last = a;
    last += b; last -= 1; last *= 2; last ??= 3; last ||= 1; last &&= 2;
    this.push(this.size).then(3);
    return [ok, both, sums, signs, some, text, chains, last, true, false];
  }

  arrow = (x: number) => x > 1;
  flags = () => this.a > 3 && this.veryLongNameOfAThing === this.anotherLongName;
  none() { return; }
  #secret(a: number) { return a > 1; }
  private hidden(a: number) { return a > 1; }
}

function helper(a: number) { return a > 1; }
export const main = (a: number) => { return a > 1 && helper(a); };
