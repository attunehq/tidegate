import { once } from "node:events";
import { createHash, randomBytes } from "node:crypto";
import { createServer, type IncomingMessage, type ServerResponse } from "node:http";

// A stand-in for Google, GitHub, and Slack, for `pnpm dev`, the contract suite, and the browser
// test, on this machine, asking who to sign in as, of anyone, and which channel to post to.
//
// As Google, it is an OpenID provider that issues ID tokens as Google's token endpoint does, with
// no signature, which Tidegate never checks (`crates/server/src/google.rs`). As GitHub, it serves
// GitHub's OAuth paths and the two API reads Tidegate makes (`crates/server/src/github.rs`): the
// signed-in account, and an account by its login, from the same origin. The server signs people in through it exactly as through Google and
// GitHub when IDENTITY_PROVIDER_ORIGIN names it, so the whole sign-in runs, with no client of
// either and no secret.
//
// As Slack, it serves the OAuth paths that add a channel (`crates/server/src/slack.rs`) under
// `/slack/`, asking which channel, and the webhooks it answers, which keep what they are posted:
// `/slack` shows them, newest first. A channel named `archived` answers every post as an archived
// channel does, so a channel Slack stopped taking posts for can be seen too.
//
// `pnpm dev` runs it on its own (`.eph`): `node tools/dev-identity.ts` serves it on PORT, offering
// the development organization's admin and member as one click.

/** Someone the sign-in page offers as one click. */
export interface DevPerson {
  readonly email: string;
  readonly name: string;
}

export interface DevIdentity {
  /** Its origin, which the server takes as IDENTITY_PROVIDER_ORIGIN. */
  readonly origin: string;
  /** What Slack's webhooks were posted, oldest first. */
  slackPosts(): ReadonlyArray<SlackPost>;
  close(): Promise<void>;
}

/** A post to one of the Slack stand-in's webhooks. */
export interface SlackPost {
  /** The channel's id. */
  readonly channelId: string;
  /** The channel's name, such as `#sre`. */
  readonly channel: string;
  /** What was posted: Slack's message JSON. */
  readonly payload: unknown;
}

/** The Google client the server signs in with: GOOGLE_CLIENT_ID and GOOGLE_CLIENT_SECRET. */
export const CLIENT_ID = "tidegate-development.apps.googleusercontent.com";
export const CLIENT_SECRET = "development";

/** The GitHub OAuth App the server signs in with: GITHUB_CLIENT_ID and GITHUB_CLIENT_SECRET. */
export const GITHUB_CLIENT_ID = "Ov23development";
export const GITHUB_CLIENT_SECRET = "development";

/** The Slack app the server posts through: SLACK_CLIENT_ID and SLACK_CLIENT_SECRET. */
export const SLACK_CLIENT_ID = "1000.development";
export const SLACK_CLIENT_SECRET = "development";

/** The Slack workspace the stand-in adds every channel from. */
export const SLACK_WORKSPACE = { id: "T0DEVELOPMENT", name: "Development" } as const;

/** The channels the stand-in's page offers as one click; any other may be named. */
const SLACK_CHANNELS = ["#alerts", "#sre", "#team-web", "#archived"];

/** Slack's id for a channel, stable for each name, as Slack's is for each channel. */
export const devSlackChannelId = (channel: string): string =>
  `C${createHash("sha256").update(channel).digest("hex").slice(0, 10).toUpperCase()}`;

/** A channel's name as Slack writes it: lower case, `#` first, no spaces. */
const slackChannelName = (name: string): string =>
  `#${name.trim().toLowerCase().replace(/^#/, "").replaceAll(/\s+/g, "-") || "general"}`;

interface Pending {
  readonly email: string;
  readonly name: string;
  readonly clientId: string;
  readonly redirectUri: string;
  readonly codeChallenge: string;
}

/**
 * Google's `hd` (hosted domain) for an account with `email`: the email's domain, as Google names
 * it for a Google Workspace account, or none for Gmail's, whose accounts are consumer accounts.
 */
export const devHostedDomain = (email: string): string | undefined => {
  const domain = email.split("@")[1];
  return domain === undefined || domain === "gmail.com" || domain === "googlemail.com"
    ? undefined
    : domain;
};

/** Google's id for an account, stable for each email, as Google's is for each account. */
export const devSubject = (email: string): string =>
  `dev-${createHash("sha256").update(email).digest("hex").slice(0, 20)}`;

