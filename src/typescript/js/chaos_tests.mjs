// How a test is known. Part of both the driver and the runner.

// Held, because a test file can put a spy on it and is then asked for its tests.
const { stringify } = JSON;

// Every test of a file, in order, with the names of its groups and its own, and which one it is
// of those with the same names.
export function testsOf(file) {
  const found = [];
  const seen = { __proto__: null };
  const walk = (tasks, above) => {
    for (const task of tasks) {
      const names = [...above, task.name];
      if (task.type === "suite") {
        walk(task.tasks, names);
        continue;
      }
      const key = stringify(names);
      const nth = seen[key] ?? 0;
      seen[key] = nth + 1;
      found[found.length] = { task, names, nth, key: keyOf({ names, nth }) };
    }
  };
  walk(file.tasks, []);
  return found;
}

export const keyOf = ({ names, nth }) => stringify([names, nth]);

export const fileKey = (project, path) => stringify([project, path]);
