import { defineConfig } from "vitest/config";

// All test files share one worker and the modules that are loaded there.
export default defineConfig({ test: { isolate: false, maxWorkers: 1 } });