/**
 * GitHub's numeric id for an account, stable for each email, as GitHub's is for each account: a
 * whole number below 2^48, so JavaScript and Tidegate both hold it exactly.
 */
export const devGitHubId = (email: string): number =>
  Number.parseInt(createHash("sha256").update(`github:${email}`).digest("hex").slice(0, 12), 16) +
  1;

/**
 * GitHub's login for an account, as the stand-in names the one for each email: the email's local
 * part, in GitHub's form (letters, digits, and hyphens, at most 39).
 */
export const devGitHubLogin = (email: string): string =>
  (email.split("@")[0] ?? "").replaceAll(/[^A-Za-z0-9-]/g, "-").slice(0, 39) || "someone";

/**
 * The email whose GitHub account the stand-in names `login`: a listed person's whose login it is,
 * or else `<login>@example.test`, whose account has that login. So every login is an account's,
 * and adding a person by one, then signing in as that email at the GitHub chooser, is that
 * account's sign-in.
 */
export const devGitHubAccountEmail = (people: ReadonlyArray<DevPerson>, login: string): string =>
  people.find((person) => devGitHubLogin(person.email).toLowerCase() === login.toLowerCase())
    ?.email ?? `${login.toLowerCase()}@example.test`;

/** The no-reply address GitHub gives the account the stand-in makes for `email`. */
export const devGitHubEmail = (email: string): string =>
  `${devGitHubId(email)}+${devGitHubLogin(email).toLowerCase()}@users.noreply.github.com`;

