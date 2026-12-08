import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { build } from "vite";
import type { TestProject } from "vitest/node";

// The browser test's global setup: the web app, built as the image builds it (`vite build`), into
// a directory of the run's own, which the server's binary serves as its CLIENT_DIR. It is deleted
// when the run ends.

declare module "vitest" {
  export interface ProvidedContext {
    clientDir: string;
  }
}

export default async function setup(project: TestProject): Promise<() => Promise<void>> {
  const outDir = await mkdtemp(join(tmpdir(), "tidegate-web-"));
  const remove = () => rm(outDir, { recursive: true, force: true });
  try {
    await build({ logLevel: "warn", build: { outDir, emptyOutDir: true } });
  } catch (error) {
    await remove();
    throw error;
  }
  project.provide("clientDir", outDir);
  return remove;
}
