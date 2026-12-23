import { describe, expect, it } from "@effect/vitest";
import { Effect, Schema } from "effect";
import { FetchHttpClient, HttpClient, HttpClientRequest } from "effect/http";
import { HttpApiClient, HttpApiMiddleware, OpenApi } from "effect/http-api";
import { createHash, randomBytes } from "node:crypto";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import pg from "pg";
import { afterAll, beforeAll, inject } from "vitest";
import {
  type DevIdentity,
  devGitHubEmail,
  devSlackChannelId,
  startDevIdentity,
} from "../tools/dev-identity.ts";
import { freePort, launchServer, startServer } from "../tools/tidegate-server.ts";
import { Authentication, type AuthorizationRequest, TidegateApi } from "./api.ts";
import { GUIDE, guidePage, SUPPORT_EMAIL, SUPPORT_URL } from "./guide.ts";
import {
  AppDefinition,
  AppId,
  NewBudgetFields,
  BudgetId,
  ChannelPosts,
  CreatedKey,
  DEFAULT_ALERTS,
  DEFAULT_ENVIRONMENT,
  EnvironmentId,
  GitHubId,
  KeyId,
  KeyRequest,
  LinkStart,
  MemberRequest,
  MeterDefinition,
  MeterId,
  PersonId,
  Price,
  Quantity,
  ReserveRequest,
  SettleRequest,
  SlackChannelId,
  SlackInstallStart,
  SlackWorkspaceId,
  SpendQuery,
  TenantId,
} from "./model.ts";

/**
 * The contract suite: Tidegate's server, as its binary serves it (`tidegate serve`, run as a
 * child process; `tools/test-database.ts` builds it), over the suite's own Postgres database,
 * serving a stand-in for the web app's build, driven by the client the web app is built from
 * (`src/api.ts` and `src/model.ts`), so every response is decoded as the web app decodes it.
 * People sign in through a stand-in for Google (`tools/dev-identity.ts`), and agents through
 * Tidegate's own OAuth server. Only what the API refuses to do is set up in SQL: organizations
 * with fixed people in them, and changes to memberships that its rules forbid.
 */

let url = "";
let pool: pg.Pool;
let identity: DevIdentity;

beforeAll(async () => {
  pool = new pg.Pool({ connectionString: inject("databaseUrl"), max: 2 });
  identity = await startDevIdentity([]);
});

afterAll(async () => {
  await identity.close();
  await pool.end();
});

/**
 * Starts the server's binary on `port`, with `env` over its environment, serving a stand-in for
 * the web app's build, and waits until it is ready; resolves to how to stop it, which also checks
 * that it stopped cleanly.
 */
async function start(
  port: number,
  env: Readonly<Record<string, string>> = {},
): Promise<() => Promise<void>> {
  const client = await clientBuild();
  const server = await startServer({
    bin: inject("tidegateBin"),
    databaseUrl: inject("databaseUrl"),
    port,
    origin: `http://127.0.0.1:${port}`,
    identity,
    clientDir: client,
    env,
  }).catch(async (error: unknown) => {
    await rm(client, { recursive: true, force: true });
    throw error;
  });
  return async () => {
    const { exit, output } = await server.stop();
    await rm(client, { recursive: true, force: true });
    expect(exit, output).toEqual({ code: 0, signal: null });
  };
}

/** A stand-in for the web app's build, in a directory of its own: its page, which every page of
 * the app loads. */
async function clientBuild(): Promise<string> {
  const client = await mkdtemp(join(tmpdir(), "tidegate-client-"));
  await writeFile(
    join(client, "index.html"),
    '<!doctype html>\n<html>\n  <head>\n    <title>Tidegate</title>\n  </head>\n  <body>\n    <div id="root"></div>\n  </body>\n</html>\n',
  );
  return client;
}

/** A client that sends `token` as its bearer token, or none, to the server at `baseUrl`. */
const clientWith = (token?: string, baseUrl = url) =>
  HttpApiClient.make(TidegateApi, { baseUrl }).pipe(
    Effect.provide(
      HttpApiMiddleware.layerClient(Authentication, ({ next, request }) =>
        next(token === undefined ? request : HttpClientRequest.bearerToken(request, token)),
      ),
    ),
  );

/** The people every test organization has: its admin, and a member who only reads. */
const ADMIN = Schema.decodeUnknownSync(PersonId)("user_admin");
const MEMBER = Schema.decodeUnknownSync(PersonId)("user_member");

/** The email of each test person, as `newOrganization` adds them. */
const emails = { admin: "admin@example.test", member: "member@example.test" } as const;
const names = new Map<string, string>([
  [emails.admin, "Ada Admin"],
  [emails.member, "Max Member"],
]);

/**
 * An organization no test has used, with `ADMIN` and `MEMBER` in it, made in SQL: the API makes
 * an organization only with a new id and a person of its own, and other tests read these fixed
 * people's ids.
 */
async function newOrganization(): Promise<TenantId> {
  const id = Schema.decodeUnknownSync(TenantId)(`org_test${randomBytes(12).toString("hex")}`);
  // One admin, and no history yet: the organization's own counts of both.
  await pool.query("INSERT INTO tenants (id, name, admins, last_change) VALUES ($1, $2, 1, 0)", [
    id,
    "Test",
  ]);
  for (const [person, role] of [
    [ADMIN, "admin"],
    [MEMBER, "member"],
  ] as const) {
    await pool.query(
      `INSERT INTO people (id, email, name, created_at) VALUES ($1, $2, $3, 0)
       ON CONFLICT DO NOTHING`,
      [person, emails[role], names.get(emails[role])],
    );
    await pool.query("INSERT INTO memberships (tenant_id, person_id, role) VALUES ($1, $2, $3)", [
      id,
      person,
      role,
    ]);
  }
  return id;
}

/** A new organization of the test's own, whose admin is `ADMIN` and whose member is `MEMBER`. */
const organization: Effect.Effect<TenantId> = Effect.promise(newOrganization);

/** An organization the test people are not in. */
async function newOrganizationWithout(): Promise<TenantId> {
  const tenant = await newOrganization();
  await pool.query("DELETE FROM memberships WHERE tenant_id = $1", [tenant]);
  return tenant;
}

/** A session for `email`, signed in through the stand-in for Google, as a browser signs in. */
async function sessionFor(email: string): Promise<string> {
  const { page } = await signInThroughGoogle(email);
  const { token } = await keptByPage(page);
  if (token === undefined) throw new Error(`${email} was not signed in`);
  return token;
}

/** A session for one of the test organizations' people. */
const signIn = (who: "admin" | "member"): Promise<string> => sessionFor(emails[who]);
const session = (who: "admin" | "member") => Effect.promise(() => signIn(who));

/** Registers an agent with Tidegate's OAuth server; resolves to its client id. */
async function registerAgent(redirectUris: ReadonlyArray<string>): Promise<string> {
  const response = await fetch(`${url}/oauth/register`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ client_name: "Test agent", redirect_uris: redirectUris }),
  });
  expect(response.status).toBe(201);
  return Schema.decodeUnknownSync(Schema.Struct({ client_id: Schema.String }))(
    await response.json(),
  ).client_id;
}

/** The code the consent page gives an agent when the person behind `token` lets it in. */
async function allow(
  token: string,
  request: AuthorizationRequest,
  organization: TenantId,
): Promise<string> {
  const person = await clientWithPromise(token);
  const decided = await Effect.runPromise(
    person.account
      .decideAuthorization({ payload: { request, decision: { _tag: "Allow", organization } } })
      .pipe(Effect.provide(FetchHttpClient.layer)),
  );
  if (decided._tag !== "Redirect") throw new Error(decided._tag);
  return new URL(decided.to).searchParams.get("code") ?? "";
}

/** An agent signed in for `who` in `tenant`, through the consent page and the token endpoint. */
async function accessToken(who: "admin" | "member", tenant: TenantId): Promise<string> {
  return (await agentTokens(who, tenant)).access;
}

/** An agent signed in as `accessToken` signs one in: its client id, and both its tokens. */
async function agentTokens(
  who: "admin" | "member",
  tenant: TenantId,
): Promise<{ clientId: string; access: string; refresh: string }> {
  const redirectUri = "http://localhost/callback";
  const clientId = await registerAgent([redirectUri]);
  const { verifier, challenge } = pkce();
  const code = await allow(
    await signIn(who),
    {
      clientId,
      redirectUri,
      responseType: "code",
      codeChallenge: challenge,
      codeChallengeMethod: "S256",
      state: "s",
      resource: `${url}/mcp`,
    },
    tenant,
  );
  const response = await tokenRequest({
    grant_type: "authorization_code",
    code,
    client_id: clientId,
    redirect_uri: redirectUri,
    code_verifier: verifier,
  });
  expect(response.status).toBe(200);
  const tokens = Schema.decodeUnknownSync(
    Schema.Struct({ access_token: Schema.String, refresh_token: Schema.String }),
  )(await response.json());
  return { clientId, access: tokens.access_token, refresh: tokens.refresh_token };
}

/** The sentence an error envelope carries, saying what went wrong. */
const messageOf = (envelope: unknown): string =>
  Schema.decodeUnknownSync(Schema.Struct({ message: Schema.String }))(envelope).message;

/**
 * An error envelope's tag and fields, apart from its `message`, which every envelope carries
 * beside them (checked here), and whose wording the tests leave to the server.
 */
function fieldsOf(envelope: unknown): Readonly<Record<string, unknown>> {
  messageOf(envelope);
  const { message: _message, ...fields } = Schema.decodeUnknownSync(
    Schema.Record(Schema.String, Schema.Unknown),
  )(envelope);
  return fields;
}