/** Starts the stand-in on `port` of 127.0.0.1, or any free one. */
export async function startDevIdentity(
  people: ReadonlyArray<DevPerson>,
  port = 0,
): Promise<DevIdentity> {
  const codes = new Map<string, Pending>();
  const githubCodes = new Map<string, Pending>();
  // GitHub's access tokens, each for the account it was issued for.
  const githubTokens = new Map<string, { readonly email: string; readonly name: string }>();
  // Slack's codes, each for the channel chosen and the request it was chosen for, and its
  // webhooks, each for its channel.
  const slackCodes = new Map<
    string,
    { readonly channel: string; readonly clientId: string; readonly redirectUri: string }
  >();
  const slackHooks = new Map<string, string>();
  const slackPosts: SlackPost[] = [];
  const server = createServer((request, response) => {
    handle(request, response).catch((error: unknown) => {
      response.writeHead(500).end(String(error));
    });
  });
  server.listen(port, "127.0.0.1");
  await once(server, "listening");
  const address = server.address();
  if (address === null || typeof address === "string") throw new Error("no TCP port");
  const issuer = `http://127.0.0.1:${address.port}`;

  async function handle(request: IncomingMessage, response: ServerResponse): Promise<void> {
    const url = new URL(request.url ?? "/", issuer);
    if (request.method === "GET" && url.pathname === "/authorize") {
      response.writeHead(200, { "content-type": "text/html; charset=utf-8" });
      response.end(chooser(url.searchParams, people, GOOGLE_PAGE));
      return;
    }
    if (request.method === "GET" && url.pathname === "/choose") {
      response.writeHead(302, { location: choose(url.searchParams, codes) }).end();
      return;
    }
    if (request.method === "GET" && url.pathname === "/login/oauth/authorize") {
      response.writeHead(200, { "content-type": "text/html; charset=utf-8" });
      response.end(chooser(url.searchParams, people, GITHUB_PAGE));
      return;
    }
    if (request.method === "GET" && url.pathname === "/login/oauth/choose") {
      response.writeHead(302, { location: choose(url.searchParams, githubCodes) }).end();
      return;
    }
    if (request.method === "POST" && url.pathname === "/login/oauth/access_token") {
      const form = new URLSearchParams(await body(request));
      const pending = githubCodes.get(form.get("code") ?? "");
      githubCodes.delete(form.get("code") ?? "");
      const verifier = form.get("code_verifier") ?? "";
      const challenge = createHash("sha256").update(verifier).digest("base64url");
      response.writeHead(200, { "content-type": "application/json" });
      // GitHub refuses a code with a 200 that names the error, not with a 4xx.
      if (
        pending === undefined ||
        pending.clientId !== form.get("client_id") ||
        pending.redirectUri !== form.get("redirect_uri") ||
        pending.codeChallenge !== challenge ||
        form.get("client_secret") !== GITHUB_CLIENT_SECRET
      ) {
        response.end(
          JSON.stringify({
            error: "bad_verification_code",
            error_description: "The code passed is incorrect or expired.",
          }),
        );
        return;
      }
      const token = `gho_${randomBytes(18).toString("hex")}`;
      githubTokens.set(token, { email: pending.email, name: pending.name });
      // Tidegate asks for no scope, so the token is granted none.
      response.end(JSON.stringify({ access_token: token, token_type: "bearer", scope: "" }));
      return;
    }
    if (request.method === "GET" && url.pathname === "/user") {
      const bearer = /^Bearer (.+)$/.exec(request.headers.authorization ?? "")?.[1];
      const account = bearer === undefined ? undefined : githubTokens.get(bearer);
      if (account === undefined || request.headers["user-agent"] === undefined) {
        response.writeHead(401, { "content-type": "application/json" });
        response.end(JSON.stringify({ message: "Requires authentication" }));
        return;
      }
      response.writeHead(200, { "content-type": "application/json" });
      response.end(
        JSON.stringify({
          id: devGitHubId(account.email),
          login: devGitHubLogin(account.email),
          name: account.name,
        }),
      );
      return;
    }
    const users = /^\/users\/([A-Za-z0-9-]{1,39})$/.exec(url.pathname);
    if (request.method === "GET" && users !== null) {
      // Read with the OAuth App's client id and secret, as GitHub's users endpoint is.
      const basic = `Basic ${Buffer.from(`${GITHUB_CLIENT_ID}:${GITHUB_CLIENT_SECRET}`).toString("base64")}`;
      if (request.headers.authorization !== basic || request.headers["user-agent"] === undefined) {
        response.writeHead(401, { "content-type": "application/json" });
        response.end(JSON.stringify({ message: "Bad credentials" }));
        return;
      }
      const email = devGitHubAccountEmail(people, users[1] ?? "");
      const person = people.find((listed) => listed.email === email);
      response.writeHead(200, { "content-type": "application/json" });
      response.end(
        JSON.stringify({
          id: devGitHubId(email),
          login: devGitHubLogin(email),
          name: person?.name ?? null,
          type: "User",
        }),
      );
      return;
    }
    if (request.method === "GET" && url.pathname === "/slack/oauth/v2/authorize") {
      response.writeHead(200, { "content-type": "text/html; charset=utf-8" });
      response.end(slackChooser(url.searchParams));
      return;
    }
    if (request.method === "GET" && url.pathname === "/slack/oauth/v2/choose") {
      const back = new URL(url.searchParams.get("redirect_uri") ?? "");
      back.searchParams.set("state", url.searchParams.get("state") ?? "");
      if (url.searchParams.has("cancel")) {
        back.searchParams.set("error", "access_denied");
      } else {
        const code = randomBytes(16).toString("hex");
        slackCodes.set(code, {
          channel: slackChannelName(url.searchParams.get("channel") ?? ""),
          clientId: url.searchParams.get("client_id") ?? "",
          redirectUri: url.searchParams.get("redirect_uri") ?? "",
        });
        back.searchParams.set("code", code);
      }
      response.writeHead(302, { location: back.href }).end();
      return;
    }
    if (request.method === "POST" && url.pathname === "/slack/api/oauth.v2.access") {
      const form = new URLSearchParams(await body(request));
      const pending = slackCodes.get(form.get("code") ?? "");
      slackCodes.delete(form.get("code") ?? "");
      response.writeHead(200, { "content-type": "application/json" });
      // Slack refuses a code with a 200 whose `ok` is false, naming the error.
      if (
        pending === undefined ||
        pending.clientId !== form.get("client_id") ||
        pending.redirectUri !== form.get("redirect_uri") ||
        form.get("client_secret") !== SLACK_CLIENT_SECRET
      ) {
        response.end(JSON.stringify({ ok: false, error: "invalid_code" }));
        return;
      }
      const channelId = devSlackChannelId(pending.channel);
      const hook = `/slack/hooks/${SLACK_WORKSPACE.id}/${channelId}/${randomBytes(12).toString("hex")}`;
      slackHooks.set(hook, pending.channel);
      response.end(
        JSON.stringify({
          ok: true,
          access_token: `xoxb-${randomBytes(12).toString("hex")}`,
          token_type: "bot",
          scope: "incoming-webhook",
          team: SLACK_WORKSPACE,
          incoming_webhook: {
            channel: pending.channel,
            channel_id: channelId,
            configuration_url: `${issuer}/slack`,
            url: `${issuer}${hook}`,
          },
        }),
      );
      return;
    }
    if (request.method === "POST" && url.pathname.startsWith("/slack/hooks/")) {
      const channel = slackHooks.get(url.pathname);
      const text = await body(request);
      // A webhook answers `ok`, or its error's code as the body.
      if (channel === undefined) {
        response.writeHead(404).end("no_service");
        return;
      }
      if (channel === "#archived") {
        response.writeHead(410).end("channel_is_archived");
        return;
      }
      const payload: unknown = JSON.parse(text);
      slackPosts.push({ channelId: devSlackChannelId(channel), channel, payload });
      response.writeHead(200).end("ok");
      return;
    }
    if (request.method === "GET" && url.pathname === "/slack") {
      response.writeHead(200, { "content-type": "text/html; charset=utf-8" });
      response.end(slackPostsPage(slackPosts));
      return;
    }
    if (request.method === "POST" && url.pathname === "/token") {
      const form = new URLSearchParams(await body(request));
      const pending = codes.get(form.get("code") ?? "");
      codes.delete(form.get("code") ?? "");
      const verifier = form.get("code_verifier") ?? "";
      const challenge = createHash("sha256").update(verifier).digest("base64url");
      if (
        pending === undefined ||
        pending.clientId !== form.get("client_id") ||
        pending.redirectUri !== form.get("redirect_uri") ||
        pending.codeChallenge !== challenge ||
        form.get("client_secret") !== CLIENT_SECRET
      ) {
        response.writeHead(400, { "content-type": "application/json" });
        response.end(JSON.stringify({ error: "invalid_grant" }));
        return;
      }
      const segment = (value: unknown) => Buffer.from(JSON.stringify(value)).toString("base64url");
      const claims = {
        iss: issuer,
        aud: pending.clientId,
        exp: Math.floor(Date.now() / 1000) + 3600,
        sub: devSubject(pending.email),
        email: pending.email,
        email_verified: true,
        name: pending.name,
        hd: devHostedDomain(pending.email),
      };
      response.writeHead(200, { "content-type": "application/json" });
      response.end(JSON.stringify({ id_token: `${segment({ alg: "none" })}.${segment(claims)}.` }));
      return;
    }
    response.writeHead(404).end();
  }

  return {
    origin: issuer,
    slackPosts: () => [...slackPosts],
    async close() {
      server.closeAllConnections();
      await new Promise<void>((resolve) => server.close(() => resolve()));
    },
  };
}

