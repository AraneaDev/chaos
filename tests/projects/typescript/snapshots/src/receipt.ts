export function euro(cents: number): string {
  return `💶 ${(cents / 100).toFixed(2)}`;
}

export function receipt(lines: [string, number][]): string {
  return lines.map(([name, cents]) => `${name} ${euro(cents)}`).join("\n");
}

export function entry(name: string, now = 0): { name: string; at: number } {
  return { name, at: now + 1 };
}
