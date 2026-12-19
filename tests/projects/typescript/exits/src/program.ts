export function leave(code: number): number {
  if (code > 0) {
    process.exit(code);
  }
  return code;
}