/** The tests of the API and the web app's pages. */
function servesTheApp() {
  it.live("serves the API to a client built from its definition", () =>
    Effect.gen(function* () {
      const client = yield* clientWith();
      yield* client.health();
    }).pipe(Effect.provide(FetchHttpClient.layer)),
  );

  it.live("loads the browser app on its own pages, and the API on the API's", () =>
    Effect.gen(function* () {
      // What a browser sends when it loads a page, which the app's fallback answers.
      const visit = (path: string) =>
        HttpClient.get(`${url}${path}`, {
          headers: { accept: "text/html", "sec-fetch-mode": "navigate" },
        });
      // The root is the app's too: it sends a person on to their first page.
      for (const path of ["/", "/budgets", "/keys", "/no-such-page"]) {
        const response = yield* visit(path);
        expect(response.status).toBe(200);
        expect(yield* response.text).toContain('<div id="root"></div>');
      }
      const spec = yield* visit("/openapi.json");
      expect(spec.headers["content-type"]).toMatch(/^application\/json/);
      expect((yield* visit("/tenants/org_visit/budgets")).status).toBe(401);
    }).pipe(Effect.provide(FetchHttpClient.layer)),
  );

  it("points the OpenAPI document to the guide, as the API's definition does", async () => {
    const externalDocsOf = (document: unknown) =>
      Schema.decodeUnknownSync(
        Schema.Struct({
          externalDocs: Schema.Struct({ url: Schema.String, description: Schema.String }),
        }),
      )(document).externalDocs;
    const served = externalDocsOf(await (await fetch(`${url}/openapi.json`)).json());
    expect(served).toEqual({ url: GUIDE, description: "Tidegate's user guide" });
    expect(externalDocsOf(OpenApi.fromApi(TidegateApi))).toEqual(served);
  });

  it("sends the guide's old addresses on to Attune's site", async () => {
    const moved = async (path: string) => {
      const response = await fetch(`${url}${path}`, { redirect: "manual" });
      return [response.status, response.headers.get("location")];
    };
    expect(await moved("/guide")).toEqual([301, GUIDE]);
    expect(await moved("/guide/budgets.md")).toEqual([301, `${GUIDE}/budgets.md`]);
    expect(await moved("/guide/introduction.md")).toEqual([301, `${GUIDE}/_index.md`]);
    // The web app's router, for a navigation inside an app already loaded, sends each the same way.
    for (const page of ["budgets", "budgets.md", "introduction", "introduction.md"]) {
      expect(await moved(`/guide/${page}`)).toEqual([301, guidePage(page)]);
    }
  });

  it.live("refuses a spend report too large to answer", () =>
    Effect.gen(function* () {
      const tenant = yield* organization;
      const member = yield* clientWith(yield* session("member"));
      // Label keys that take more than a report may, 16 on each reservation, made in SQL.
      yield* Effect.promise(() =>
        pool.query(
          `INSERT INTO reservations (tenant_id, id, environment, labels, reserved_at)
           SELECT $1, n::text, 'production',
                  (SELECT jsonb_object_agg(rpad(n || '-' || k, 64, 'x'), 'v')
                   FROM generate_series(1, 16) k WHERE n > 0),
                  1
           FROM generate_series(1, 6554) n`,
          [tenant],
        ),
      );
      const query = SpendQuery.make({ boundaries: [0, 2], filter: {}, groupBy: [] });
      const refused = yield* member.tenant
        .spend({ params: { tenant }, payload: query })
        .pipe(Effect.flip);
      expect(refused).toMatchObject({ _tag: "SpendReportTooLarge", maxBytes: 32 * 1024 * 1024 });
    }).pipe(Effect.provide(FetchHttpClient.layer)),
  );

  it.live("runs a tenant's keys, meters, prices, budgets, and spend", () =>
    Effect.gen(function* () {
      const params = { tenant: yield* organization };
      const admin = yield* clientWith(yield* session("admin"));
      const member = yield* clientWith(yield* session("member"));

      // An admin creates a key for each service; each secret is shown once.
      const managerKey = yield* admin.tenant.createKey({
        params,
        payload: KeyRequest.make({
          name: "deploy",
          role: "manager",
          app: null,
          environment: DEFAULT_ENVIRONMENT,
        }),
      });
      const spenderKey = yield* admin.tenant.createKey({
        params,
        payload: KeyRequest.make({
          name: "summarizer",
          role: "spender",
          app: null,
          environment: DEFAULT_ENVIRONMENT,
        }),
      });
      expect(spenderKey.secret).toMatch(/^tg_[A-Za-z0-9_-]{43}$/);
      const manager = yield* clientWith(managerKey.secret);
      const spender = yield* clientWith(spenderKey.secret);

      // A manager key defines what to limit.
      yield* manager.tenant.defineMeter({
        params,
        payload: MeterDefinition.make({ id: "tokens", vendor: "openai", vendorMeter: "tokens" }),
      });
      // $2.50 per million tokens, from the start; a price set by mistake is removed.
      const tokens = MeterId.make("tokens");
      yield* manager.tenant.setPrice({
        params,
        payload: Price.make({
          meter: tokens,
          startsAt: 0,
          microdollars: 2_500_000,
          units: 1e6,
          tiers: null,
        }),
      });
      const mistake = Date.parse("2100-01-01T00:00Z");
      yield* admin.tenant.setPrice({
        params,
        payload: Price.make({
          meter: tokens,
          startsAt: mistake,
          microdollars: 1,
          units: 1,
          tiers: null,
        }),
      });
      yield* admin.tenant.removePrice({ params: { ...params, meter: tokens, startsAt: mistake } });
      expect(yield* member.tenant.prices({ params })).toEqual([
        {
          meter: "tokens",
          startsAt: 0,
          microdollars: 2_500_000,
          units: 1e6,
          tiers: null,
          listPrice: false,
        },
      ]);
      const defined = yield* manager.tenant.defineBudget({
        params,
        payload: NewBudgetFields.make({
          id: BudgetId.make("daily"),
          meters: [tokens],
          unit: "units",
          limit: Quantity.make(1000),
          app: null,
          environment: null,
          labels: {},
          splitBy: [],
          window: { length: { _tag: "Duration", milliseconds: 24 * 60 * 60 * 1000 }, anchor: 0 },
        }),
      });
      expect(defined).toMatchObject({ spend: [], splits: 0 });

      // A spender key reserves and settles; a denial names the budget.
      const reserve = (id: string, tokens: number) =>
        spender.tenant.reserve({
          params,
          payload: ReserveRequest.make({
            id,
            quantities: { tokens: Quantity.make(tokens) },
            labels: {},
          }),
        });
      expect(yield* reserve("r1", 600)).toMatchObject({ id: "r1" });
      expect(yield* reserve("r2", 500).pipe(Effect.flip)).toMatchObject({
        _tag: "Denied",
        budget: "daily",
        limit: 1000,
        spent: 600,
        requested: 500,
      });
      yield* spender.tenant.settle({
        params,
        payload: SettleRequest.make({ id: "r1", quantities: { tokens: Quantity.make(300) } }),
      });
      expect(yield* reserve("r2", 500)).toMatchObject({ id: "r2" });

      // A spender key cannot define, and a member only reads.
      expect(
        yield* spender.tenant
          .setBudgetStatus({
            params: { ...params, id: defined.definition.id },
            payload: { status: "frozen" },
          })
          .pipe(Effect.flip),
      ).toMatchObject({ _tag: "Forbidden" });
      const [budget] = yield* member.tenant.budgets({ params });
      expect(budget?.limitMicrodollars).toBe(2500);
      expect(budget?.spend).toEqual([
        { split: {}, quantity: 800, microdollars: 2000, unpriced: 0 },
      ]);
      expect(budget).toMatchObject({
        splits: 1,
        total: { quantity: 800, microdollars: 2000, unpriced: 0 },
      });
      // The same spend, added up by app over any range: here, one period to an hour from now.
      expect(
        yield* member.tenant.spend({
          params,
          payload: SpendQuery.make({
            boundaries: [0, Date.now() + 60 * 60 * 1000],
            filter: {},
            groupBy: [{ _tag: "App" }],
          }),
        }),
      ).toEqual({
        rows: [
          {
            group: [null],
            period: 0,
            meter: "tokens",
            quantity: 800,
            microdollars: 2000,
            unpriced: 0,
          },
        ],
        labelKeys: [],
        keptSince: null,
      });
      // Nothing has been purged, so the organization's kept spend starts nowhere.
      expect(yield* member.tenant.retention({ params })).toEqual({ keptSince: null });
      expect(
        yield* member.tenant
          .createKey({
            params,
            payload: KeyRequest.make({
              name: "mine",
              role: "manager",
              app: null,
              environment: DEFAULT_ENVIRONMENT,
            }),
          })
          .pipe(Effect.flip),
      ).toMatchObject({ _tag: "Forbidden" });
      const keys = yield* member.tenant.keys({ params });
      expect(keys.map((key) => [key.name, key.role])).toEqual([
        ["deploy", "manager"],
        ["summarizer", "spender"],
      ]);
      expect(JSON.stringify(keys)).not.toContain(spenderKey.secret);

      // A revoked key authenticates nothing.
      yield* admin.tenant.revokeKey({ params: { ...params, id: KeyId.make(spenderKey.key.id) } });
      expect(yield* reserve("r3", 1).pipe(Effect.flip)).toMatchObject({ _tag: "Unauthorized" });

      // Every change is in the history, newest first, with who made it.
      const history = yield* member.tenant.history({ params, query: {} });
      expect(history.entries.map((entry) => [entry.change._tag, entry.actor])).toEqual([
        ["KeyRevoked", { _tag: "Person", user: "user_admin" }],
        ["BudgetDefined", { _tag: "Key", key: managerKey.key.id }],
        ["PriceRemoved", { _tag: "Person", user: "user_admin" }],
        ["PriceSet", { _tag: "Person", user: "user_admin" }],
        ["PriceSet", { _tag: "Key", key: managerKey.key.id }],
        ["MeterDefined", { _tag: "Key", key: managerKey.key.id }],
        ["KeyCreated", { _tag: "Person", user: "user_admin" }],
        ["KeyCreated", { _tag: "Person", user: "user_admin" }],
      ]);
      expect(history.next).toBeNull();
    }).pipe(Effect.provide(FetchHttpClient.layer)),
  );

  it.live("names budgets, chooses the id of one defined by its name, and renames them", () =>
    Effect.gen(function* () {
      const tenant = yield* organization;
      const params = { tenant };
      const admin = yield* clientWith(yield* session("admin"));
      const member = yield* clientWith(yield* session("member"));
      yield* admin.tenant.defineMeter({
        params,
        payload: MeterDefinition.make({ id: "tokens", vendor: "openai", vendorMeter: "tokens" }),
      });
      const scope = {
        meters: [MeterId.make("tokens")],
        unit: "units" as const,
        limit: Quantity.make(1000),
        app: null,
        environment: null,
        labels: {},
        splitBy: [],
        window: { length: { _tag: "Duration" as const, milliseconds: DAY_MS }, anchor: 0 },
      };

      // Defined by its name alone, it gets an id Tidegate chooses; by its id alone, its id is its
      // name.
      const named = yield* admin.tenant.defineBudget({
        params,
        payload: NewBudgetFields.make({ name: "Tokens – daily", ...scope }),
      });
      expect(named.definition.id).toMatch(/^bgt_[0-9a-z]{10}$/);
      expect(named.definition.name).toBe("Tokens – daily");
      const byId = yield* tokensBudget(admin, tenant, "weekly", 7 * DAY_MS);
      expect(byId.definition.name).toBe("weekly");
      // The same request again finds it, by its name in any case; another is refused.
      const again = yield* admin.tenant.defineBudget({
        params,
        payload: NewBudgetFields.make({ name: "TOKENS – DAILY", ...scope }),
      });
      expect(again.definition.id).toBe(named.definition.id);
      expect(
        yield* admin.tenant
          .defineBudget({
            params,
            payload: NewBudgetFields.make({
              name: "tokens – daily",
              ...scope,
              limit: Quantity.make(5),
            }),
          })
          .pipe(Effect.flip),
      ).toMatchObject({
        // The name as the budget has it.
        _tag: "BudgetNameTaken",
        name: "Tokens – daily",
        budget: named.definition.id,
      });

      // Renamed, it keeps its id; a name another budget in effect has is refused.
      const id = named.definition.id;
      const renamed = yield* admin.tenant.renameBudget({
        params: { ...params, id },
        payload: { name: "Tokens – each day" },
      });
      expect(renamed.definition).toMatchObject({ id, name: "Tokens – each day" });
      expect(
        yield* admin.tenant
          .renameBudget({ params: { ...params, id }, payload: { name: "Weekly" } })
          .pipe(Effect.flip),
      ).toMatchObject({ _tag: "BudgetNameTaken", name: "weekly", budget: "weekly" });
      expect(
        yield* member.tenant
          .renameBudget({ params: { ...params, id }, payload: { name: "Mine" } })
          .pipe(Effect.flip),
      ).toMatchObject({ _tag: "Forbidden" });
      const history = yield* member.tenant.history({ params, query: {} });
      expect(history.entries[0]?.change).toEqual({
        _tag: "BudgetRenamed",
        budget: id,
        before: "Tokens – daily",
        after: "Tokens – each day",
      });

      // Archived, its name is free; it can't come back while another budget has it.
      yield* admin.tenant.setBudgetStatus({
        params: { ...params, id: BudgetId.make("weekly") },
        payload: { status: "archived" },
      });
      const successor = yield* admin.tenant.defineBudget({
        params,
        payload: NewBudgetFields.make({ name: "Weekly", ...scope }),
      });
      expect(successor.definition.id).not.toBe("weekly");
      expect(
        yield* admin.tenant
          .setBudgetStatus({
            params: { ...params, id: BudgetId.make("weekly") },
            payload: { status: "active" },
          })
          .pipe(Effect.flip),
      ).toMatchObject({ _tag: "BudgetNameTaken", name: "Weekly", budget: successor.definition.id });
    }).pipe(Effect.provide(FetchHttpClient.layer)),
  );

  it.live("removes a meter with its budgets and prices, but not one a reservation charged", () =>
    Effect.gen(function* () {
      const params = { tenant: yield* organization };
      const adminToken = yield* session("admin");
      const admin = yield* clientWith(adminToken);
      const member = yield* clientWith(yield* session("member"));
      const managerKey = yield* admin.tenant.createKey({
        params,
        payload: KeyRequest.make({
          name: "deploy",
          role: "manager",
          app: null,
          environment: DEFAULT_ENVIRONMENT,
        }),
      });
      const manager = yield* clientWith(managerKey.secret);
      const define = (id: string) =>
        manager.tenant.defineMeter({
          params,
          payload: MeterDefinition.make({ id, vendor: "openai", vendorMeter: id }),
        });
      const tokens = MeterId.make("tokens");
      const calls = MeterId.make("calls");
      yield* define("tokens");
      yield* define("calls");
      yield* manager.tenant.setPrice({
        params,
        payload: Price.make({ meter: tokens, startsAt: 0, microdollars: 1, units: 1, tiers: null }),
      });
      yield* manager.tenant.defineBudget({
        params,
        payload: NewBudgetFields.make({
          id: BudgetId.make("daily"),
          meters: [tokens],
          unit: "units",
          limit: Quantity.make(1000),
          app: null,
          environment: null,
          labels: {},
          splitBy: [],
          window: { length: { _tag: "Duration", milliseconds: 24 * 60 * 60 * 1000 }, anchor: 0 },
        }),
      });
      yield* manager.tenant.reserve({
        params,
        payload: ReserveRequest.make({
          id: "r1",
          quantities: { calls: Quantity.make(1) },
          labels: {},
        }),
      });

      // A member only reads; a meter a reservation charged stays, and says why.
      expect(
        yield* member.tenant.removeMeter({ params: { ...params, id: tokens } }).pipe(Effect.flip),
      ).toMatchObject({ _tag: "Forbidden" });
      const refusal = yield* HttpClient.execute(
        HttpClientRequest.delete(`${url}/tenants/${params.tenant}/meters/calls`).pipe(
          HttpClientRequest.bearerToken(adminToken),
        ),
      );
      expect(refusal.status).toBe(409);
      expect(fieldsOf(yield* refusal.json)).toEqual({
        _tag: "MeterHasSpend",
        id: "calls",
      });

      yield* admin.tenant.removeMeter({ params: { ...params, id: tokens } });
      expect(
        yield* admin.tenant.removeMeter({ params: { ...params, id: tokens } }).pipe(Effect.flip),
      ).toMatchObject({ _tag: "MeterNotFound", id: "tokens" });
      expect((yield* member.tenant.meters({ params })).map((each) => each.id)).toEqual([calls]);
      expect(yield* member.tenant.budgets({ params })).toEqual([]);
      expect(yield* member.tenant.prices({ params })).toEqual([]);
      const history = yield* member.tenant.history({ params, query: {} });
      expect(history.entries.slice(0, 3).map((entry) => entry.change._tag)).toEqual([
        "MeterRemoved",
        "PriceRemoved",
        "BudgetRemoved",
      ]);
    }).pipe(Effect.provide(FetchHttpClient.layer)),
  );

  it.live("caps a vendor's meters together in dollars, and refuses what it can't price", () =>
    Effect.gen(function* () {
      const params = { tenant: yield* organization };
      const adminToken = yield* session("admin");
      const admin = yield* clientWith(adminToken);
      const input = MeterId.make("input");
      const output = MeterId.make("output");
      const extra = MeterId.make("extra");
      for (const id of [input, output, extra]) {
        yield* admin.tenant.defineMeter({
          params,
          payload: MeterDefinition.make({ id, vendor: "anthropic", vendorMeter: id }),
        });
      }
      // $3 per million input tokens and $15 per million output tokens.
      for (const [meter, microdollars] of [
        [input, 3_000_000],
        [output, 15_000_000],
      ] as const) {
        yield* admin.tenant.setPrice({
          params,
          payload: Price.make({ meter, startsAt: 0, microdollars, units: 1e6, tiers: null }),
        });
      }
      const budget = (meters: MeterId[]) =>
        NewBudgetFields.make({
          id: BudgetId.make("anthropic-daily"),
          meters,
          unit: "microdollars",
          // $1.
          limit: Quantity.make(1_000_000),
          app: null,
          environment: null,
          labels: {},
          splitBy: [],
          window: { length: { _tag: "Duration", milliseconds: 24 * 60 * 60 * 1000 }, anchor: 0 },
        });
      const post = (path: string, body: unknown) =>
        HttpClient.execute(
          HttpClientRequest.post(`${url}/tenants/${params.tenant}${path}`).pipe(
            HttpClientRequest.bearerToken(adminToken),
            HttpClientRequest.bodyJsonUnsafe(body),
          ),
        );

      // A meter with no price can't be counted in dollars.
      const unpriced = yield* post("/budgets", budget([input, output, extra]));
      expect(unpriced.status).toBe(422);
      expect(fieldsOf(yield* unpriced.json)).toEqual({
        _tag: "UnpricedMeter",
        meter: "extra",
        budget: "anthropic-daily",
      });
      const defined = yield* admin.tenant.defineBudget({
        params,
        payload: budget([output, input]),
      });
      expect(defined.definition).toMatchObject({
        meters: ["input", "output"],
        unit: "microdollars",
      });

      const key = yield* admin.tenant.createKey({
        params,
        payload: KeyRequest.make({
          name: "assistant",
          role: "spender",
          app: null,
          environment: DEFAULT_ENVIRONMENT,
        }),
      });
      const spender = yield* clientWith(key.secret);
      const reserve = (id: string, inputs: number, outputs: number) =>
        spender.tenant.reserve({
          params,
          payload: ReserveRequest.make({
            id,
            quantities: { input: Quantity.make(inputs), output: Quantity.make(outputs) },
            labels: {},
          }),
        });
      // 30¢ of input and 60¢ of output.
      expect(yield* reserve("r1", 100_000, 40_000)).toMatchObject({ id: "r1" });
      // 3¢ and 15¢ more is past the dollar, though either alone is not.
      expect(yield* reserve("r2", 10_000, 10_000).pipe(Effect.flip)).toMatchObject({
        _tag: "Denied",
        budget: "anthropic-daily",
        unit: "microdollars",
        limit: 1_000_000,
        spent: 900_000,
        requested: 180_000,
      });
      const [state] = yield* admin.tenant.budgets({ params });
      expect(state?.spend).toEqual([
        { split: {}, quantity: 900_000, microdollars: 900_000, unpriced: 0 },
      ]);

      // Its meters' first prices stay while it counts them.
      const removal = yield* HttpClient.execute(
        HttpClientRequest.delete(`${url}/tenants/${params.tenant}/prices/input/0`).pipe(
          HttpClientRequest.bearerToken(adminToken),
        ),
      );
      expect(removal.status).toBe(409);
      expect(fieldsOf(yield* removal.json)).toEqual({
        _tag: "PriceInUse",
        meter: "input",
        startsAt: 0,
        budget: "anthropic-daily",
      });

      // Its limit is in micro-dollars, and the history says so.
      yield* admin.tenant.setBudgetLimit({
        params: { ...params, id: defined.definition.id },
        payload: { limit: Quantity.make(2_000_000) },
      });
      const history = yield* admin.tenant.history({ params, query: {} });
      expect(history.entries[0]?.change).toEqual({
        _tag: "LimitChanged",
        budget: "anthropic-daily",
        before: 1_000_000,
        after: 2_000_000,
        unit: "microdollars",
      });
    }).pipe(Effect.provide(FetchHttpClient.layer)),
  );

  it.live("prices a long prompt at its tier's rate, at reserve and again at settle", () =>
    Effect.gen(function* () {
      const params = { tenant: yield* organization };
      const adminToken = yield* session("admin");
      const admin = yield* clientWith(adminToken);
      const input = MeterId.make("input");
      const cache = MeterId.make("cache");
      const output = MeterId.make("output");
      for (const id of [input, cache, output]) {
        yield* admin.tenant.defineMeter({
          params,
          payload: MeterDefinition.make({ id, vendor: "anthropic", vendorMeter: id }),
        });
      }
      // Input at $1 per million, output at $5; five times as much for every token of a request
      // whose prompt, its input and cache together, reaches 100,001.
      const prompt = { over: [input, cache], from: 100_001 };
      for (const [meter, microdollars] of [
        [input, 1_000_000],
        [cache, 100_000],
        [output, 5_000_000],
      ] as const) {
        const price = Price.make({
          meter,
          startsAt: 0,
          microdollars,
          units: 1e6,
          tiers: {
            over: prompt.over,
            steps: [{ from: prompt.from, microdollars: 5 * microdollars, units: 1e6 }],
          },
        });
        expect(yield* admin.tenant.setPrice({ params, payload: price })).toEqual({
          ...price,
          // The server keeps the tiers' meters in id order.
          tiers: { ...price.tiers, over: [cache, input] },
        });
      }
      // Steps out of order are refused before anything is set.
      const refused = yield* HttpClient.execute(
        HttpClientRequest.post(`${url}/tenants/${params.tenant}/prices`).pipe(
          HttpClientRequest.bearerToken(adminToken),
          HttpClientRequest.bodyJsonUnsafe({
            meter: output,
            startsAt: 1,
            microdollars: 1,
            units: 1,
            tiers: {
              over: [input],
              steps: [
                { from: 10, microdollars: 2, units: 1 },
                { from: 5, microdollars: 3, units: 1 },
              ],
            },
          }),
        ),
      );
      expect(refused.status).toBe(400);

      yield* admin.tenant.defineBudget({
        params,
        payload: NewBudgetFields.make({
          id: BudgetId.make("anthropic-daily"),
          meters: [input, cache, output],
          unit: "microdollars",
          limit: Quantity.make(10_000_000),
          app: null,
          environment: null,
          labels: {},
          splitBy: [],
          window: { length: { _tag: "Duration", milliseconds: 24 * 60 * 60 * 1000 }, anchor: 0 },
        }),
      });
      const key = yield* admin.tenant.createKey({
        params,
        payload: KeyRequest.make({
          name: "assistant",
          role: "spender",
          app: null,
          environment: DEFAULT_ENVIRONMENT,
        }),
      });
      const spender = yield* clientWith(key.secret);
      const spent = Effect.map(
        admin.tenant.budgets({ params }),
        ([state]) => state?.spend[0]?.microdollars,
      );

      // Estimated at 90,000 input and 5,000 cache reads, the prompt is short: 9¢ and 0.05¢ of
      // it, and 2¢ of output.
      yield* spender.tenant.reserve({
        params,
        payload: ReserveRequest.make({
          id: "call",
          quantities: {
            input: Quantity.make(90_000),
            cache: Quantity.make(5_000),
            output: Quantity.make(4_000),
          },
          labels: {},
        }),
      });
      expect(yield* spent).toBe(90_000 + 500 + 20_000);
      // It came back at 98,000 and 5,000: 103,000 is long, so every line costs five times as
      // much.
      yield* spender.tenant.settle({
        params,
        payload: SettleRequest.make({
          id: "call",
          quantities: {
            input: Quantity.make(98_000),
            cache: Quantity.make(5_000),
            output: Quantity.make(3_000),
          },
        }),
      });
      expect(yield* spent).toBe(490_000 + 2_500 + 75_000);
    }).pipe(Effect.provide(FetchHttpClient.layer)),
  );

  it.live("attributes each reservation to its key's app, for that app's budgets", () =>
    Effect.gen(function* () {
      const params = { tenant: yield* organization };
      const adminToken = yield* session("admin");
      const admin = yield* clientWith(adminToken);
      const nudge = AppId.make("nudge");
      const day = { _tag: "Duration", milliseconds: 24 * 60 * 60 * 1000 } as const;
      yield* admin.tenant.defineMeter({
        params,
        payload: MeterDefinition.make({ id: "tokens", vendor: "openai", vendorMeter: "tokens" }),
      });

      // A key or a budget can't be for an app until the app is defined.
      const forNudge = KeyRequest.make({
        name: "nudge-api",
        role: "spender",
        app: nudge,
        environment: DEFAULT_ENVIRONMENT,
      });
      expect(
        yield* admin.tenant.createKey({ params, payload: forNudge }).pipe(Effect.flip),
      ).toMatchObject({ _tag: "UnknownApp", app: "nudge" });
      yield* admin.tenant.defineApp({ params, payload: AppDefinition.make({ id: nudge }) });
      const nudgeKey = yield* admin.tenant.createKey({ params, payload: forNudge });
      expect(nudgeKey.key.app).toBe("nudge");
      yield* admin.tenant.defineBudget({
        params,
        payload: NewBudgetFields.make({
          id: BudgetId.make("nudge-daily"),
          meters: [MeterId.make("tokens")],
          unit: "units",
          limit: Quantity.make(100),
          app: nudge,
          environment: null,
          labels: {},
          splitBy: [],
          window: { length: day, anchor: 0 },
        }),
      });
      // A request that names no app, as every request did before apps, is the organization's,
      // and one that names no environment is for every environment, or a key in production.
      const post = (path: string, body: object) =>
        HttpClientRequest.post(`${url}/tenants/${params.tenant}${path}`).pipe(
          HttpClientRequest.bearerToken(adminToken),
          HttpClientRequest.bodyJsonUnsafe(body),
          HttpClient.execute,
          Effect.flatMap((response) => response.json),
        );
      expect(
        // With one `meter`, as clients defined budgets before they could be in micro-dollars.
        yield* post("/budgets", {
          id: "daily",
          meter: "tokens",
          limit: 1000,
          labels: {},
          splitBy: [],
          window: { length: day, anchor: 0 },
        }),
      ).toMatchObject({
        definition: {
          id: "daily",
          meters: ["tokens"],
          unit: "units",
          app: null,
          environment: null,
        },
      });
      const orgKey = yield* post("/keys", { name: "batch", role: "spender" });
      expect(orgKey).toMatchObject({
        key: { name: "batch", app: null, environment: "production" },
      });

      const reserve = (secret: string, id: string, tokens: number) =>
        Effect.gen(function* () {
          const client = yield* clientWith(secret);
          return yield* client.tenant.reserve({
            params,
            payload: ReserveRequest.make({
              id,
              quantities: { tokens: Quantity.make(tokens) },
              labels: {},
            }),
          });
        });
      yield* reserve(nudgeKey.secret, "r1", 80);
      yield* reserve(Schema.decodeUnknownSync(CreatedKey)(orgKey).secret, "r2", 500);
      expect(yield* reserve(nudgeKey.secret, "r3", 21).pipe(Effect.flip)).toMatchObject({
        _tag: "Denied",
        budget: "nudge-daily",
        spent: 80,
      });
      const spent = (yield* admin.tenant.budgets({ params })).map((budget) => [
        budget.definition.id,
        budget.spend.map((row) => row.quantity),
      ]);
      expect(spent).toEqual([
        ["daily", [580]],
        ["nudge-daily", [80]],
      ]);

      // An app with a key, or with spend, stays, and says why.
      expect(yield* admin.tenant.apps({ params })).toEqual([{ id: "nudge" }]);
      const refusal = yield* HttpClient.execute(
        HttpClientRequest.delete(`${url}/tenants/${params.tenant}/apps/nudge`).pipe(
          HttpClientRequest.bearerToken(adminToken),
        ),
      );
      expect(refusal.status).toBe(409);
      expect(fieldsOf(yield* refusal.json)).toEqual({
        _tag: "AppHasSpend",
        id: "nudge",
      });
    }).pipe(Effect.provide(FetchHttpClient.layer)),
  );

  it.live("keeps each environment's spend apart, for its budgets and in reports", () =>
    Effect.gen(function* () {
      const params = { tenant: yield* organization };
      const admin = yield* clientWith(yield* session("admin"));
      const day = { _tag: "Duration", milliseconds: 24 * 60 * 60 * 1000 } as const;
      yield* admin.tenant.defineMeter({
        params,
        payload: MeterDefinition.make({ id: "tokens", vendor: "openai", vendorMeter: "tokens" }),
      });
      const keyIn = (name: string, environment: string) =>
        admin.tenant.createKey({
          params,
          payload: KeyRequest.make({
            name,
            role: "spender",
            app: null,
            environment: EnvironmentId.make(environment),
          }),
        });
      const production = yield* keyIn("api", "production");
      const staging = yield* keyIn("api-staging", "staging");
      expect(staging.key.environment).toBe("staging");
      yield* admin.tenant.defineBudget({
        params,
        payload: NewBudgetFields.make({
          id: BudgetId.make("staging-daily"),
          meters: [MeterId.make("tokens")],
          unit: "units",
          limit: Quantity.make(100),
          app: null,
          environment: EnvironmentId.make("staging"),
          labels: {},
          splitBy: [],
          window: { length: day, anchor: 0 },
        }),
      });

      const reserve = (secret: string, id: string, tokens: number) =>
        Effect.gen(function* () {
          const client = yield* clientWith(secret);
          return yield* client.tenant.reserve({
            params,
            payload: ReserveRequest.make({
              id,
              quantities: { tokens: Quantity.make(tokens) },
              labels: {},
            }),
          });
        });
      yield* reserve(staging.secret, "s1", 90);
      // Production spends past what staging's budget allows; staging's own call is refused.
      yield* reserve(production.secret, "p1", 500);
      expect(yield* reserve(staging.secret, "s2", 11).pipe(Effect.flip)).toMatchObject({
        _tag: "Denied",
        budget: "staging-daily",
        spent: 90,
      });

      expect(yield* admin.tenant.environments({ params })).toEqual(["production", "staging"]);
      const now = Date.now();
      const report = yield* admin.tenant.spend({
        params,
        payload: SpendQuery.make({
          boundaries: [now - 60_000, now + 60_000],
          filter: { environments: [EnvironmentId.make("staging")] },
          groupBy: [{ _tag: "Environment" }],
        }),
      });
      expect(report.rows.map((row) => [row.group, row.quantity])).toEqual([[["staging"], 90]]);
    }).pipe(Effect.provide(FetchHttpClient.layer)),
  );

  it.live("refuses a caller with no credential for the tenant", () =>
    Effect.gen(function* () {
      const params = { tenant: yield* organization };
      const refusal = (token?: string) =>
        Effect.gen(function* () {
          const client = yield* clientWith(token);
          const error = yield* client.tenant.meters({ params }).pipe(Effect.flip);
          return error._tag;
        });
      // Someone Tidegate knows, in no organization: as one is once every organization they were
      // in removed them, which the API leaves no other way to be.
      const outsider = `out${randomBytes(4).toString("hex")}@example.test`;
      yield* Effect.promise(() =>
        pool.query("INSERT INTO people (id, email, created_at) VALUES ($1, $2, 0)", [
          `user_${randomBytes(6).toString("hex")}`,
          outsider,
        ]),
      );
      const outsiderSession = yield* Effect.promise(() => sessionFor(outsider));
      const signedOut = yield* session("member");
      yield* (yield* clientWith(signedOut)).account.signOut();

      expect(yield* refusal()).toBe("Unauthorized");
      expect(yield* refusal("not-a-token")).toBe("Unauthorized");
      expect(yield* refusal(`tg_${"A".repeat(43)}`)).toBe("Unauthorized");
      expect(yield* refusal(`tgs_${"A".repeat(43)}`)).toBe("Unauthorized");
      expect(yield* refusal(signedOut)).toBe("Unauthorized");
      // An agent's token is for the MCP endpoint only.
      expect(yield* refusal(yield* Effect.promise(() => accessToken("admin", params.tenant)))).toBe(
        "Unauthorized",
      );
      // Someone signed in, but not in this organization.
      expect(yield* refusal(outsiderSession)).toBe("Forbidden");
    }).pipe(Effect.provide(FetchHttpClient.layer)),
  );

  it.live("manages an organization's members, keeping an admin, and records each change", () =>
    Effect.gen(function* () {
      const params = { tenant: yield* organization };
      const admin = yield* clientWith(yield* session("admin"));
      const member = yield* clientWith(yield* session("member"));
      const email = `new${randomBytes(4).toString("hex")}@example.test`;

      const added = yield* admin.tenant.addMember({
        params,
        payload: MemberRequest.make({ email, role: "member" }),
      });
      // This server sends no mail, so it mailed no one.
      expect(added).toMatchObject({ email, name: null, role: "member", mailed: false });
      expect((yield* member.tenant.members({ params })).map((each) => each.email)).toEqual([
        "admin@example.test",
        "member@example.test",
        email,
      ]);
      const conflict = yield* admin.tenant
        .addMember({ params, payload: MemberRequest.make({ email, role: "admin" }) })
        .pipe(Effect.flip);
      expect(conflict).toMatchObject({ _tag: "MemberConflict", email });
      const forbidden = yield* member.tenant
        .addMember({ params, payload: MemberRequest.make({ email, role: "member" }) })
        .pipe(Effect.flip);
      expect(forbidden._tag).toBe("Forbidden");
      const last = yield* admin.tenant
        .removeMember({ params: { ...params, person: ADMIN } })
        .pipe(Effect.flip);
      expect(last).toMatchObject({ _tag: "LastAdmin", person: ADMIN });

      expect(
        yield* admin.tenant.setMemberRole({
          params: { ...params, person: added.person },
          payload: { role: "admin" },
        }),
      ).toMatchObject({ role: "admin" });
      yield* admin.tenant.removeMember({ params: { ...params, person: added.person } });
      const history = yield* member.tenant.history({ params, query: {} });
      expect(history.entries.map((entry) => entry.change._tag)).toEqual([
        "MemberRemoved",
        "MemberRoleChanged",
        "MemberAdded",
      ]);
    }).pipe(Effect.provide(FetchHttpClient.layer)),
  );

  it.live("says what each caller may do in an organization", () =>
    Effect.gen(function* () {
      const params = { tenant: yield* organization };
      const admin = yield* clientWith(yield* session("admin"));
      const member = yield* clientWith(yield* session("member"));
      const keyOf = (role: "manager" | "spender") =>
        admin.tenant
          .createKey({
            params,
            payload: KeyRequest.make({
              name: role,
              role,
              app: null,
              environment: DEFAULT_ENVIRONMENT,
            }),
          })
          .pipe(Effect.flatMap((created) => clientWith(created.secret)));
      const manager = yield* keyOf("manager");
      const spender = yield* keyOf("spender");

      expect(yield* admin.tenant.access({ params })).toEqual({
        capabilities: ["read", "define", "audit", "keys", "members", "leave"],
      });
      expect(yield* member.tenant.access({ params })).toEqual({
        capabilities: ["read", "audit", "leave"],
      });
      expect(yield* manager.tenant.access({ params })).toEqual({
        capabilities: ["read", "spend", "define"],
      });
      expect(yield* spender.tenant.access({ params })).toEqual({
        capabilities: ["read", "spend"],
      });
    }).pipe(Effect.provide(FetchHttpClient.layer)),
  );

  it.live("lets any member leave an organization, but its last admin", () =>
    Effect.gen(function* () {
      const params = { tenant: yield* organization };
      const admin = yield* clientWith(yield* session("admin"));
      const member = yield* clientWith(yield* session("member"));

      // Removing someone else still needs an admin; removing oneself doesn't.
      const forbidden = yield* member.tenant
        .removeMember({ params: { ...params, person: ADMIN } })
        .pipe(Effect.flip);
      expect(forbidden._tag).toBe("Forbidden");
      yield* member.tenant.removeMember({ params: { ...params, person: MEMBER } });
      const gone = yield* member.tenant.access({ params }).pipe(Effect.flip);
      expect(gone._tag).toBe("Forbidden");
      const [left] = (yield* admin.tenant.history({ params, query: {} })).entries;
      expect(left).toMatchObject({
        actor: { _tag: "Person", user: MEMBER },
        change: {
          _tag: "MemberRemoved",
          member: { person: MEMBER, email: emails.member, role: "member" },
        },
      });
      const last = yield* admin.tenant
        .removeMember({ params: { ...params, person: ADMIN } })
        .pipe(Effect.flip);
      expect(last).toMatchObject({ _tag: "LastAdmin", person: ADMIN });
    }).pipe(Effect.provide(FetchHttpClient.layer)),
  );
}

