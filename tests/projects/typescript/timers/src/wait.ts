export function debounce(run: () => void, wait = 50): () => void {
  let timer: ReturnType<typeof setTimeout> | undefined;
  return () => {
    clearTimeout(timer);
    timer = setTimeout(run, wait);
  };
}

export function isOver(end: number): boolean {
  return Date.now() > end;
}
