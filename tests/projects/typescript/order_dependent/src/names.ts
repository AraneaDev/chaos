const names: string[] = [];

export function add(name: string): number {
  names.push(name);
  return names.length;
}

export function has(name: string): boolean {
  return names.indexOf(name) >= 0;
}