/** A response's `set-cookie`, as the browser would send it back. */
const cookieOf = (response: Response) => (response.headers.get("set-cookie") ?? "").split(";")[0];

/**
 * Signs in through the server and the stand-in for Google, as a browser would, as `email`;
 * resolves to the page the callback answered with, and the address the sign-in started from.
 */
async function signInThroughGoogle(email: string, returnTo = "/keys") {
  const started = await fetch(`${url}/auth/sign-in?return_to=${encodeURIComponent(returnTo)}`, {
    redirect: "manual",
  });
  expect(started.status).toBe(302);
  const cookie = cookieOf(started) ?? "";
  const atGoogle = new URL(started.headers.get("location") ?? "");
  expect(atGoogle.origin + atGoogle.pathname).toBe(`${identity.origin}/authorize`);
  // The person chooses who to sign in as, and the stand-in sends them back with a code.
  const chosen = new URL("/choose", atGoogle);
  chosen.search = atGoogle.search;
  chosen.searchParams.set("email", email);
  // The shared test people keep the names `newOrganization` gives them, which other tests read.
  const name = names.get(email);
  if (name !== undefined) chosen.searchParams.set("name", name);
  const back = await fetch(chosen, { redirect: "manual" });
  const callback = back.headers.get("location") ?? "";
  expect(callback.startsWith(`${url}/auth/callback?`)).toBe(true);
  return { callback, cookie, page: await fetch(callback, { headers: { cookie } }) };
}

