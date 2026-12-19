export const NOTE = "draft";
export const EMPTY = "";

export function greeting(name: string): string {
  return `Hello ${name}`;
}

export function path(name: string, separator = "/"): string {
  return "files".concat(separator, name);
}

export class Page {
  "title"(): string {
    return "Home";
  }
}