/**
 * Issues a code for the person a chooser's form named, for the request its hidden fields carried
 * on, and returns where to send them back with it.
 */
function choose(query: URLSearchParams, issued: Map<string, Pending>): string {
  const email = (query.get("email") ?? "").trim().toLowerCase();
  const redirectUri = query.get("redirect_uri") ?? "";
  const code = randomBytes(16).toString("hex");
  issued.set(code, {
    email,
    name: (query.get("name") ?? "").trim() || email.split("@")[0] || email,
    clientId: query.get("client_id") ?? "",
    redirectUri,
    codeChallenge: query.get("code_challenge") ?? "",
  });
  const back = new URL(redirectUri);
  back.searchParams.set("code", code);
  back.searchParams.set("state", query.get("state") ?? "");
  return back.href;
}

async function body(request: IncomingMessage): Promise<string> {
  request.setEncoding("utf8");
  let text = "";
  for await (const chunk of request) text += String(chunk);
  return text;
}

const escape = (text: string) =>
  text.replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll('"', "&quot;");

/** What a chooser page is a stand-in for: where its forms go, and what it says. */
interface ChooserPage {
  readonly action: string;
  readonly title: string;
  readonly provider: string;
}

const GOOGLE_PAGE: ChooserPage = {
  action: "/choose",
  title: "Development sign-in",
  provider: "Google",
};
const GITHUB_PAGE: ChooserPage = {
  action: "/login/oauth/choose",
  title: "Development GitHub sign-in",
  provider: "GitHub",
};