/** The session token a successful sign-in's page keeps, and where it sends the person. */
async function keptByPage(page: Response) {
  expect(page.status).toBe(200);
  expect(page.headers.get("cache-control")).toBe("no-store");
  const html = await page.text();
  const token = /localStorage\.setItem\("tidegate:session", "(tgs_[A-Za-z0-9_-]{43})"\)/.exec(
    html,
  )?.[1];
  const next = /location\.replace\("([^"]*)"\)/.exec(html)?.[1];
  return { token, next };
}

/** The tests of signing people in with Google, and the account endpoints. */
function signsPeopleIn() {
  it.live("signs in a person an organization added, and sends them back where they were", () =>
    Effect.gen(function* () {
      const tenant = yield* organization;
      const email = `ada${randomBytes(4).toString("hex")}@example.test`;
      const admin = yield* clientWith(yield* session("admin"));
      yield* admin.tenant.addMember({
        params: { tenant },
        payload: MemberRequest.make({ email, role: "member" }),
      });

      const { page } = yield* Effect.promise(() => signInThroughGoogle(email, "/spend?range=7d"));
      const { token, next } = yield* Effect.promise(() => keptByPage(page));
      expect(next).toBe("/spend?range=7d");
      expect(token).toBeDefined();
      const account = yield* (yield* clientWith(token)).account.account();
      expect(account.person.email).toBe(email);
      expect(account.organizations).toEqual([{ id: tenant, name: "Test", role: "member" }]);
    }).pipe(Effect.provide(FetchHttpClient.layer)),
  );

  it("turns away someone no organization added", async () => {
    const { page } = await signInThroughGoogle("stranger@example.test");
    expect(page.status).toBe(403);
    expect(await page.text()).toContain("stranger@example.test");
  });

  it("finishes a sign-in only in the browser that started it, once", async () => {
    const { callback, cookie, page } = await signInThroughGoogle(emails.member);
    expect(page.status).toBe(200);
    // Without the cookie the sign-in set, or with it after it ended, nothing signs in.
    expect((await fetch(callback)).status).toBe(400);
    expect(cookieOf(page)).toBe("tidegate-sign-in=");
    // A cookie from one sign-in finishes no other.
    const other = await fetch(`${url}/auth/sign-in`, { redirect: "manual" });
    const stale = await fetch(callback, { headers: { cookie: cookieOf(other) ?? "" } });
    expect(stale.status).toBe(400);
    expect(cookie).toMatch(/^tidegate-sign-in=[0-9a-f]{32}\./);
  });

  it("sends a person only to its own pages once they are signed in", async () => {
    for (const [returnTo, next] of [
      ["https://evil.example.com/", "/spend"],
      ["//evil.example.com/", "/spend"],
      // A browser drops the tab, and would read what is left as another site's address.
      ["/\t/evil.example.com/", "/spend"],
      ["/\\evil.example.com/", "/spend"],
      ["/meters", "/meters"],
    ] as const) {
      const { page } = await signInThroughGoogle(emails.member, returnTo);
      expect((await keptByPage(page)).next, returnTo).toBe(next);
    }
  });

  it.live("signs a person out, and never takes a key for an account", () =>
    Effect.gen(function* () {
      const tenant = yield* organization;
      const token = yield* session("admin");
      const client = yield* clientWith(token);
      const key = yield* client.tenant.createKey({
        params: { tenant },
        payload: KeyRequest.make({
          name: "k",
          role: "manager",
          app: null,
          environment: DEFAULT_ENVIRONMENT,
        }),
      });
      expect(
        (yield* (yield* clientWith(key.secret)).account.account().pipe(Effect.flip))._tag,
      ).toBe("Forbidden");

      yield* client.account.signOut();
      expect((yield* client.account.account().pipe(Effect.flip))._tag).toBe("Unauthorized");
    }).pipe(Effect.provide(FetchHttpClient.layer)),
  );
}

/**
 * Goes on from GitHub's authorization page at `atGitHub` as `email`'s GitHub account, as a
 * browser would, back to the callback with `cookie`: resolves to what the callback answered.
 */
