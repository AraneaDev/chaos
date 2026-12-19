export enum Level {
  Basic = 1,
  Gold = 2,
}

export interface Line {
  name: string;
  price: number;
}

abstract class Basket {
  constructor(
    protected readonly level: Level,
    public lines: Line[] = [],
  ) {}

  abstract label(): string;
}

export class Cart extends Basket {
  #discount = 5 as number;

  constructor(level: Level, readonly owner: string) {
    super(level);
    this.#discount *= level;
  }

  get total(): number {
    const sum = this.lines.reduce((acc, line) => acc + line.price, 0);
    return sum - this.#discount;
  }

  static empty(): Cart {
    return new Cart(Level.Basic, "nobody");
  }

  label(): string {
    return `${this.owner}: ${this.total}`;
  }

  find(name: string): Line | undefined;
  find(index: number): Line | undefined;
  find(key: string | number): Line | undefined {
    if (typeof key === "number") {
      return this.lines[key];
    }
    return this.lines.find((line) => line.name === key);
  }
}
