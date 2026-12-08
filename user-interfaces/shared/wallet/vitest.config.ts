// SPDX-License-Identifier: Apache-2.0

import { defineConfig } from "vitest/config";

export default defineConfig({
  test: {
    include: ["src/**/*.test.{ts,tsx}"],
    environment: "node",
    setupFiles: ["./src/test-setup.ts"],
    // Run luno-kit through the module runner so `vi.resetModules()` gives a
    // fresh connection store, as a page reload does.
    server: { deps: { inline: [/@luno-kit\//] } },
  },
});