async function throughGitHub(atGitHub: URL, email: string, cookie: string) {
  expect(atGitHub.origin + atGitHub.pathname).toBe(`${identity.origin}/login/oauth/authorize`);
  const chosen = new URL("/login/oauth/choose", atGitHub);
  chosen.search = atGitHub.search;
  chosen.searchParams.set("email", email);
  const back = await fetch(chosen, { redirect: "manual" });
  const callback = back.headers.get("location") ?? "";
  expect(callback.startsWith(`${url}/auth/github/callback?`)).toBe(true);
  return fetch(callback, { headers: { cookie }, redirect: "manual" });
}

/**
 * Starts linking an account of `provider`'s to the person `token` signs in, as the account page
 * does: the provider's address, and the cookie the link set.
 */
async function startLink(token: string, provider: "google" | "github") {
  const started = await fetch(`${url}/account/links/${provider}`, {
    method: "POST",
    headers: { authorization: `Bearer ${token}` },
  });
  expect(started.status).toBe(200);
  const { url: at } = Schema.decodeUnknownSync(LinkStart)(await started.json());
  return { at: new URL(at), cookie: cookieOf(started) ?? "" };
}

/** Links `email`'s GitHub account to the person `token` signs in: what the callback answered. */
async function linkGitHub(token: string, email: string) {
  const { at, cookie } = await startLink(token, "github");
  return throughGitHub(at, email, cookie);
}

/** Signs in with `email`'s GitHub account from `/auth/github/sign-in`: the callback's answer. */
async function signInThroughGitHub(email: string) {
  const started = await fetch(`${url}/auth/github/sign-in?return_to=%2Fkeys`, {
    redirect: "manual",
  });
  expect(started.status).toBe(302);
  return throughGitHub(
    new URL(started.headers.get("location") ?? ""),
    email,
    cookieOf(started) ?? "",
  );
}

/** A person no test has used, added to a new organization and signed in with Google. */
async function newPerson(): Promise<{ email: string; token: string }> {
  const tenant = await newOrganization();
  const email = `gh${randomBytes(6).toString("hex")}@example.test`;
  const admin = await clientWithPromise(await signIn("admin"));
  await Effect.runPromise(
    admin.tenant.addMember({
      params: { tenant },
      payload: MemberRequest.make({ email, role: "member" }),
    }),
  );
  return { email, token: await sessionFor(email) };
}

/**
 * The tests of signing people in with GitHub, which signs in a person an organization added by
 * their GitHub login, or who linked it.
 */
function signsPeopleInWithGitHub() {
  it.live("says which providers sign people in", () =>
    Effect.gen(function* () {
      const providers = yield* (yield* clientWith()).signInProviders();
      expect(providers).toEqual({ providers: ["google", "github"] });
    }).pipe(Effect.provide(FetchHttpClient.layer)),
  );

  it("refuses to start a link from a sign-in older than ten minutes", async () => {
    const { email, token } = await newPerson();
    await pool.query(
      `UPDATE sessions SET created_at = created_at - 600001
       WHERE person_id = (SELECT id FROM people WHERE email = $1)`,
      [email],
    );
    const client = await clientWithPromise(token);
    const refused = await Effect.runPromise(
      Effect.flip(client.account.link({ params: { provider: "github" } })),
    );
    expect(refused._tag).toBe("SignInAgain");
    // Signing in again links.
    const fresh = await sessionFor(email);
    const linked = await linkGitHub(fresh, email);
    expect(linked.status).toBe(303);
  });

  it("links GitHub from a signed-in session, then signs that person in with it", async () => {
    const { email, token } = await newPerson();
    // Through the typed client, the answer is the contract's: GitHub's address.
    const client = await clientWithPromise(token);
    const start = await Effect.runPromise(client.account.link({ params: { provider: "github" } }));
    expect(new URL(start.url).pathname).toBe("/login/oauth/authorize");

    const linked = await linkGitHub(token, email);
    expect(linked.status).toBe(303);
    expect(linked.headers.get("location")).toBe("/settings/account");
    const account = await Effect.runPromise(client.account.account());
    expect(account.person.providers).toEqual(["google", "github"]);

    const { token: second, next } = await keptByPage(await signInThroughGitHub(email));
    expect(next).toBe("/keys");
    const again = await Effect.runPromise(
      (await clientWithPromise(second ?? "")).account.account(),
    );
    expect(again.person.id).toBe(account.person.id);
    // The email they were added by is still theirs, not GitHub's no-reply address for them.
    expect(again.person.email).toBe(email);
  });

  it("links another Google account the same way, which then signs the person in", async () => {
    const { email, token } = await newPerson();
    const other = `other${randomBytes(4).toString("hex")}@example.test`;
    const { at, cookie } = await startLink(token, "google");
    expect(at.origin + at.pathname).toBe(`${identity.origin}/authorize`);
    const chosen = new URL("/choose", at);
    chosen.search = at.search;
    chosen.searchParams.set("email", other);
    const back = (await fetch(chosen, { redirect: "manual" })).headers.get("location") ?? "";
    expect(back.startsWith(`${url}/auth/callback?`)).toBe(true);
    const linked = await fetch(back, { headers: { cookie }, redirect: "manual" });
    expect(linked.status).toBe(303);
    expect(linked.headers.get("location")).toBe("/settings/account");

    const { token: second } = await keptByPage((await signInThroughGoogle(other)).page);
    const account = await Effect.runPromise(
      (await clientWithPromise(second ?? "")).account.account(),
    );
    expect(account.person.email).toBe(email);
  });

  it("turns away a GitHub account no one linked, and makes no one", async () => {
    // A person in Tidegate, who never linked GitHub.
    const { email } = await newPerson();
    const page = await signInThroughGitHub(email);
    expect(page.status).toBe(403);
    expect(await page.text()).toContain("Ask an admin to");
    const { rowCount } = await pool.query("SELECT FROM people WHERE email = $1", [
      devGitHubEmail(email),
    ]);
    expect(rowCount).toBe(0);
  });

  it("adds a person by GitHub login, whose first sign-in is with that account", async () => {
    const tenant = await newOrganization();
    const login = `gh${randomBytes(6).toString("hex")}`;
    const admin = await clientWithPromise(await signIn("admin"));
    const added = await Effect.runPromise(
      admin.tenant.addMember({
        params: { tenant },
        payload: MemberRequest.make({ github: login, role: "member" }),
      }),
    );
    // Their email is the account's no-reply address; and it has no address to mail.
    expect(added).toMatchObject({
      email: devGitHubEmail(`${login}@example.test`),
      role: "member",
      mailed: false,
    });

    // Never in Tidegate before, they sign in with GitHub alone, as the person added.
    const { token } = await keptByPage(await signInThroughGitHub(`${login}@example.test`));
    const account = await Effect.runPromise(
      (await clientWithPromise(token ?? "")).account.account(),
    );
    expect(account.person.id).toBe(added.person);
    expect(account.person.providers).toEqual(["github"]);
    expect(account.organizations.map((each) => each.id)).toEqual([tenant]);

    // A login that isn't one is refused before GitHub is asked.
    const raw = await fetch(`${url}/tenants/${tenant}/members`, {
      method: "POST",
      headers: {
        authorization: `Bearer ${await signIn("admin")}`,
        "content-type": "application/json",
      },
      body: JSON.stringify({ github: "Not_A_Login", role: "member" }),
    });
    expect(raw.status).toBe(400);
  });

  it("refuses to link a GitHub account someone else linked", async () => {
    const first = await newPerson();
    const second = await newPerson();
    expect((await linkGitHub(first.token, first.email)).status).toBe(303);
    expect((await linkGitHub(second.token, first.email)).status).toBe(409);
  });
}

/** A PKCE verifier and its S256 challenge. */
function pkce() {
  const verifier = randomBytes(32).toString("base64url");
  return { verifier, challenge: createHash("sha256").update(verifier).digest("base64url") };
}

/** A POST of a form to the token endpoint. */
const tokenRequest = (form: Record<string, string>) =>
  fetch(`${url}/oauth/token`, {
    method: "POST",
    headers: { "content-type": "application/x-www-form-urlencoded" },
    body: new URLSearchParams(form),
  });

/** The tests of the OAuth authorization server agents sign in to. */
function authorizesAgents() {
  it("says where everything is, as RFC 8414 lays it out", async () => {
    const response = await fetch(`${url}/.well-known/oauth-authorization-server`);
    expect(response.headers.get("access-control-allow-origin")).toBe("*");
    expect(await response.json()).toEqual({
      issuer: url,
      authorization_endpoint: `${url}/oauth/authorize`,
      token_endpoint: `${url}/oauth/token`,
      registration_endpoint: `${url}/oauth/register`,
      response_types_supported: ["code"],
      grant_types_supported: ["authorization_code", "refresh_token"],
      code_challenge_methods_supported: ["S256"],
      token_endpoint_auth_methods_supported: ["none"],
      authorization_response_iss_parameter_supported: true,
    });
  });

  it("registers an agent, lets its person in on the consent page, and gives it tokens", async () => {
    const tenant = await newOrganization();
    const registered = await fetch(`${url}/oauth/register`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({
        client_name: "Claude Code",
        redirect_uris: ["http://localhost:4567/callback"],
        token_endpoint_auth_method: "client_secret_post",
      }),
    });
    expect(registered.status).toBe(201);
    const client = Schema.decodeUnknownSync(
      Schema.Struct({ client_id: Schema.String, token_endpoint_auth_method: Schema.String }),
    )(await registered.json());
    expect(client.token_endpoint_auth_method).toBe("none");
    expect(
      (
        await fetch(`${url}/oauth/register`, {
          method: "POST",
          headers: { "content-type": "application/json" },
          body: JSON.stringify({ redirect_uris: ["http://evil.example.com/"] }),
        })
      ).status,
    ).toBe(400);

    // The consent page checks the request as the person, then lets the agent in.
    const { verifier, challenge } = pkce();
    const request = {
      clientId: client.client_id,
      // Another port than it registered, as a native agent listens on whichever is free.
      redirectUri: "http://localhost:9999/callback",
      responseType: "code",
      codeChallenge: challenge,
      codeChallengeMethod: "S256",
      state: "the-state",
      resource: `${url}/mcp`,
    };
    const person = await clientWithPromise(await signIn("member"));
    const checked = await Effect.runPromise(
      person.account
        .checkAuthorization({ payload: request })
        .pipe(Effect.provide(FetchHttpClient.layer)),
    );
    expect(checked).toEqual({
      _tag: "Valid",
      client: { name: "Claude Code" },
      redirectUri: request.redirectUri,
    });
    const elsewhere = await newOrganizationWithout();
    const notTheirs = await Effect.runPromise(
      person.account
        .decideAuthorization({
          payload: { request, decision: { _tag: "Allow", organization: elsewhere } },
        })
        .pipe(Effect.flip, Effect.provide(FetchHttpClient.layer)),
    );
    expect(notTheirs._tag).toBe("Forbidden");
    const decided = await Effect.runPromise(
      person.account
        .decideAuthorization({
          payload: { request, decision: { _tag: "Allow", organization: tenant } },
        })
        .pipe(Effect.provide(FetchHttpClient.layer)),
    );
    if (decided._tag !== "Redirect") throw new Error(decided._tag);
    const back = new URL(decided.to);
    expect(back.origin + back.pathname).toBe("http://localhost:9999/callback");
    expect(back.searchParams.get("state")).toBe("the-state");
    expect(back.searchParams.get("iss")).toBe(url);
    const code = back.searchParams.get("code") ?? "";
    expect(code).toMatch(/^tgc_/);

    // The code is good only with its verifier, and only once.
    const exchange = {
      grant_type: "authorization_code",
      code,
      client_id: client.client_id,
      redirect_uri: request.redirectUri,
      code_verifier: verifier,
    };
    const tokens = await tokenRequest(exchange);
    expect(tokens.status).toBe(200);
    expect(tokens.headers.get("cache-control")).toBe("no-store");
    const issued = Schema.decodeUnknownSync(
      Schema.Struct({
        access_token: Schema.String,
        refresh_token: Schema.String,
        token_type: Schema.Literal("Bearer"),
        expires_in: Schema.Literal(3600),
      }),
    )(await tokens.json());
    expect(await (await tokenRequest(exchange)).json()).toMatchObject({ error: "invalid_grant" });

    // The agent acts as its person, in the organization they chose.
    const listed = await call(issued.access_token, "list_members");
    expect(listed.isError).toBeFalsy();

    // A refresh replaces both tokens.
    const refreshed = await tokenRequest({
      grant_type: "refresh_token",
      refresh_token: issued.refresh_token,
      client_id: client.client_id,
    });
    const next = Schema.decodeUnknownSync(
      Schema.Struct({ access_token: Schema.String, refresh_token: Schema.String }),
    )(await refreshed.json());
    expect((await post(issued.access_token, "tools/list")).status).toBe(401);
    expect((await post(next.access_token, "tools/list")).status).toBe(200);
    expect(
      await (
        await tokenRequest({
          grant_type: "refresh_token",
          refresh_token: issued.refresh_token,
          client_id: client.client_id,
        })
      ).json(),
    ).toMatchObject({ error: "invalid_grant" });
  });

  it("refuses a code without its verifier, or for another agent or address", async () => {
    const tenant = await newOrganization();
    const agent = await registerAgent(["http://localhost/cb"]);
    const admin = await signIn("admin");
    const { verifier, challenge } = pkce();
    // A fresh code for each case, as the admin lets the agent in again.
    const issue = () =>
      allow(
        admin,
        {
          clientId: agent,
          redirectUri: "http://localhost/cb",
          responseType: "code",
          codeChallenge: challenge,
          codeChallengeMethod: "S256",
          state: "s",
        },
        tenant,
      );
    const exchange = (overrides: Record<string, string>) =>
      tokenRequest({
        grant_type: "authorization_code",
        client_id: agent,
        redirect_uri: "http://localhost/cb",
        code_verifier: verifier,
        ...overrides,
      }).then((response) => response.json());

    expect(await exchange({ code: await issue(), code_verifier: pkce().verifier })).toMatchObject({
      error: "invalid_grant",
    });
    expect(await exchange({ code: await issue(), client_id: "client_other" })).toMatchObject({
      error: "invalid_grant",
    });
    expect(
      await exchange({ code: await issue(), redirect_uri: "http://localhost:1/cb" }),
    ).toMatchObject({ error: "invalid_grant" });
    expect(await exchange({ code: await issue(), resource: `${url}/other` })).toMatchObject({
      error: "invalid_target",
    });
    expect(await exchange({ code: await issue(), grant_type: "password" })).toMatchObject({
      error: "unsupported_grant_type",
    });
  });

  it.live("sends a declining person back to the agent with access denied", () =>
    Effect.gen(function* () {
      const agent = yield* Effect.promise(() => registerAgent(["https://agent.example.com/cb"]));
      const person = yield* clientWith(yield* session("member"));
      const decided = yield* person.account.decideAuthorization({
        payload: {
          request: {
            clientId: agent,
            redirectUri: "https://agent.example.com/cb",
            responseType: "code",
            codeChallenge: pkce().challenge,
            codeChallengeMethod: "S256",
            state: "s",
          },
          decision: { _tag: "Deny" },
        },
      });
      if (decided._tag !== "Redirect") throw new Error(decided._tag);
      expect(new URL(decided.to).searchParams.get("error")).toBe("access_denied");
      // An address it never registered is never one to send anyone to.
      const unknown = yield* person.account.checkAuthorization({
        payload: { clientId: agent, redirectUri: "https://evil.example.com/cb" },
      });
      expect(unknown._tag).toBe("Invalid");
    }).pipe(Effect.provide(FetchHttpClient.layer)),
  );

  it.live(
    "lists the agents a person connected, and disconnects one, whose tokens stop at once",
    () =>
      Effect.gen(function* () {
        const tenant = yield* organization;
        const agent = yield* Effect.promise(() => agentTokens("member", tenant));
        const member = yield* clientWith(yield* session("member"));
        // The test people connect agents in every test's organization; this one's is the test's.
        const [connected, ...others] = (yield* member.account.agents()).filter(
          (listed) => listed.organization.id === tenant,
        );
        if (connected === undefined) throw new Error("the agent isn't listed");
        expect(others).toEqual([]);
        expect(connected).toEqual({
          id: connected.id,
          name: "Test agent",
          organization: { id: tenant, name: "Test" },
          createdAt: connected.createdAt,
          expiresAt: connected.createdAt + 30 * 24 * 60 * 60 * 1000,
        });

        // Another person's agent is not found, and keeps working.
        const admin = yield* clientWith(yield* session("admin"));
        const notTheirs = yield* Effect.flip(
          admin.account.disconnectAgent({ params: { id: connected.id } }),
        );
        expect(notTheirs).toMatchObject({ _tag: "AgentNotFound", id: connected.id });
        expect((yield* Effect.promise(() => post(agent.access, "tools/list"))).status).toBe(200);

        yield* member.account.disconnectAgent({ params: { id: connected.id } });

        // Its next call is refused as an unknown token's is, and so is its refresh.
        const refused = yield* Effect.promise(() => post(agent.access, "tools/list"));
        expect(yield* Effect.promise(() => challenge(refused))).toContain('error="invalid_token"');
        const refreshed = yield* Effect.promise(() =>
          tokenRequest({
            grant_type: "refresh_token",
            refresh_token: agent.refresh,
            client_id: agent.clientId,
          }).then((response) => response.json()),
        );
        expect(refreshed).toMatchObject({ error: "invalid_grant" });
        const left = yield* member.account.agents();
        expect(left.some((listed) => listed.id === connected.id)).toBe(false);
        const again = yield* Effect.flip(
          member.account.disconnectAgent({ params: { id: connected.id } }),
        );
        expect(again._tag).toBe("AgentNotFound");
      }).pipe(Effect.provide(FetchHttpClient.layer)),
  );
}

