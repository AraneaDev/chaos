// How a test is known. Part of both the driver and the runner.

// Every test of a file, in order, with the names of its groups and its own, and which one it is
// of those with the same names.
export function testsOf(file) {
  const found = [];
  const seen = new Map();
  const walk = (tasks, above) => {
    for (const task of tasks) {
      const names = [...above, task.name];
      if (task.type === "suite") {
        walk(task.tasks, names);
        continue;
      }
      const key = JSON.stringify(names);
      const nth = seen.get(key) ?? 0;
      seen.set(key, nth + 1);
      found.push({ task, names, nth, key: keyOf({ names, nth }) });
    }
  };
  walk(file.tasks, []);
  return found;
}

export const keyOf = ({ names, nth }) => JSON.stringify([names, nth]);

export const fileKey = (project, path) => JSON.stringify([project, path]);
