type Fetch = (id: number) => Promise<string>;

export async function load(fetcher: Fetch, id: number): Promise<string> {
  try {
    return await fetcher(id);
  } catch {
    return "failed";
  }
}

export async function loadAll(fetcher: Fetch, ids: number[]): Promise<string[]> {
  return Promise.all(ids.map((id) => load(fetcher, id)));
}

export async function* pages(count: number): AsyncGenerator<number> {
  for (let page = 1; page <= count; page++) {
    yield page;
  }
}