/** A typed client for the API, made outside an Effect, sending `token`. */
const clientWithPromise = (token: string) =>
  Effect.runPromise(clientWith(token).pipe(Effect.provide(FetchHttpClient.layer)));

const protocolVersion = "2026-07-28";

/** One MCP request, POSTed as a 2026-07-28 client sends it, with `token` as its bearer token. */
function post(
  token: string | undefined,
  method: string,
  params: Record<string, unknown> = {},
  headers: Record<string, string> = {},
): Promise<Response> {
  // The name a request routes by: a resource's URI, or a tool's or prompt's name.
  const name = params[method === "resources/read" ? "uri" : "name"];
  return fetch(`${url}/mcp`, {
    method: "POST",
    headers: {
      "content-type": "application/json",
      accept: "application/json, text/event-stream",
      "mcp-protocol-version": protocolVersion,
      "mcp-method": method,
      ...(typeof name === "string" ? { "mcp-name": name } : {}),
      ...(token === undefined ? {} : { authorization: `Bearer ${token}` }),
      ...headers,
    },
    body: JSON.stringify({
      jsonrpc: "2.0",
      id: 1,
      method,
      params: {
        ...params,
        _meta: {
          "io.modelcontextprotocol/protocolVersion": protocolVersion,
          "io.modelcontextprotocol/clientCapabilities": {},
          "io.modelcontextprotocol/clientInfo": { name: "test", version: "0" },
        },
      },
    }),
  });
}

/** The JSON-RPC result of an MCP request the server accepted. */
async function result(token: string, method: string, params: Record<string, unknown> = {}) {
  const response = await post(token, method, params);
  expect(response.status).toBe(200);
  const body: unknown = await response.json();
  return Schema.decodeUnknownSync(
    Schema.Struct({
      jsonrpc: Schema.Literal("2.0"),
      id: Schema.Literal(1),
      result: Schema.Record(Schema.String, Schema.Unknown),
    }),
  )(body).result;
}

const ToolResult = Schema.Struct({
  isError: Schema.optional(Schema.Boolean),
  structuredContent: Schema.optional(Schema.Unknown),
  content: Schema.Array(Schema.Struct({ type: Schema.String, text: Schema.String })),
});

/** Calls a tool as the agent `token` signs in. */
async function call(token: string, name: string, args: Record<string, unknown> = {}) {
  return Schema.decodeUnknownSync(ToolResult)(
    await result(token, "tools/call", { name, arguments: args }),
  );
}

/** The parts of a 401 a client reads to sign in again. */
async function challenge(response: Response) {
  expect(response.status).toBe(401);
  return response.headers.get("www-authenticate") ?? "";
}

/** The tests of the MCP endpoint. */
function servesMcp() {
  it("tells an agent where to sign in", async () => {
    const metadata = await fetch(`${url}/.well-known/oauth-protected-resource/mcp`);
    expect(metadata.status).toBe(200);
    expect(await metadata.json()).toEqual({
      resource: `${url}/mcp`,
      resource_name: "Tidegate",
      // Tidegate is its own authorization server.
      authorization_servers: [url],
      bearer_methods_supported: ["header"],
    });

    const header = await challenge(await post(undefined, "server/discover"));
    expect(header).toBe(
      `Bearer resource_metadata="${url}/.well-known/oauth-protected-resource/mcp"`,
    );
  });

  it("refuses any token but an agent's, and an agent whose person left the organization", async () => {
    const tenant = await newOrganization();
    const refusal = async (token: string) => challenge(await post(token, "tools/list"));

    // A person's session, an API key, and a token Tidegate never issued prove nothing here.
    expect(await refusal(await signIn("admin"))).toContain('error="invalid_token"');
    expect(await refusal(`tg_${"A".repeat(43)}`)).toContain('error="invalid_token"');
    expect(await refusal(`tga_${"A".repeat(43)}`)).toContain('error="invalid_token"');

    const member = await accessToken("member", tenant);
    expect((await post(member, "tools/list")).status).toBe(200);
    // Removed from the organization, the person's agents are signed out of it.
    await Effect.runPromise(
      Effect.gen(function* () {
        const admin = yield* clientWith(yield* session("admin"));
        yield* admin.tenant.removeMember({ params: { tenant, person: MEMBER } });
      }).pipe(Effect.provide(FetchHttpClient.layer)),
    );
    expect(await refusal(member)).toContain('error="invalid_token"');
  });

  it("speaks MCP 2026-07-28 only", async () => {
    const token = await accessToken("member", await newOrganization());

    const discovery = await result(token, "server/discover");
    expect(discovery).toMatchObject({
      supportedVersions: [protocolVersion],
      capabilities: { tools: {} },
      _meta: { "io.modelcontextprotocol/serverInfo": { name: "tidegate" } },
    });
    expect(discovery["instructions"]).toContain("micro-dollars");

    // Its headers must match its body; it has no sessions, and no handshake for older clients.
    expect((await post(token, "tools/list", {}, { "mcp-method": "tools/call" })).status).toBe(400);
    expect(
      (await post(token, "tools/list", {}, { "mcp-protocol-version": "2025-11-25" })).status,
    ).toBe(400);
    const legacy = await fetch(`${url}/mcp`, {
      method: "POST",
      headers: {
        "content-type": "application/json",
        accept: "application/json, text/event-stream",
        authorization: `Bearer ${token}`,
      },
      body: JSON.stringify({
        jsonrpc: "2.0",
        id: 1,
        method: "initialize",
        params: {
          protocolVersion: "2025-11-25",
          capabilities: {},
          clientInfo: { name: "old", version: "0" },
        },
      }),
    });
    expect(legacy.status).toBe(400);
  });

  it("lists every tool to every role, with hints for what each changes", async () => {
    const listed = await result(await accessToken("member", await newOrganization()), "tools/list");
    const tools = Schema.decodeUnknownSync(
      Schema.Array(
        Schema.Struct({
          name: Schema.String,
          annotations: Schema.Struct({
            readOnlyHint: Schema.Boolean,
            destructiveHint: Schema.Boolean,
            openWorldHint: Schema.Boolean,
          }),
        }),
      ),
    )(listed["tools"]);
    expect(tools.map((tool) => tool.name).toSorted()).toEqual([
      "create_key",
      "define_app",
      "define_budget",
      "define_meter",
      "get_api_endpoint",
      "get_budget",
      "history",
      "list_apps",
      "list_budgets",
      "list_environments",
      "list_keys",
      "list_members",
      "list_meters",
      "list_prices",
      "remove_app",
      "remove_meter",
      "remove_price",
      "rename_budget",
      "revoke_key",
      "set_budget_alerts",
      "set_budget_limit",
      "set_budget_status",
      "set_price",
      "spend_report",
    ]);
    const hints = Object.fromEntries(tools.map((tool) => [tool.name, tool.annotations]));
    expect(hints["list_budgets"]).toMatchObject({ readOnlyHint: true, openWorldHint: false });
    expect(hints["define_meter"]).toMatchObject({ readOnlyHint: false, destructiveHint: false });
    expect(hints["revoke_key"]).toMatchObject({ readOnlyHint: false, destructiveHint: true });
    expect(listed).toMatchObject({ cacheScope: "private" });
  });

  it("tells an agent where its organization's services call the API, points it to the guide, and says where to get help", async () => {
    const tenant = await newOrganization();
    const token = await accessToken("member", tenant);

    expect((await call(token, "get_api_endpoint")).structuredContent).toEqual({
      organization: tenant,
      endpoint: `${url}/tenants/${tenant}`,
      openapi: `${url}/openapi.json`,
    });
    const discovery = await result(token, "server/discover");
    expect(discovery["instructions"]).toContain(`${GUIDE}/budgets.md`);
    expect(discovery["instructions"]).toContain(SUPPORT_URL);
    expect(discovery["instructions"]).toContain(SUPPORT_EMAIL);
  });

  it("acts as the person who signed the agent in, with their role in the organization now", async () => {
    const tenant = await newOrganization();
    const admin = await accessToken("admin", tenant);
    const member = await accessToken("member", tenant);

    // An admin's agent sets up a meter, its price, and a budget, and a key for a service.
    const meter = { id: "tokens", vendor: "openai", vendorMeter: "tokens" };
    expect(await call(admin, "define_meter", meter)).toMatchObject({
      structuredContent: { meter },
    });
    await call(admin, "set_price", {
      meter: "tokens",
      startsAt: 0,
      microdollars: 2_500_000,
      units: 1_000_000,
    });
    const budget = {
      id: "monthly",
      meters: ["tokens"],
      unit: "units",
      limit: 4_000_000,
      labels: {},
      splitBy: ["member"],
      window: { length: { _tag: "Months", count: 1 }, anchor: 0 },
    };
    expect(await call(admin, "define_budget", budget)).toMatchObject({
      structuredContent: { budget: { definition: budget, limitMicrodollars: 10_000_000 } },
    });
    const created = await call(admin, "create_key", { name: "summarizer", role: "spender" });
    expect(created.isError).toBeFalsy();
    const { key, secret } = Schema.decodeUnknownSync(
      Schema.Struct({ key: Schema.Struct({ id: Schema.String }), secret: Schema.String }),
    )(created.structuredContent);
    expect(secret).toMatch(/^tg_[A-Za-z0-9_-]{43}$/);
    // The text clients show models carries the same result.
    expect(created.content[0]?.text).toContain(secret);

    // The service's key spends, through the HTTP API, and the member's agent reads it.
    const params = { tenant };
    await Effect.runPromise(
      Effect.gen(function* () {
        const spender = yield* clientWith(secret);
        yield* spender.tenant.reserve({
          params,
          payload: ReserveRequest.make({
            id: "r1",
            quantities: { tokens: Quantity.make(1_000) },
            labels: { member: "ada" },
          }),
        });
      }).pipe(Effect.provide(FetchHttpClient.layer)),
    );
    expect(await call(member, "get_budget", { id: "monthly" })).toMatchObject({
      structuredContent: {
        budget: { spend: [{ split: { member: "ada" }, quantity: 1_000, microdollars: 2_500 }] },
      },
    });

    // A member's agent only reads, and a refusal says why.
    const refused = await call(member, "set_budget_limit", { id: "monthly", limit: 1 });
    expect(refused.isError).toBe(true);
    expect(refused.content[0]?.text).toContain("only an admin");
    // Conflicts are named, and arguments are checked against the API's own schemas.
    const conflict = await call(admin, "define_meter", { ...meter, vendor: "anthropic" });
    expect(conflict.isError).toBe(true);
    expect(fieldsOf(JSON.parse(conflict.content[0]?.text ?? ""))).toEqual({
      _tag: "MeterConflict",
      id: "tokens",
    });
    // As MCP 2026-07-28 asks, arguments that fail them are a tool error the model can read.
    const invalid = await call(admin, "set_budget_limit", { id: "monthly", limit: -1 });
    expect(invalid.isError).toBe(true);
    const invalidArguments: unknown = JSON.parse(invalid.content[0]?.text ?? "");
    expect(fieldsOf(invalidArguments)).toEqual({ _tag: "BadRequest" });
    expect(messageOf(invalidArguments)).toMatch(/^arguments\.limit: /);

    // The role is the one the person holds when the agent calls: demoted, the admin only reads.
    const setRole = (role: "admin" | "member") =>
      pool.query("UPDATE memberships SET role = $1 WHERE tenant_id = $2 AND person_id = $3", [
        role,
        tenant,
        ADMIN,
      ]);
    await setRole("member");
    expect((await call(admin, "revoke_key", { id: key.id })).isError).toBe(true);
    await setRole("admin");
    expect(await call(admin, "revoke_key", { id: key.id })).toMatchObject({
      structuredContent: { revoked: key.id },
    });

    // The history records the person, as it does for their changes through the pages, and the
    // agent they acted through, by its client's name.
    const byAgent = {
      _tag: "Person",
      user: "user_admin",
      through: { _tag: "Agent", client: "Test agent" },
    };
    const history = await call(member, "history");
    expect(history).toMatchObject({
      structuredContent: {
        entries: [
          { change: { _tag: "KeyRevoked" }, actor: byAgent },
          { change: { _tag: "KeyCreated" }, actor: byAgent },
          { change: { _tag: "BudgetDefined" }, actor: byAgent },
          { change: { _tag: "PriceSet" }, actor: byAgent },
          { change: { _tag: "MeterDefined" }, actor: byAgent },
        ],
        next: null,
      },
    });
    // The pages' client decodes it, as the contract says.
    const read = await clientWithPromise(await signIn("member"));
    const decoded = await Effect.runPromise(
      read.tenant.history({ params, query: {} }).pipe(Effect.provide(FetchHttpClient.layer)),
    );
    expect(decoded.entries[0]?.actor).toEqual(byAgent);
  });

  it("defines apps for an agent's keys and budgets to name, and refuses ones it hasn't", async () => {
    const admin = await accessToken("admin", await newOrganization());
    // A refusal's error, as the tool's result carries it, or the result that wasn't one.
    const refusal = (response: Awaited<ReturnType<typeof call>>): unknown =>
      response.isError === true ? JSON.parse(response.content[0]?.text ?? "") : response;

    const key = { name: "nudge-api", role: "spender", app: "nudge" };
    expect(fieldsOf(refusal(await call(admin, "create_key", key)))).toEqual({
      _tag: "UnknownApp",
      app: "nudge",
    });
    await call(admin, "define_meter", { id: "tokens", vendor: "openai", vendorMeter: "tokens" });
    const budget = {
      id: "nudge-monthly",
      meters: ["tokens"],
      unit: "units",
      limit: 1_000,
      app: "nudge",
      labels: {},
      splitBy: [],
      window: { length: { _tag: "Months", count: 1 }, anchor: 0 },
    };
    expect(fieldsOf(refusal(await call(admin, "define_budget", budget)))).toEqual({
      _tag: "UnknownApp",
      app: "nudge",
    });

    expect(await call(admin, "define_app", { id: "nudge" })).toMatchObject({
      structuredContent: { app: { id: "nudge" } },
    });
    expect(await call(admin, "define_budget", budget)).toMatchObject({
      structuredContent: { budget: { definition: budget } },
    });
    expect(await call(admin, "create_key", key)).toMatchObject({
      structuredContent: { key },
    });
    expect(await call(admin, "list_apps")).toMatchObject({
      structuredContent: { apps: [{ id: "nudge" }] },
    });
    // Nothing has spent yet, and a range must end after it starts.
    const range = { from: 0, to: Date.now() + 60 * 60 * 1000, granularity: "total" };
    expect(
      await call(admin, "spend_report", { ...range, groupBy: [{ _tag: "App" }] }),
    ).toMatchObject({
      structuredContent: {
        periods: [{ start: range.from, end: range.to }],
        rows: [],
        labelKeys: [],
      },
    });
    // A range it can't report is bad arguments, as the API's bad input is, saying why.
    const backwards = refusal(await call(admin, "spend_report", { ...range, to: 0 }));
    expect(fieldsOf(backwards)).toEqual({ _tag: "BadRequest" });
    expect(messageOf(backwards)).toMatch(/^arguments\.to: must come after `from`/);
    const daily = refusal(await call(admin, "spend_report", { ...range, granularity: "day" }));
    expect(fieldsOf(daily)).toEqual({ _tag: "BadRequest" });
    expect(messageOf(daily)).toMatch(/^that range holds more than 400 periods of a day/);
    // An app a key belongs to stays, and the refusal says which rule kept it.
    expect(fieldsOf(refusal(await call(admin, "remove_app", { id: "nudge" })))).toEqual({
      _tag: "AppHasKeys",
      id: "nudge",
    });
  });
}

