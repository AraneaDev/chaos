export function ready(flags: boolean[]): boolean {
  return flags.every((flag) => flag);
}

export function smallest(values: number[]): number {
  return Math.min(...values);
}

export function code(text: string): string {
  return text.trim().slice(0, 3).toUpperCase();
}

export function isDraft(name: string): boolean {
  return name.startsWith("draft");
}

export function ranked(values: number[]): number[] {
  return [...values].sort((a, b) => a - b);
}
