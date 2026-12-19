export function countdown(n: number): number {
  while (n !== 0) {
    n--;
  }
  return n;
}

export function ask(answer: () => number): number {
  for (;;) {
    return answer();
  }
}
