import { type ChildProcess, spawn } from "node:child_process";
import { once } from "node:events";
import { createServer } from "node:net";
import {
  CLIENT_ID,
  CLIENT_SECRET,
  type DevIdentity,
  GITHUB_CLIENT_ID,
  GITHUB_CLIENT_SECRET,
  SLACK_CLIENT_ID,
  SLACK_CLIENT_SECRET,
} from "./dev-identity.ts";

// The server's binary as the contract suite and the browser test run it: `tidegate serve` as a
// child process, configured with only what it is given here, so nothing in the shell running the
// tests reaches it. People sign in through the stand-in for Google and GitHub, and alerts post
// through the stand-in for Slack (`tools/dev-identity.ts`).

export interface ServerOptions {
  /** The `tidegate` binary (`tools/test-database.ts` provides it as `tidegateBin`). */
  readonly bin: string;
  readonly databaseUrl: string;
  /** The port on 127.0.0.1 it listens on. */
  readonly port: number;
  /** The origin browsers reach it at: PUBLIC_ORIGIN. */
  readonly origin: string;
  readonly identity: DevIdentity;
  /** The web app's build it serves: CLIENT_DIR. */
  readonly clientDir: string;
  /** More of its environment, such as the load gate's settings, over the rest. */
  readonly env?: Readonly<Record<string, string>>;
}

/** How a server stopped, and what it printed while it ran. */
export interface Stopped {
  readonly exit: { readonly code: number | null; readonly signal: NodeJS.Signals | null };
  readonly output: string;
}

export interface RunningServer {
  /** Asks it to stop, as a deploy does (SIGTERM), and waits until it has. */
  stop(): Promise<Stopped>;
}

/** A TCP port on 127.0.0.1 nothing is listening on, as of now. */
export async function freePort(): Promise<number> {
  const server = createServer();
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const address = server.address();
  server.close();
  if (address === null || typeof address === "string") throw new Error("no TCP port was assigned");
  return address.port;
}

/** The server's binary, launched but perhaps not yet ready. */
export interface LaunchedServer {
  readonly child: ChildProcess;
  /** Resolves once it exits, with how. */
  readonly exited: Promise<Stopped["exit"]>;
  /** What it has printed so far. */
  readonly output: () => string;
}

/** Launches the server's binary, without waiting for it to be ready. */
export function launchServer(options: ServerOptions): LaunchedServer {
  const child = spawn(options.bin, ["serve"], {
    env: {
      DATABASE_URL: options.databaseUrl,
      DATABASE_POOL_SIZE: "4",
      PORT: String(options.port),
      PUBLIC_ORIGIN: options.origin,
      GOOGLE_CLIENT_ID: CLIENT_ID,
      GOOGLE_CLIENT_SECRET: CLIENT_SECRET,
      GITHUB_CLIENT_ID,
      GITHUB_CLIENT_SECRET,
      SLACK_CLIENT_ID,
      SLACK_CLIENT_SECRET,
      IDENTITY_PROVIDER_ORIGIN: options.identity.origin,
      CLIENT_DIR: options.clientDir,
      SHUTDOWN_DRAIN_MS: "0",
      ...options.env,
    },
    stdio: ["ignore", "pipe", "pipe"],
  });
  // What it printed, to say why when it doesn't start or stop as it should.
  let output = "";
  child.stdout.setEncoding("utf8").on("data", (chunk: string) => (output += chunk));
  child.stderr.setEncoding("utf8").on("data", (chunk: string) => (output += chunk));
  const exited = new Promise<Stopped["exit"]>((resolve) =>
    child.once("exit", (code, signal) => resolve({ code, signal })),
  );
  return { child, exited, output: () => output };
}

/** Starts the server's binary and waits until it is ready. */
export async function startServer(options: ServerOptions): Promise<RunningServer> {
  const { child, exited, output } = launchServer(options);
  try {
    await ready(child, `http://127.0.0.1:${options.port}`);
  } catch (error) {
    child.kill("SIGKILL");
    await exited;
    throw new Error(`The server did not become ready: ${String(error)}\n${output()}`);
  }
  return {
    async stop() {
      child.kill("SIGTERM");
      return { exit: await exited, output: output() };
    },
  };
}

/** Waits for `/ready` to answer 200, for up to 30 seconds, or until the server exits. */
async function ready(child: ChildProcess, url: string): Promise<void> {
  const deadline = Date.now() + 30_000;
  while (Date.now() < deadline) {
    if (child.exitCode !== null) throw new Error(`it exited with ${child.exitCode}`);
    const response = await fetch(`${url}/ready`).catch(() => undefined);
    if (response?.status === 200) return;
    await new Promise((resolve) => setTimeout(resolve, 50));
  }
  throw new Error("it was not ready within 30 seconds");
}
