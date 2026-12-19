import { fileURLToPath } from "node:url";
import { defineConfig } from "vitest/config";

const core = fileURLToPath(new URL("../core/src/price.ts", import.meta.url));

export default defineConfig({
  resolve: { alias: { "@shop/core": core } },
  test: { name: "app", setupFiles: ["./tests/setup.ts"] },
});