/**
 * The load gate, on a second server over the same database, whose gate gives each caller one spend
 * report at a time and a tenth of a second to wait for a slot (three tenths for a report): a
 * caller's burst past what it can be served in that time is refused, each refusal one the client
 * decodes as the call's own.
 */
function gatesTheLoad() {
  let tight = "";
  let stop: (() => Promise<void>) | undefined;
  beforeAll(async () => {
    const port = await freePort();
    tight = `http://127.0.0.1:${port}`;
    stop = await start(port, { LOAD_PER_CALLER: "1", LOAD_BUDGET_MS: "100" });
  }, 60_000);
  afterAll(async () => {
    await stop?.();
  });

  it.live("turns a caller's burst it can't serve in time away with TooManyRequests", () =>
    Effect.gen(function* () {
      const params = { tenant: yield* organization };
      const admin = yield* clientWith(yield* session("admin"));
      const { secret } = yield* admin.tenant.createKey({
        params,
        payload: KeyRequest.make({
          name: "bursty",
          role: "spender",
          app: null,
          environment: DEFAULT_ENVIRONMENT,
        }),
      });
      const spender = yield* clientWith(secret, tight);
      const report = spender.tenant.spend({
        params,
        payload: SpendQuery.make({ boundaries: [0, Date.now()], filter: {}, groupBy: [] }),
      });
      // One alone, so the gate knows how long a report takes; then more at once than one at a time
      // can answer in three tenths of a second. How many that is depends on the machine, and a fast
      // one answers 400, so the burst doubles until some are refused.
      yield* report;
      const burst = (size: number) =>
        Effect.all(
          Array.from({ length: size }, () => Effect.result(report)),
          { concurrency: "unbounded" },
        );
      const refused = (answers: Effect.Success<ReturnType<typeof burst>>) =>
        answers.flatMap((answer) => (answer._tag === "Failure" ? [answer.failure] : []));
      let answers = yield* burst(400);
      for (let size = 800; size <= 6400 && refused(answers).length === 0; size *= 2) {
        answers = yield* burst(size);
      }
      const refusals = refused(answers);
      expect(refusals.length).toBeGreaterThan(0);
      expect(refusals.length).toBeLessThan(answers.length);
      for (const refusal of refusals) {
        expect(refusal).toMatchObject({ _tag: "TooManyRequests" });
        if (refusal._tag === "TooManyRequests") expect(refusal.retryAfter).toBeGreaterThan(0);
      }
    }).pipe(Effect.provide(FetchHttpClient.layer)),
  );
}

const HOUR_MS = 60 * 60 * 1000;
const DAY_MS = 24 * HOUR_MS;

/** Defines the `tokens` meter and a budget of it, `id`, whose windows are `milliseconds` long. */
const tokensBudget = (
  client: Effect.Success<ReturnType<typeof clientWith>>,
  tenant: TenantId,
  id: string,
  milliseconds: number,
) =>
  client.tenant.defineBudget({
    params: { tenant },
    payload: NewBudgetFields.make({
      id: BudgetId.make(id),
      meters: [MeterId.make("tokens")],
      unit: "units",
      limit: Quantity.make(1000),
      app: null,
      environment: null,
      labels: {},
      splitBy: [],
      window: { length: { _tag: "Duration", milliseconds }, anchor: 0 },
    }),
  });

/** Budget alerts, and the settings they are mailed by, on a server that sends no mail. */
function servesAlerts() {
  it.live("gives a new budget the default alerts, and sets them, but not on a short budget", () =>
    Effect.gen(function* () {
      const tenant = yield* organization;
      const params = { tenant };
      const admin = yield* clientWith(yield* session("admin"));
      const member = yield* clientWith(yield* session("member"));
      yield* admin.tenant.defineMeter({
        params,
        payload: MeterDefinition.make({ id: "tokens", vendor: "openai", vendorMeter: "tokens" }),
      });

      const daily = yield* tokensBudget(admin, tenant, "daily", DAY_MS);
      const hourly = yield* tokensBudget(admin, tenant, "hourly", HOUR_MS);
      const set = yield* admin.tenant.setBudgetAlerts({
        params: { ...params, id: BudgetId.make("daily") },
        payload: {
          alerts: [
            { kind: "pace", percent: 80 },
            { kind: "spent", percent: 50 },
          ],
        },
      });

      expect(daily.alerts).toEqual(DEFAULT_ALERTS);
      expect(hourly.alerts).toEqual([]);
      expect(set.alerts).toEqual([
        { kind: "spent", percent: 50 },
        { kind: "pace", percent: 80 },
      ]);
      const history = yield* member.tenant.history({ params, query: {} });
      expect(history.entries[0]?.change).toEqual({
        _tag: "BudgetAlertsChanged",
        budget: "daily",
        before: DEFAULT_ALERTS,
        after: set.alerts,
      });
      const one = { alerts: [{ kind: "spent" as const, percent: 100 }] };
      expect(
        yield* admin.tenant
          .setBudgetAlerts({ params: { ...params, id: BudgetId.make("hourly") }, payload: one })
          .pipe(Effect.flip),
      ).toMatchObject({ _tag: "AlertsNeedDailyWindows", budget: "hourly" });
      expect(
        yield* member.tenant
          .setBudgetAlerts({ params: { ...params, id: BudgetId.make("daily") }, payload: one })
          .pipe(Effect.flip),
      ).toMatchObject({ _tag: "Forbidden" });
    }).pipe(Effect.provide(FetchHttpClient.layer)),
  );

  it.live("lists no GitHub connections, and refuses one, on a deployment without the App", () =>
    Effect.gen(function* () {
      const params = { tenant: yield* organization };
      const admin = yield* clientWith(yield* session("admin"));
      const member = yield* clientWith(yield* session("member"));
      const installation = { ...params, installation: GitHubId.make(7) };

      expect(yield* member.tenant.githubConnections({ params })).toEqual({ connections: [] });
      const connect = {
        installation: GitHubId.make(7),
        app: null,
        environment: DEFAULT_ENVIRONMENT,
      };
      expect(
        yield* member.tenant.connectGitHub({ params, payload: connect }).pipe(Effect.flip),
      ).toMatchObject({ _tag: "Forbidden" });
      expect(
        yield* admin.tenant.connectGitHub({ params, payload: connect }).pipe(Effect.flip),
      ).toMatchObject({ _tag: "GitHubAppOff" });
      expect(
        yield* admin.tenant
          .setGitHubSettings({
            params: installation,
            payload: { estimateMinutes: 5, countFreeMinutes: false, runnerMeters: {} },
          })
          .pipe(Effect.flip),
      ).toMatchObject({ _tag: "GitHubConnectionNotFound" });
      expect(
        yield* admin.tenant.disconnectGitHub({ params: installation }).pipe(Effect.flip),
      ).toMatchObject({ _tag: "GitHubConnectionNotFound" });
    }).pipe(Effect.provide(FetchHttpClient.layer)),
  );

  it.live("keeps each member's own alert setting, and says it sends no mail", () =>
    Effect.gen(function* () {
      const params = { tenant: yield* organization };
      const admin = yield* clientWith(yield* session("admin"));
      const member = yield* clientWith(yield* session("member"));
      const anyone = yield* clientWith();

      expect(yield* anyone.features()).toEqual({ mail: false, slack: true, githubApp: null });
      expect(yield* member.tenant.alertPreference({ params })).toEqual({
        setting: null,
        emailed: false,
      });
      expect(
        yield* member.tenant.setAlertPreference({ params, payload: { setting: true } }),
      ).toEqual({ setting: true, emailed: false });
      expect(yield* member.tenant.alertAddress({ params })).toEqual({
        address: null,
        confirmed: false,
      });
      expect(
        yield* admin.tenant
          .setAlertAddress({ params, payload: { address: "alerts@example.test" } })
          .pipe(Effect.flip),
      ).toMatchObject({ _tag: "MailOff" });
    }).pipe(Effect.provide(FetchHttpClient.layer)),
  );
}

