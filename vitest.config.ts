import { defineConfig } from "vitest/config";

// The tests' own config, apart from the web app's (`vite.config.ts`).
export default defineConfig({
  test: {
    projects: [
      // The web app's code and the modules it shares with the server's contract (`src/`). They
      // need no database and no server.
      {
        test: {
          name: "unit",
          include: ["src/**/*.test.ts", "web/**/*.test.ts", "tools/**/*.test.ts"],
          exclude: ["src/contract.test.ts"],
        },
      },
      // The contract suite: the server's binary, run as a child process, driven by the client
      // the web app is built from (`src/api.ts`), over a database the binary migrated.
      {
        test: {
          name: "contract",
          include: ["src/contract.test.ts"],
          globalSetup: ["tools/test-database.ts"],
          hookTimeout: 60_000,
        },
      },
      // The browser test (`e2e/app.test.ts`) needs Chromium, so it runs only on its own, with
      // `pnpm e2e`: the server's binary, as the contract suite runs it, serving the web app's
      // build.
      {
        test: {
          name: "e2e",
          include: ["e2e/**/*.test.ts"],
          globalSetup: ["tools/test-database.ts", "tools/web-build.ts"],
          testTimeout: 120_000,
          hookTimeout: 120_000,
        },
      },
    ],
  },
});