/** The page that asks who to sign in as, carrying the request on in hidden fields. */
function chooser(
  query: URLSearchParams,
  people: ReadonlyArray<DevPerson>,
  page: ChooserPage,
): string {
  const hidden = ["client_id", "redirect_uri", "state", "code_challenge"]
    .map((name) => `<input type="hidden" name="${name}" value="${escape(query.get(name) ?? "")}">`)
    .join("");
  const buttons = people
    .map(
      (person) =>
        `<form action="${page.action}">${hidden}<input type="hidden" name="email" value="${escape(person.email)}"><input type="hidden" name="name" value="${escape(person.name)}"><button>${escape(person.name)} · ${escape(person.email)}</button></form>`,
    )
    .join("");
  return `<!doctype html><html lang="en"><head><meta charset="utf-8"><title>${page.title}</title>
<style>body{font:15px/1.5 system-ui,sans-serif;max-width:30rem;margin:10vh auto;padding:0 1rem}button{display:block;margin:.5rem 0;padding:.5rem .75rem;font:inherit;cursor:pointer}input[type=email],input[type=text]{font:inherit;padding:.4rem;margin-right:.5rem}</style>
</head><body><h1>Sign in as</h1><p>A stand-in for ${page.provider}, for development. Anyone may sign in; Tidegate admits only the people an organization added${page === GITHUB_PAGE ? ", by GitHub only those added by this account's username (the email's local part) or who linked it" : ""}.</p>
${buttons}
<form action="${page.action}">${hidden}<input type="email" name="email" placeholder="someone@example.test" required aria-label="Email"><input type="text" name="name" placeholder="Name" aria-label="Name"><button>Sign in</button></form>
</body></html>`;
}

/** The page that asks which channel to add, as Slack's does, carrying the request on. */
function slackChooser(query: URLSearchParams): string {
  const hidden = ["client_id", "redirect_uri", "state"]
    .map((name) => `<input type="hidden" name="${name}" value="${escape(query.get(name) ?? "")}">`)
    .join("");
  const action = "/slack/oauth/v2/choose";
  const buttons = SLACK_CHANNELS.map(
    (channel) =>
      `<form action="${action}">${hidden}<input type="hidden" name="channel" value="${escape(channel)}"><button>${escape(channel)}</button></form>`,
  ).join("");
  return `<!doctype html><html lang="en"><head><meta charset="utf-8"><title>Development Slack</title>
<style>body{font:15px/1.5 system-ui,sans-serif;max-width:30rem;margin:10vh auto;padding:0 1rem}button{display:block;margin:.5rem 0;padding:.5rem .75rem;font:inherit;cursor:pointer}input[type=text]{font:inherit;padding:.4rem;margin-right:.5rem}</style>
</head><body><h1>Post to which channel?</h1><p>A stand-in for Slack, for development, in the ${escape(SLACK_WORKSPACE.name)} workspace. What Tidegate posts is shown at <a href="/slack">/slack</a>. <code>#archived</code> answers every post as an archived channel.</p>
${buttons}
<form action="${action}">${hidden}<input type="text" name="channel" placeholder="#channel" required aria-label="Channel"><button>Allow</button></form>
<form action="${action}">${hidden}<input type="hidden" name="cancel" value="1"><button>Cancel</button></form>
</body></html>`;
}

/** The page of what the webhooks were posted, newest first. */
function slackPostsPage(posts: ReadonlyArray<SlackPost>): string {
  const items = [...posts]
    .reverse()
    .map((post) => {
      const { payload } = post;
      const text =
        typeof payload === "object" && payload !== null && "text" in payload
          ? payload.text
          : undefined;
      const shown = typeof text === "string" ? text : JSON.stringify(payload);
      return `<li><strong>${escape(post.channel)}</strong><pre>${escape(shown)}</pre></li>`;
    })
    .join("");
  return `<!doctype html><html lang="en"><head><meta charset="utf-8"><title>Development Slack posts</title>
<style>body{font:15px/1.5 system-ui,sans-serif;max-width:48rem;margin:5vh auto;padding:0 1rem}pre{white-space:pre-wrap;background:#f4f4f5;padding:.75rem;border-radius:6px}li{list-style:none;margin:1rem 0}</style>
</head><body><h1>Posted to Slack</h1>${items || "<p>Nothing yet.</p>"}</body></html>`;
}

/** The organization `pnpm dev` signs people in to, and its admin and member. */
export const DEVELOPMENT = {
  organization: { id: "org_default", name: "Development" },
  admin: { email: "admin@example.test", name: "Ada Admin" },
  member: { email: "member@example.test", name: "Max Member" },
} as const;

if (import.meta.main) {
  const port = Number(process.env["PORT"]);
  if (!Number.isInteger(port) || port <= 0)
    throw new Error(
      "PORT is unset. `pnpm dev` runs the stand-in for Google with eph, on a port of its own.",
    );
  const identity = await startDevIdentity([DEVELOPMENT.admin, DEVELOPMENT.member], port);
  console.log(`The stand-in for Google, GitHub, and Slack is serving on ${identity.origin}`);
}