/**
 * Adds `channel` to `tenant`'s alerts as the admin `token` signs in, as the alerts page and a
 * browser do: starts the addition, chooses the channel at the stand-in for Slack, and comes back
 * to the callback with the cookie the start set. Resolves to what the callback answered.
 */
async function addSlackChannel(
  tenant: TenantId,
  token: string,
  channel: string,
  posts: ChannelPosts = { alerts: { _tag: "All" }, accessChanges: false },
) {
  const started = await fetch(`${url}/tenants/${tenant}/slack-installs`, {
    method: "POST",
    headers: { authorization: `Bearer ${token}`, "content-type": "application/json" },
    body: JSON.stringify(posts),
  });
  expect(started.status).toBe(200);
  const at = new URL(Schema.decodeUnknownSync(SlackInstallStart)(await started.json()).url);
  expect(at.origin + at.pathname).toBe(`${identity.origin}/slack/oauth/v2/authorize`);
  expect(at.searchParams.get("scope")).toBe("incoming-webhook");
  const chosen = new URL("/slack/oauth/v2/choose", at);
  chosen.search = at.search;
  chosen.searchParams.set("channel", channel);
  const back = await fetch(chosen, { redirect: "manual" });
  const callback = back.headers.get("location") ?? "";
  expect(callback.startsWith(`${url}/auth/slack/callback?`)).toBe(true);
  return fetch(callback, { headers: { cookie: cookieOf(started) ?? "" }, redirect: "manual" });
}

/** Waits, up to ten seconds, until `ready` resolves true. */
/** How long `eventually` waits: two of the Slack sender's five-second rounds. */
const EVENTUALLY_MS = 10_000;

/** A test that waits with `eventually`, given time for the wait and the calls around it. */
const WAITS = EVENTUALLY_MS + 10_000;

async function eventually(what: string, ready: () => Promise<boolean>): Promise<void> {
  const deadline = Date.now() + EVENTUALLY_MS;
  while (!(await ready())) {
    if (Date.now() > deadline) throw new Error(`${what} never happened`);
    await new Promise((resolve) => setTimeout(resolve, 100));
  }
}

function postsToSlack() {
  it.live(
    "adds a Slack channel through Slack, greets it, and changes and removes it",
    () =>
      Effect.gen(function* () {
        const tenant = yield* organization;
        const params = { tenant };
        const token = yield* session("admin");
        const admin = yield* clientWith(token);
        const member = yield* clientWith(yield* session("member"));

        const added = yield* Effect.promise(() => addSlackChannel(tenant, token, "#sre"));

        expect(added.status).toBe(303);
        expect(added.headers.get("location")).toBe(
          `${url}/settings/alerts?organization=${tenant}&slack=added`,
        );
        const sre = devSlackChannelId("#sre");
        const listed = yield* member.tenant.slackChannels({ params });
        expect(listed[0]?.addedAt).toBeGreaterThan(0);
        expect(listed).toEqual([
          {
            workspaceId: "T0DEVELOPMENT",
            workspace: "Development",
            channelId: sre,
            channel: "#sre",
            alerts: { _tag: "All" },
            accessChanges: false,
            addedAt: listed[0]?.addedAt,
            problem: null,
          },
        ]);
        // The sender greets the channel, linking back to this organization's settings.
        yield* Effect.promise(() =>
          eventually("the welcome post", async () =>
            identity
              .slackPosts()
              .some((post) => JSON.stringify(post.payload).includes(`organization=${tenant}`)),
          ),
        );

        const channel = {
          ...params,
          workspace: SlackWorkspaceId.make("T0DEVELOPMENT"),
          channel: SlackChannelId.make(sre),
        };
        const none = { _tag: "Chosen" as const, budgets: [], apps: [] };
        const changed = yield* admin.tenant.setSlackChannelAlerts({
          params: channel,
          payload: { alerts: none, accessChanges: false },
        });
        expect(changed.alerts).toEqual(none);
        const history = yield* member.tenant.history({ params, query: {} });
        expect(history.entries[0]?.change).toEqual({
          _tag: "SlackChannelAlertsChanged",
          workspace: "Development",
          channel: "#sre",
          before: { _tag: "All" },
          after: none,
          accessChangesBefore: false,
          accessChangesAfter: false,
        });
        expect(
          yield* member.tenant
            .setSlackChannelAlerts({
              params: channel,
              payload: { alerts: none, accessChanges: true },
            })
            .pipe(Effect.flip),
        ).toMatchObject({ _tag: "Forbidden" });
        expect(
          yield* admin.tenant
            .startSlackInstall({
              params,
              payload: {
                alerts: { _tag: "Chosen", budgets: [BudgetId.make("nope")], apps: [] },
                accessChanges: false,
              },
            })
            .pipe(Effect.flip),
        ).toMatchObject({ _tag: "UnknownBudget", budget: "nope" });
        // A channel that would get nothing is refused, as the client's own schema refuses it.
        const nothing = Effect.promise(() =>
          fetch(`${url}/tenants/${tenant}/slack-channels/T0DEVELOPMENT/${sre}`, {
            method: "PUT",
            headers: { authorization: `Bearer ${token}`, "content-type": "application/json" },
            body: JSON.stringify({ alerts: { _tag: "None" }, accessChanges: false }),
          }),
        );
        expect((yield* nothing).status).toBe(400);
        expect(
          Schema.decodeUnknownExit(ChannelPosts)({ alerts: { _tag: "None" }, accessChanges: false })
            ._tag,
        ).toBe("Failure");
        yield* admin.tenant.removeSlackChannel({ params: channel });
        expect(
          yield* admin.tenant.removeSlackChannel({ params: channel }).pipe(Effect.flip),
        ).toMatchObject({ _tag: "SlackChannelNotFound" });
        expect(yield* member.tenant.slackChannels({ params })).toEqual([]);
      }).pipe(Effect.provide(FetchHttpClient.layer)),
    WAITS,
  );

  it.live(
    "posts each access change to a channel that gets them, and never a key's secret",
    () =>
      Effect.gen(function* () {
        const tenant = yield* organization;
        const params = { tenant };
        const token = yield* session("admin");
        const admin = yield* clientWith(token);
        const member = yield* clientWith(yield* session("member"));

        yield* Effect.promise(() =>
          addSlackChannel(tenant, token, "#access", {
            alerts: { _tag: "None" },
            accessChanges: true,
          }),
        );
        const listed = yield* member.tenant.slackChannels({ params });
        expect(listed[0]).toMatchObject({ alerts: { _tag: "None" }, accessChanges: true });
        const created = yield* admin.tenant.createKey({
          params,
          payload: KeyRequest.make({
            name: "contract-ci",
            role: "spender",
            app: null,
            environment: DEFAULT_ENVIRONMENT,
          }),
        });

        const posted = (text: string) =>
          identity.slackPosts().some((post) => JSON.stringify(post.payload).includes(text));
        yield* Effect.promise(() =>
          eventually("the key's post", async () => posted("created spender key contract-ci")),
        );
        expect(posted(created.secret)).toBe(false);
      }).pipe(Effect.provide(FetchHttpClient.layer)),
    WAITS,
  );

  it.live(
    "marks a channel Slack stopped taking posts for",
    () =>
      Effect.gen(function* () {
        const tenant = yield* organization;
        const params = { tenant };
        const token = yield* session("admin");
        const member = yield* clientWith(yield* session("member"));

        yield* Effect.promise(() => addSlackChannel(tenant, token, "#archived"));

        // Its welcome is refused as an archived channel's post is, which marks it.
        yield* Effect.promise(() =>
          eventually("the archived channel's mark", async () => {
            const channels = await Effect.runPromise(
              member.tenant.slackChannels({ params }).pipe(Effect.provide(FetchHttpClient.layer)),
            );
            return channels[0]?.problem === "archived";
          }),
        );
      }).pipe(Effect.provide(FetchHttpClient.layer)),
    WAITS,
  );
}

describe("Tidegate server", () => {
  let stop: (() => Promise<void>) | undefined;
  beforeAll(async () => {
    const port = await freePort();
    url = `http://127.0.0.1:${port}`;
    stop = await start(port);
  }, 60_000);
  afterAll(async () => {
    await stop?.();
  });

  servesTheApp();
  describe("signing people in", signsPeopleIn);
  describe("signing people in with GitHub", signsPeopleInWithGitHub);
  describe("signing agents in", authorizesAgents);
  describe("MCP endpoint", servesMcp);
  describe("load gate", gatesTheLoad);
  describe("budget alerts", servesAlerts);
  describe("Slack channels", postsToSlack);
});

describe("Tidegate server sending mail", () => {
  let stop: (() => Promise<void>) | undefined;
  beforeAll(async () => {
    const port = await freePort();
    // Nothing listens at the SMTP server's port: each send fails, and the mail waits in the
    // outbox, where the test reads it.
    const smtp = await freePort();
    url = `http://127.0.0.1:${port}`;
    stop = await start(port, {
      SMTP_HOST: "127.0.0.1",
      SMTP_PORT: String(smtp),
      SMTP_TLS: "none",
      MAIL_FROM: "Tidegate <alerts@tidegate.test>",
    });
  }, 60_000);
  afterAll(async () => {
    await stop?.();
  });

  it.live("confirms an organization's alert address from the link mailed to it, once", () =>
    Effect.gen(function* () {
      const tenant = yield* organization;
      const params = { tenant };
      const admin = yield* clientWith(yield* session("admin"));
      const member = yield* clientWith(yield* session("member"));
      const anyone = yield* clientWith();
      expect(yield* anyone.features()).toEqual({ mail: true, slack: true, githubApp: null });

      const set = yield* admin.tenant.setAlertAddress({
        params,
        payload: { address: "alerts@example.test" },
      });
      const { rows } = yield* Effect.promise(() =>
        pool.query<{ recipient: string; body: string }>(
          "SELECT recipient, body FROM outbox WHERE tenant_id = $1",
          [tenant],
        ),
      );
      const token = /confirm-alert-address\?token=(\S+)/.exec(rows[0]?.body ?? "")?.[1] ?? "";
      const confirmed = yield* anyone.confirmAlertAddress({ payload: { token } });

      expect(set).toEqual({ address: "alerts@example.test", confirmed: false });
      expect(rows.map((row) => row.recipient)).toEqual(["alerts@example.test"]);
      expect(confirmed).toEqual({ organization: "Test", address: "alerts@example.test" });
      expect(
        yield* anyone.confirmAlertAddress({ payload: { token } }).pipe(Effect.flip),
      ).toMatchObject({ _tag: "ConfirmationNotFound" });
      expect(yield* member.tenant.alertAddress({ params })).toEqual({
        address: "alerts@example.test",
        confirmed: true,
      });
      yield* admin.tenant.removeAlertAddress({ params });
      expect(yield* member.tenant.alertAddress({ params })).toEqual({
        address: null,
        confirmed: false,
      });
    }).pipe(Effect.provide(FetchHttpClient.layer)),
  );
});

describe("Tidegate server starting", () => {
  it("stops cleanly when asked to while it is still starting", async () => {
    const client = await clientBuild();
    // The server checks the schema's version as it starts; holding schema_migrations makes it
    // wait there.
    const locker = await pool.connect();
    try {
      await locker.query("BEGIN");
      await locker.query("LOCK TABLE schema_migrations IN ACCESS EXCLUSIVE MODE");
      const port = await freePort();
      const server = launchServer({
        bin: inject("tidegateBin"),
        databaseUrl: inject("databaseUrl"),
        port,
        origin: `http://127.0.0.1:${port}`,
        identity,
        clientDir: client,
      });
      const waiting = async () => {
        const { rows } = await pool.query<{ waiting: number }>(
          `SELECT count(*)::int AS waiting FROM pg_stat_activity
           WHERE datname = current_database() AND application_name LIKE 'tidegate-%'
             AND wait_event_type = 'Lock'`,
        );
        return rows[0]?.waiting ?? 0;
      };
      const deadline = Date.now() + 10_000;
      while ((await waiting()) === 0) {
        if (Date.now() > deadline)
          throw new Error(`it never waited on the schema\n${server.output()}`);
        await new Promise((resolve) => setTimeout(resolve, 20));
      }

      // Asked to stop before it serves, it starts, then drains at once and exits cleanly, rather
      // than being killed by the signal (or, as a container's first process, ignoring it).
      server.child.kill("SIGTERM");
      await locker.query("COMMIT");
      expect(await server.exited, server.output()).toEqual({ code: 0, signal: null });
      expect(server.output()).toContain("Stopped");
    } finally {
      locker.release();
      await rm(client, { recursive: true, force: true });
    }
  }, 30_000);
});
