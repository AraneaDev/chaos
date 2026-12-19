const ZIP = /^\d{4} ?[A-Z]{2}$/;

export function isZip(text: string): boolean {
  return ZIP.test(text);
}

export function isVisible(file: string): boolean {
  return /^(?!\.)/.test(file);
}

export function words(text: string): string[] {
  return text.match(new RegExp("\\w+", "g")) ?? [];
}
