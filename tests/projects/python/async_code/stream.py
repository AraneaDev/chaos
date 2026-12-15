async def fetch(source, name, retries=2):
    for _ in range(retries + 1):
        value = await source(name)
        if value is not None:
            return value
    return None


async def fetch_all(source, names):
    results = {}
    for name in names:
        results[name] = await fetch(source, name)
    return results


async def publish(queue, items, limit=3):
    sent = 0
    for item in items:
        if sent >= limit:
            break
        await queue.put(item)
        sent += 1
    return sent
