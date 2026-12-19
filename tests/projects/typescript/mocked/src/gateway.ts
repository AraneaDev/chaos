export function charge(cents: number): { ok: boolean; id: string } {
  throw new Error(`no network to charge ${cents} with`);
}
