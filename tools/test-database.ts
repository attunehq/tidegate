import { execFileSync } from "node:child_process";
import { randomBytes } from "node:crypto";
import pg from "pg";
import type { TestProject } from "vitest/node";

// The contract suite's global setup: the server's binary, built once, and an empty Postgres
// database of the run's own, migrated by that binary (`tidegate migrate`), so runs at once never
// share one; it is dropped when the run ends. The database is on the server DATABASE_URL names, as
// the sign-off and CI set it; without one, on the Postgres eph runs for this worktree (`.eph`),
// which it starts if it is not running. TIDEGATE_BIN names a binary to use instead of building
// one, as the sign-off and CI do.

declare module "vitest" {
  export interface ProvidedContext {
    databaseUrl: string;
    tidegateBin: string;
  }
}

export default async function setup(project: TestProject): Promise<() => Promise<void>> {
  const bin = tidegateBinary();
  const database = await createTestDatabase();
  try {
    execFileSync(bin, ["migrate"], {
      env: { DATABASE_URL: database.url, DATABASE_TIMEOUT_MS: "30000" },
      // Its log lines go to stdout; a failure says why on stderr.
      stdio: ["ignore", "ignore", "inherit"],
    });
  } catch (error) {
    await database.drop();
    throw error;
  }
  project.provide("databaseUrl", database.url);
  project.provide("tidegateBin", bin);
  return database.drop;
}

/** A new, empty database on the tests' Postgres server, and how to drop it. */
export async function createTestDatabase(): Promise<{
  readonly url: string;
  readonly drop: () => Promise<void>;
}> {
  const name = `tidegate_test_${randomBytes(6).toString("hex")}`;
  const server = new URL(process.env["DATABASE_URL"] ?? fromEph());
  await onServer(server, `CREATE DATABASE ${name}`);
  const test = new URL(server.href);
  test.pathname = `/${name}`;
  return { url: test.href, drop: () => onServer(server, `DROP DATABASE ${name} WITH (FORCE)`) };
}

/**
 * The `tidegate` binary: TIDEGATE_BIN, or this checkout's debug build, built now. It builds from
 * the committed query data (`.sqlx`), so it needs no database of its own to build against.
 */
function tidegateBinary(): string {
  const given = process.env["TIDEGATE_BIN"];
  if (given !== undefined && given !== "") return given;
  const messages = execFileSync(
    "cargo",
    ["build", "-p", "tidegate-server", "--bin", "tidegate", "--message-format=json"],
    {
      encoding: "utf8",
      env: { ...process.env, SQLX_OFFLINE: "true" },
      stdio: ["ignore", "pipe", "inherit"],
      maxBuffer: 256 * 1024 * 1024,
    },
  );
  // Cargo names the executable it built in its JSON messages, wherever its target directory is.
  for (const line of messages.split("\n")) {
    if (!line.startsWith("{")) continue;
    const message: unknown = JSON.parse(line);
    if (
      typeof message === "object" &&
      message !== null &&
      "reason" in message &&
      message.reason === "compiler-artifact" &&
      "executable" in message &&
      typeof message.executable === "string"
    ) {
      return message.executable;
    }
  }
  throw new Error("cargo built no tidegate executable");
}

async function onServer(server: URL, statement: string): Promise<void> {
  const client = new pg.Client({ connectionString: server.href });
  await client.connect();
  try {
    await client.query(statement);
  } finally {
    await client.end();
  }
}

/** The DATABASE_URL eph gives this worktree's Postgres, started if it is not running. */
function fromEph(): string {
  try {
    execFileSync("eph", ["up", "--role", "dep"], { stdio: ["ignore", "ignore", "inherit"] });
    const env: unknown = JSON.parse(
      execFileSync("eph", ["env", "-f", "json"], { encoding: "utf8" }),
    );
    if (typeof env === "object" && env !== null && "DATABASE_URL" in env) {
      const url = env.DATABASE_URL;
      if (typeof url === "string") return url;
    }
  } catch (error) {
    throw new Error(
      "The tests need Postgres: set DATABASE_URL, or install eph (README), which runs it.",
      { cause: error },
    );
  }
  throw new Error("eph gave no DATABASE_URL; check .eph.");
}
