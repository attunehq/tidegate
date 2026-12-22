import { Schema } from "effect";
import { setTimeout } from "node:timers/promises";
import pg from "pg";
import { type Browser, chromium, type Locator, type Page, type Route } from "playwright-core";
import { afterAll, beforeAll, describe, expect, inject, it } from "vitest";
import { GUIDE, guidePage, SUPPORT_EMAIL, SUPPORT_URL } from "../src/guide.ts";
import { DEVELOPMENT, startDevIdentity } from "../tools/dev-identity.ts";
import { seedDevelopment } from "../tools/seed-development.ts";
import { freePort, startServer } from "../tools/tidegate-server.ts";

/**
 * The app in a browser, as the image serves it: the server's binary (`tidegate serve`) serving
 * the web app's build, with the stand-in for Google and GitHub (`tools/dev-identity.ts`) as its
 * identity provider. Two people share the development organization: an admin and a member. They
 * sign in as they would with Google: the app sends them to choose how, then to the stand-in, they
 * choose who they are, and the server signs them in and sends them back. The server's state is the test's own, so every run
 * starts with an empty tenant: a fresh Postgres database (`tools/test-database.ts`), seeded as
 * `pnpm dev` seeds its own (`tools/seed-development.ts`).
 *
 * It needs Chromium for Playwright (`pnpm exec playwright-core install chromium`).
 */

const tenant = DEVELOPMENT.organization.id;

let stop: (() => Promise<void>) | undefined;
let browser: Browser | undefined;
let origin = "";

/** How long before a midnight UTC the tests wait for it, rather than start: longer than they take. */
const RUN_MS = 5 * 60_000;

beforeAll(async () => {
  // The tests' daily budgets count spend by the UTC day, so what they reserve has to stay in the
  // window they read.
  const left = 86_400_000 - (Date.now() % 86_400_000);
  if (left < RUN_MS) await setTimeout(left);
  const port = await freePort();
  origin = `http://127.0.0.1:${port}`;
  stop = await server(port);
  browser = await chromium.launch();
}, RUN_MS + 120_000);

afterAll(async () => {
  await browser?.close();
  await stop?.();
});

/** The server's binary on `port`, over the run's database, seeded with the development people. */
async function server(port: number): Promise<() => Promise<void>> {
  const databaseUrl = inject("databaseUrl");
  const database = new pg.Client({ connectionString: databaseUrl });
  await database.connect();
  try {
    await seedDevelopment(database);
  } finally {
    await database.end();
  }
  const identity = await startDevIdentity([DEVELOPMENT.admin, DEVELOPMENT.member]);
  // Mail on, to an SMTP server that isn't there: each mail fails and waits in the outbox, where
  // the test reads the link that confirms an alert address (`confirmationLink`).
  const smtp = await freePort();
  const running = await startServer({
    bin: inject("tidegateBin"),
    databaseUrl,
    port,
    origin,
    identity,
    clientDir: inject("clientDir"),
    env: {
      SMTP_HOST: "127.0.0.1",
      SMTP_PORT: String(smtp),
      SMTP_TLS: "none",
      MAIL_FROM: "Tidegate <alerts@tidegate.test>",
    },
  }).catch(async (error: unknown) => {
    await identity.close();
    throw error;
  });
  return async () => {
    const { exit, output } = await running.stop();
    await identity.close();
    expect(exit, output).toEqual({ code: 0, signal: null });
  };
}

/**
 * The path and query of the link the server mailed `address` to confirm it, the newest, read from
 * the outbox, where every mail waits since the server's SMTP server isn't there.
 */
async function confirmationLink(address: string): Promise<string> {
  const database = new pg.Client({ connectionString: inject("databaseUrl") });
  await database.connect();
  try {
    const { rows } = await database.query<{ body: string }>(
      "SELECT body FROM outbox WHERE recipient = $1 ORDER BY id DESC LIMIT 1",
      [address],
    );
    const link = /\/confirm-alert-address\?token=\S+/.exec(rows[0]?.body ?? "")?.[0];
    if (link === undefined) throw new Error(`no confirmation was mailed to ${address}`);
    return link;
  } finally {
    await database.end();
  }
}

/** The subjects of the invitations mailed to `address`, oldest first, read from the outbox. */
async function invitationsTo(address: string): Promise<string[]> {
  const database = new pg.Client({ connectionString: inject("databaseUrl") });
  await database.connect();
  try {
    const { rows } = await database.query<{ subject: string }>(
      "SELECT subject FROM outbox WHERE recipient = $1 AND kind = 'invitation' ORDER BY id",
      [address],
    );
    return rows.map((row) => row.subject);
  } finally {
    await database.end();
  }
}

/** The row of the budget `id`, by its heading, so another id that contains it isn't matched. */
function budgetCard(page: Page, id: string) {
  return page
    .locator("article")
    .filter({ has: page.getByRole("heading", { name: id, exact: true }) });
}

/** The row of the meter `id` on the Meters page, by its heading. */
function meterRow(page: Page, id: string) {
  return page.getByRole("article", { name: id, exact: true });
}

/** Picks `option` from the dropdown `trigger` opens, whose list sits apart from it, on the page. */
async function pick(page: Page, trigger: Locator, option: string) {
  await trigger.click();
  await page.getByRole("option", { name: option, exact: true }).click();
}

/** The page's search params, as a record. */
function searchOf(page: Page): Record<string, string> {
  return Object.fromEntries(new URL(page.url()).searchParams);
}

/** Opens New budget's form, by hand rather than with an agent, and returns its dialog. */
async function budgetForm(page: Page): Promise<Locator> {
  await page.getByRole("button", { name: "New budget" }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("button", { name: "Set up manually" }).click();
  return dialog;
}

/** Opens New meter's form, by hand rather than with an agent, and returns its dialog. */
async function meterForm(page: Page): Promise<Locator> {
  await openSetting(page, "Meters");
  await page.getByRole("button", { name: "New meter" }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("button", { name: "Set up manually" }).click();
  return dialog;
}

/**
 * Defines a budget through the API as the person signed in on `page`, with the session the page
 * holds, as an agent would: the way to a budget in a meter's units, which the form doesn't offer.
 * Reloads the page, so it shows the budget.
 */
async function defineThroughApi(page: Page, definition: object) {
  const session = await page.evaluate(() => globalThis.localStorage.getItem("tidegate:session"));
  const response = await fetch(`${origin}/tenants/${tenant}/budgets`, {
    method: "POST",
    headers: { authorization: `Bearer ${session}`, "content-type": "application/json" },
    body: JSON.stringify(definition),
  });
  expect(response.status, await response.clone().text()).toBe(200);
  await page.reload();
}

/** Opens the form's Advanced fields. */
async function advanced(dialog: Locator) {
  await dialog.locator("summary", { hasText: "Advanced" }).click();
}

/**
 * Answers the open question with `answer`, and waits for it to close, as it does once the change
 * lands. While it is open, the page behind it is hidden from the roles these tests find it by.
 */
async function confirmed(page: Page, answer: string) {
  const question = page.getByRole("alertdialog");
  await question.getByRole("button", { name: answer }).click();
  await question.waitFor({ state: "hidden" });
}

/** Picks `action` from the menu at the end of a row, such as a budget's, a meter's, or a key's. */
async function choose(page: Page, row: Locator, action: string) {
  await row.getByRole("button", { name: /^Actions for / }).click();
  await page.getByRole("menuitem", { name: action, exact: true }).click();
}

type Who = "admin" | "member";

/** Chooses `provider` on the app's sign-in page, which goes on to the provider's stand-in. */
async function continueWith(page: Page, provider: "Google" | "GitHub") {
  await page.getByRole("heading", { name: "Sign in to Tidegate" }).waitFor();
  await page.getByRole("link", { name: `Continue with ${provider}` }).click();
  await page.getByRole("heading", { name: "Sign in as" }).waitFor();
}

/** Chooses `who` on a provider's stand-in, which sends the browser back through the server. */
async function chooseOnStandIn(page: Page, who: Who) {
  const person = DEVELOPMENT[who];
  await page.getByRole("heading", { name: "Sign in as" }).waitFor();
  await page.getByRole("button", { name: `${person.name} · ${person.email}` }).click();
}

/** A new browser, signed in as `who`, on `path`, which it asked for before signing in. */
async function signedIn(who: Who, path = "/budgets"): Promise<Page> {
  if (browser === undefined) throw new Error("the browser is not ready");
  const page = await (await browser.newContext()).newPage();
  // The app takes the time from the browser, and says a budget is on pace to run out when enough of
  // its window is left. An hour before the day ends, UTC, none here is, whenever the tests run.
  await page.clock.setFixedTime(new Date().setUTCHours(23, 0, 0, 0));
  await page.goto(`${origin}${path}`);
  await continueWith(page, "Google");
  await chooseOnStandIn(page, who);
  await page.waitForURL(`${origin}${path}`);
  return page;
}

/** Opens one of the organization's settings, from the sidebar unless Settings is open already. */
async function openSetting(
  page: Page,
  name: "Meters" | "Apps" | "Keys" | "People" | "Alerts" | "History" | "Your account",
) {
  const settings = page.getByRole("navigation", { name: "Settings" });
  if (!(await settings.isVisible())) {
    await page
      .getByRole("navigation", { name: "Pages" })
      .getByRole("link", { name: "Settings" })
      .click();
    await page.waitForURL(`${origin}/settings/meters`);
  }
  await settings.getByRole("link", { name, exact: true }).click();
}

const run = Date.now().toString(36);
const meter = `tokens-${run}`;

describe("the app", () => {
  it("signs a person in with Google, back to the page they asked for, and out again", async () => {
    const page = await signedIn("member", "/settings/meters");
    await page.getByRole("heading", { name: "Meters" }).waitFor();
    // A settings page's address from before Settings still opens it.
    await page.goto(`${origin}/keys`);
    await page.waitForURL(`${origin}/settings/keys`);
    await page.getByRole("heading", { name: "Keys" }).waitFor();
    // The sidebar's Settings stays lit on every settings page.
    expect(
      await page
        .getByRole("navigation", { name: "Pages" })
        .getByRole("link", { name: "Settings" })
        .getAttribute("aria-current"),
    ).toBe("page");
    // Tidegate's own address opens the first page, Spend.
    await page.goto(origin);
    await page.waitForURL(`${origin}/spend`);
    await page.getByRole("heading", { name: "Spend" }).waitFor();
    const header = page.getByRole("banner");
    await header.getByText(DEVELOPMENT.organization.name).waitFor();
    await header.getByRole("button", { name: "Account" }).click();
    await page.getByText(DEVELOPMENT.member.email).waitFor();
    await page.getByRole("menuitem", { name: "Sign out" }).click();
    // Signing out lands on Tidegate's own address, which opens the first page, and the session
    // is gone, so the app asks how to sign in again, there and on any other page.
    await page.waitForURL(`${origin}/sign-in?return_to=%2Fspend`);
    await page.goto(`${origin}/budgets`);
    await page.getByRole("heading", { name: "Sign in to Tidegate" }).waitFor();
    await page.context().close();
  });

  it("links a person's GitHub account, which then signs them in", async () => {
    const page = await signedIn("admin", "/settings/account");
    await page.getByRole("heading", { name: "Your account" }).waitFor();
    await page.getByRole("button", { name: "Link GitHub" }).click();
    await chooseOnStandIn(page, "admin");
    await page.waitForURL(`${origin}/settings/account`);
    await page.getByRole("button", { name: "Link another GitHub account" }).waitFor();
    const header = page.getByRole("banner");
    await header.getByRole("button", { name: "Account" }).click();
    await page.getByRole("menuitem", { name: "Sign out" }).click();
    await page.waitForURL(`${origin}/sign-in?return_to=%2Fspend`);
    // GitHub now signs them in, as the same person, back to the page they asked for.
    await page.goto(`${origin}/budgets`);
    await continueWith(page, "GitHub");
    await chooseOnStandIn(page, "admin");
    await page.waitForURL(`${origin}/budgets`);
    await header.getByRole("button", { name: "Account" }).click();
    await page.getByText(DEVELOPMENT.admin.email).waitFor();
    await page.context().close();
  });

  it("turns away someone no organization added", async () => {
    if (browser === undefined) throw new Error("the browser is not ready");
    const page = await (await browser.newContext()).newPage();
    await page.goto(`${origin}/budgets`);
    await continueWith(page, "Google");
    await page.getByLabel("Email").fill("stranger@example.test");
    await page.getByRole("button", { name: "Sign in", exact: true }).click();
    await page.getByRole("heading", { name: "Not in Tidegate yet" }).waitFor();
    expect(await page.locator("body").innerText()).toContain("stranger@example.test");
    await page.context().close();
  });

  it("is sent compressed to a browser that accepts it", async () => {
    if (browser === undefined) throw new Error("the browser is not ready");
    const page = await (await browser.newContext()).newPage();
    const scripts: Promise<{ path: string; size: number; encoding: string | undefined }>[] = [];
    page.on("response", (response) => {
      const path = new URL(response.url()).pathname;
      if (!path.startsWith("/assets/") || !path.endsWith(".js")) return;
      scripts.push(
        Promise.all([response.allHeaders(), response.body()]).then(([headers, body]) => ({
          path,
          size: body.length,
          encoding: headers["content-encoding"],
        })),
      );
    });
    // Signed out, the app loads, then sends the person to sign in, and back to the same place,
    // fragment and all, as a mailed link to one budget needs.
    await page.goto(`${origin}/budgets#budget-daily`);
    await page.getByRole("heading", { name: "Sign in to Tidegate" }).waitFor();
    expect(new URL(page.url()).searchParams.get("return_to")).toBe("/budgets#budget-daily");
    // The build compresses every script over 1 KB (`vite.config.ts`).
    const large = (await Promise.all(scripts)).filter((script) => script.size > 1024);
    expect(large.length).toBeGreaterThan(0);
    for (const script of large) expect(script.encoding, script.path).toBe("br");
    await page.context().close();
  });

  it("lets an admin define meters, prices, and budgets, make keys, and see their spend and history", async () => {
    const page = await signedIn("admin");

    // Defined with its price, $2.50 per thousand tokens from the start; a budget on it can wait.
    let dialog = await meterForm(page);
    await dialog.getByLabel("ID").fill(meter);
    await dialog.getByLabel("Vendor", { exact: true }).fill("openai");
    await dialog.getByLabel("Vendor meter").fill("input_tokens");
    await dialog.getByLabel("Dollars", { exact: true }).fill("2.50");
    await pick(page, dialog.getByLabel("Per"), "per 1K units");
    await dialog.getByRole("button", { name: "Create meter and price" }).click();
    await dialog.getByText(`${meter} is ready. Add a budget?`).waitFor();
    await dialog.getByRole("button", { name: "Not now" }).click();
    await dialog.waitFor({ state: "hidden" });
    const tokens = meterRow(page, meter);
    await tokens.getByText("$2.50 per 1,000").waitFor();

    // A price set by mistake, removed again.
    await choose(page, tokens, "Set price");
    dialog = page.getByRole("dialog");
    await dialog.getByLabel("Dollars", { exact: true }).fill("9");
    await dialog.getByLabel("Starts (UTC)").fill("2100-01-01T00:00");
    await dialog.getByRole("button", { name: "Save price" }).click();
    await dialog.waitFor({ state: "hidden" });
    // The first price is the price now, and the mistake the one it changes to next.
    await tokens.getByText("then $9.00 each from Jan 1, 2100").waitFor();
    await choose(page, tokens, "Remove price from Jan 1, 2100");
    await confirmed(page, "Remove price");
    await tokens.getByText("then $9.00 each from Jan 1, 2100").waitFor({ state: "detached" });
    const shown = await tokens.innerText();
    expect(shown).toContain("$2.50 per 1,000");
    expect(shown).not.toContain("$9.00");

    // The form refuses what the API's schema refuses, before anything is sent.
    await page.getByRole("link", { name: "Budgets", exact: true }).click();
    // With an agent, the dialog says how to connect it, and builds a prompt to hand it.
    await page.getByRole("button", { name: "New budget" }).click();
    dialog = page.getByRole("dialog");
    await dialog.getByRole("button", { name: "Set up with your agent" }).click();
    await dialog.getByText(`claude mcp add --transport http tidegate ${origin}/mcp`).waitFor();
    await dialog.getByRole("button", { name: "Copy prompt" }).waitFor();
    await page.keyboard.press("Escape");
    await dialog.waitFor({ state: "hidden" });

    dialog = await budgetForm(page);
    await dialog.getByRole("checkbox", { name: meter, exact: true }).check();
    // A name is trimmed, so one of spaces alone is none.
    await dialog.getByLabel("Name").fill("   ");
    await dialog.getByLabel("Limit").fill("250");
    await dialog.getByRole("button", { name: "Create budget" }).click();
    expect(await dialog.getByRole("alert").innerText()).toContain('["name"]');

    await dialog.getByLabel("Name").fill("summaries");
    await advanced(dialog);
    await dialog.getByLabel("Labels").fill("job=summary");
    await dialog.getByLabel("Split by").fill("member");
    await dialog.getByRole("button", { name: "Create budget" }).click();
    await dialog.waitFor({ state: "hidden" });
    // In the meter's units, through the API, as an agent would.
    await defineThroughApi(page, {
      id: "daily",
      meters: [meter],
      unit: "units",
      limit: 5000,
      app: null,
      environment: null,
      labels: {},
      splitBy: [],
      window: {
        length: { _tag: "Duration", milliseconds: 86_400_000 },
        anchor: Date.UTC(2026, 9, 1),
      },
    });
    await budgetCard(page, "daily").waitFor();

    // A key's secret is shown once, then spends.
    await openSetting(page, "Keys");
    await page.getByRole("button", { name: "New key" }).click();
    dialog = page.getByRole("dialog");
    await dialog.getByLabel("Name").fill("summarizer");
    await dialog.getByRole("button", { name: "Create key" }).click();
    const secret = await page
      .getByRole("dialog")
      .getByLabel("Secret", { exact: true })
      .inputValue();
    expect(secret).toMatch(/^tg_/);
    // A stray Escape keeps it open, since closing it loses the secret; only Done closes it.
    await page.keyboard.press("Escape");
    expect(await page.getByRole("dialog").getByLabel("Secret", { exact: true }).inputValue()).toBe(
      secret,
    );
    expect(await page.getByRole("dialog").innerText()).toContain(
      `/tenants/${DEVELOPMENT.organization.id}/access`,
    );
    await page.getByRole("button", { name: "Done" }).click();
    await page.getByRole("cell", { name: /^summarizer/ }).waitFor();
    for (const [id, member, tokens] of [
      ["a", "alice", 1200],
      ["b", "bob", 4100],
      ["c", "alice", 300],
    ] as const) {
      await fetch(`${origin}/tenants/${tenant}/reservations`, {
        method: "POST",
        headers: { authorization: `Bearer ${secret}`, "content-type": "application/json" },
        body: JSON.stringify({
          id,
          quantities: { [meter]: tokens },
          labels: { job: "summary", member },
        }),
      });
    }

    // Bob's reservation would have taken the daily budget past its limit, so neither counts it.
    await page.getByRole("link", { name: "Budgets", exact: true }).click();
    const daily = budgetCard(page, "daily");
    const summaries = budgetCard(page, "summaries");
    await daily.getByText("1,500").waitFor();
    expect(await daily.innerText()).toContain("$3.75 of $12.50");
    // Each member has the whole limit, and a row of their own for their spend against it, folded
    // under the budget's until it is opened.
    expect(await summaries.innerText()).toContain("$250.00 each");
    await summaries.getByRole("button", { name: "1 member" }).click();
    expect(await summaries.innerText()).toMatch(/alice\s*1%\s*\$3\.75 of \$250\.00/);
    expect(await summaries.getByText("bob").count()).toBe(0);

    await choose(page, daily, "Change limit");
    dialog = page.getByRole("dialog");
    await dialog.getByLabel("Limit").fill("8000");
    await dialog.getByRole("button", { name: "Save limit" }).click();
    await daily.getByText("of 8,000").waitFor();
    expect(await daily.innerText()).toContain("$3.75 of $20.00");

    // A budget in dollars, as the form defines every one, counts each reservation at the price
    // when it was made, and shows no units: 1,500 tokens at $2.50 a thousand.
    dialog = await budgetForm(page);
    await dialog.getByRole("checkbox", { name: meter, exact: true }).check();
    await dialog.getByLabel("Limit").fill("20.005");
    // A custom window of a day from a midnight UTC is a daily one, shown in either time zone.
    await pick(page, dialog.getByLabel("Resets", { exact: true }), "Custom");
    expect(await dialog.getByLabel("How many").inputValue()).toBe("1");
    const start = dialog.getByLabel("Start time");
    await start.fill("2026-10-01T00:00");
    await dialog.locator("label", { hasText: /^Local$/ }).click();
    expect(await start.inputValue()).not.toBe("");
    await dialog.locator("label", { hasText: /^UTC$/ }).click();
    expect(await start.inputValue()).toBe("2026-10-01T00:00");
    // Trying a preset and coming back keeps what was set.
    await pick(page, dialog.getByLabel("Resets", { exact: true }), "Daily");
    await pick(page, dialog.getByLabel("Resets", { exact: true }), "Custom");
    expect(await dialog.getByLabel("Start time").inputValue()).toBe("2026-10-01T00:00");
    await dialog.locator("label", { hasText: /^Local$/ }).click();
    expect(await dialog.getByLabel("Name").inputValue()).toBe(`${meter} daily`);
    // Cleared, it stays cleared as it's typed into, rather than bringing the suggestion back.
    await dialog.getByLabel("Name").fill("");
    await dialog.getByLabel("Name").pressSequentially("daily-dollars");
    expect(await dialog.getByLabel("Name").inputValue()).toBe("daily-dollars");
    await dialog.getByRole("button", { name: "Create budget" }).click();
    await dialog.waitFor({ state: "hidden" });
    const inDollars = budgetCard(page, "daily-dollars");
    // Spend reads to the cent, cut off; the title holds the exact amounts.
    await inDollars.getByTitle("$3.75 of $20.005").waitFor();
    expect(await inDollars.getByTitle("$3.75 of $20.005").innerText()).toBe("$3.75 of $20.00");
    expect(await inDollars.innerText()).not.toContain("1,500");

    // A budget within daily-dollars, its limit divided evenly: $10, $5 for each member. With
    // daily-dollars's windows, it counts the spend already in this one.
    dialog = await budgetForm(page);
    await dialog.getByLabel("Name").fill("daily-summaries");
    await dialog.getByRole("checkbox", { name: meter, exact: true }).check();
    await pick(page, dialog.getByLabel("Resets", { exact: true }), "Daily");
    await advanced(dialog);
    await dialog.getByLabel("Labels").fill("job=summary");
    await dialog.getByLabel("Split by").fill("member");
    await dialog.getByLabel("Limit").fill("10");
    await dialog.getByLabel("Divide evenly among").fill("2");
    // Before it's defined, the form says what it will start with: Alice's $3.75 of her $5.00.
    await dialog
      .locator("p", {
        hasText:
          /^Already spent since .+: up to ~\$3\.75 for one member\. Each starts with at least ~\$1\.25 remaining\.$/,
      })
      .waitFor();
    await dialog.getByRole("button", { name: "Create budget" }).click();
    await dialog.waitFor({ state: "hidden" });
    const narrower = budgetCard(page, "daily-summaries");
    await narrower.waitFor();
    const text = await narrower.innerText();
    // What it counts beyond daily-dollars, whose windows it shares, so it names none of its own.
    expect(text).toMatch(/job=summary\s*·\s*per member\s*75%\s*\$5\.00 each/);
    await narrower.getByRole("button", { name: "1 member" }).click();
    expect(await narrower.innerText()).toMatch(/alice\s*75%\s*\$3\.75 of \$5\.00/);
    // Within daily-dollars, as its panel says, and daily-dollars's says the other way round.
    await narrower.getByRole("button", { name: "daily-summaries", exact: true }).click();
    const panel = page.getByRole("dialog", { name: "daily-summaries" });
    expect(await panel.innerText()).toMatch(/Parent budget\s*daily-dollars\b/);
    await panel.getByRole("button", { name: "daily-dollars", exact: true }).click();
    expect(await page.getByRole("dialog", { name: "daily-dollars" }).innerText()).toMatch(
      /Sub-budgets\s*daily-summaries/,
    );
    expect(
      await page
        .getByRole("dialog", { name: "daily-dollars" })
        .getByRole("button", { name: "Duplicate" })
        .count(),
    ).toBe(1);
    // The panel is in the address, by the id Tidegate chose, which it shows. Moving to another
    // budget in it replaces the entry, so Back closes it, to where the list was scrolled, and
    // Escape does as Back does.
    const chosen = searchOf(page)["budget"] ?? "";
    expect(chosen).toMatch(/^bgt_[0-9a-z]{10}$/);
    expect(searchOf(page)).toEqual({ budget: chosen });
    expect(await page.getByRole("dialog", { name: "daily-dollars" }).innerText()).toMatch(
      new RegExp(`ID\\s*${chosen}`),
    );
    await page.goBack();
    await page.getByRole("dialog").waitFor({ state: "hidden" });
    expect(searchOf(page)).toEqual({});
    await page.setViewportSize({ width: 1280, height: 360 });
    await page.evaluate("window.scrollTo(0, document.body.scrollHeight)");
    await narrower.getByRole("button", { name: "daily-summaries", exact: true }).click();
    await panel.waitFor();
    const scrolled = await page.evaluate<number>("window.scrollY");
    expect(scrolled).toBeGreaterThan(0);
    await page.keyboard.press("Escape");
    await page.getByRole("dialog").waitFor({ state: "hidden" });
    expect(searchOf(page)).toEqual({});
    expect(await page.evaluate<number>("window.scrollY")).toBe(scrolled);
    await page.setViewportSize({ width: 1280, height: 720 });
    // A link opens the same budget, and closing it leaves the page; a budget the organization
    // doesn't have opens nothing.
    await page.goto(`${origin}/budgets?budget=daily`);
    await page.getByRole("dialog", { name: "daily" }).waitFor();
    await page.keyboard.press("Escape");
    await page.getByRole("dialog").waitFor({ state: "hidden" });
    expect(page.url()).toBe(`${origin}/budgets`);
    await page.goto(`${origin}/budgets?budget=nowhere`);
    await narrower.waitFor();
    expect(await page.getByRole("dialog").count()).toBe(0);
    // A meter's link to its budgets still lands on them, and the panel keeps that link's place.
    await openSetting(page, "Meters");
    await meterRow(page, meter)
      .getByRole("link", { name: /budgets?$/ })
      .click();
    await page.waitForURL(`${origin}/budgets#meter-${meter}`);
    await budgetCard(page, "daily").getByRole("button", { name: "daily", exact: true }).click();
    await page.getByRole("dialog", { name: "daily" }).waitFor();
    expect(page.url()).toBe(`${origin}/budgets?budget=daily#meter-${meter}`);
    await page.keyboard.press("Escape");
    await page.getByRole("dialog").waitFor({ state: "hidden" });
    expect(page.url()).toBe(`${origin}/budgets#meter-${meter}`);

    // Frozen, it says so beside its name, until it is unfrozen. It refuses everything it counts, so
    // the top of the page lists it among the budgets that need attention, and opens its panel.
    const needs = page.getByRole("region", { name: "Needs attention" });
    const flaggedRow = needs.getByRole("button", { name: /^daily-summaries · / });
    expect(await flaggedRow.count()).toBe(0);
    await choose(page, narrower, "Freeze budget");
    await confirmed(page, "Freeze budget");
    await narrower.getByText("Frozen", { exact: true }).waitFor();
    expect(await flaggedRow.innerText()).toContain("Frozen");
    await flaggedRow.click();
    await page.getByRole("dialog", { name: "daily-summaries" }).waitFor();
    await page.keyboard.press("Escape");
    await page.getByRole("dialog").waitFor({ state: "hidden" });
    await choose(page, narrower, "Unfreeze budget");
    await confirmed(page, "Unfreeze budget");
    await narrower.getByText("Frozen", { exact: true }).waitFor({ state: "detached" });
    expect(await flaggedRow.count()).toBe(0);

    // Archived, it leaves the list for the archived budgets below it, until it is restored.
    await choose(page, narrower, "Archive budget");
    await confirmed(page, "Archive budget");
    const archived = page.getByRole("region", { name: "Archived budgets" });
    await archived.getByRole("button", { name: "1 archived budget" }).click();
    const shelved = archived
      .locator("article")
      .filter({ has: page.getByRole("heading", { name: "daily-summaries", exact: true }) });
    // Archived or not, duplicated as new, the form has every field of its definition, to change
    // before the new one is defined, under a name of its own: an archived budget's name is free,
    // but the suggestion steers clear of it, so restoring that one doesn't clash.
    await choose(page, shelved, "Duplicate");
    dialog = page.getByRole("dialog", { name: "New budget" });
    expect(await dialog.getByLabel("Name").inputValue()).toBe("daily-summaries 2");
    expect(await dialog.getByRole("checkbox", { name: meter, exact: true }).isChecked()).toBe(true);
    expect(await dialog.getByLabel("Limit").inputValue()).toBe("5.00");
    expect(await dialog.getByLabel("Resets", { exact: true }).innerText()).toContain("Daily");
    expect(await dialog.getByLabel("Labels").inputValue()).toBe("job=summary");
    expect(await dialog.getByLabel("Split by").inputValue()).toBe("member");
    await dialog.getByLabel("Limit").fill("7.50");
    await dialog.getByRole("button", { name: "Create budget" }).click();
    await dialog.waitFor({ state: "hidden" });
    const copy = budgetCard(page, "daily-summaries 2");
    await copy.getByText("$7.50 each").waitFor();
    await choose(page, shelved, "Restore budget");
    await confirmed(page, "Restore budget");
    await archived.waitFor({ state: "detached" });
    await narrower.waitFor();

    // Renamed, it keeps its id; a name another budget has, in any case, is refused.
    await choose(page, copy, "Rename");
    dialog = page.getByRole("dialog");
    await dialog.getByLabel("Name").fill("Daily-Summaries");
    await dialog.getByRole("button", { name: "Rename" }).click();
    expect(await dialog.getByRole("alert").innerText()).toBe(
      "A budget named “daily-summaries” already exists. Rename or archive it first.",
    );
    await dialog.getByLabel("Name").fill("  Summaries, each member  ");
    await dialog.getByRole("button", { name: "Rename" }).click();
    await dialog.waitFor({ state: "hidden" });
    await budgetCard(page, "Summaries, each member").getByText("$7.50 each").waitFor();

    await openSetting(page, "Keys");
    await page.getByRole("button", { name: "New key" }).click();
    dialog = page.getByRole("dialog");
    await dialog.getByLabel("Name").fill("retired");
    await dialog.getByLabel("Environment").fill("staging");
    await pick(page, dialog.getByLabel("Role"), "Manager");
    await dialog.getByRole("button", { name: "Create key" }).click();
    await page.getByRole("button", { name: "Done" }).click();
    const retired = page.getByRole("row", { name: /retired/ });
    await retired.getByRole("cell", { name: "staging" }).waitFor();
    await choose(page, retired, "Revoke key");
    await confirmed(page, "Revoke key");
    await retired.waitFor({ state: "detached" });

    await openSetting(page, "History");
    const history = page.getByRole("main");
    await history.getByText("revoked manager key").waitFor();
    const changes = (await history.getByRole("listitem").allInnerTexts()).map((text) =>
      text.replace(/^.*\n+/, ""),
    );
    expect(changes).toEqual([
      "Ada Admin revoked manager key retired in staging.",
      "Ada Admin created manager key retired in staging.",
      "Ada Admin renamed budget daily-summaries 2 to Summaries, each member.",
      "Ada Admin restored budget daily-summaries.",
      "Ada Admin created budget daily-summaries 2 on tokens-" +
        run +
        " with a $7.50 limit for job=summary split by member. Daily.",
      "Ada Admin archived budget daily-summaries.",
      "Ada Admin unfroze budget daily-summaries.",
      "Ada Admin froze budget daily-summaries.",
      "Ada Admin created budget daily-summaries on tokens-" +
        run +
        " with a $5.00 limit for job=summary split by member. Daily.",
      "Ada Admin created budget daily-dollars on tokens-" + run + " with a $20.005 limit. Daily.",
      "Ada Admin changed limit on daily from 5,000 to 8,000.",
      "Ada Admin created spender key summarizer in production.",
      "Ada Admin created budget daily on tokens-" + run + " with a 5,000 limit. Daily.",
      "Ada Admin created budget summaries on tokens-" +
        run +
        " with a $250.00 limit for job=summary split by member. Monthly.",
      `Ada Admin removed price for ${meter} ($9.00 each, from Jan 1, 2100).`,
      `Ada Admin set price for ${meter} to $9.00 each (from Jan 1, 2100).`,
      `Ada Admin set price for ${meter} to $2.50 per 1,000 (from the start).`,
      `Ada Admin created meter ${meter} (openai: input_tokens).`,
    ]);
  });

  it("lets an admin remove a meter with its budgets and prices, but not one with spend", async () => {
    const page = await signedIn("admin");
    const spare = `spare-${run}`;

    // A meter and its price, then, from the same dialog, a budget on it, the meter checked: once
    // the list of meters has it, however slow that is to come back.
    const slowMeters = async (route: Route) => {
      if (route.request().method() === "GET") await setTimeout(1_000);
      await route.fallback();
    };
    await page.route(/\/meters$/, slowMeters);
    let dialog = await meterForm(page);
    await dialog.getByLabel("ID").fill(spare);
    await dialog.getByLabel("Vendor", { exact: true }).fill("openai");
    await dialog.getByLabel("Vendor meter").fill("output_tokens");
    await dialog.getByLabel("Dollars", { exact: true }).fill("10");
    await dialog.getByRole("button", { name: "Create meter and price" }).click();
    await dialog.getByRole("button", { name: "Set up manually" }).click();
    dialog = page.getByRole("dialog", { name: "New budget" });
    await dialog.getByLabel("Name").waitFor();
    const checked = dialog.getByRole("checkbox", { name: spare, exact: true });
    expect(await checked.count()).toBe(1);
    expect(await checked.isChecked()).toBe(true);
    expect(await dialog.getByLabel("Name").inputValue()).toBe(`${spare} monthly`);
    await page.unroute(/\/meters$/, slowMeters);
    await dialog.getByLabel("Name").fill("spare-monthly");
    await dialog.getByLabel("Limit").fill("10");
    await dialog.getByRole("button", { name: "Create budget" }).click();
    await dialog.waitFor({ state: "hidden" });

    await page.getByRole("link", { name: "Budgets", exact: true }).click();
    await budgetCard(page, "spare-monthly").waitFor();

    // Both of openai's meters, checked at once, the search narrowing the list to them first, and
    // still sent once it no longer shows them.
    dialog = await budgetForm(page);
    await dialog.getByLabel("Name").fill("openai-both");
    const search = dialog.getByRole("searchbox", { name: "Search meters" });
    await search.fill("openai");
    await dialog.getByRole("checkbox", { name: "All matching openai meters" }).check();
    // Escape, from the list, clears the search rather than closing the dialog.
    await page.keyboard.press("Escape");
    expect(await search.inputValue()).toBe("");
    expect(await dialog.isVisible()).toBe(true);
    await search.fill("no such meter");
    await dialog.getByText("No matching meters.").waitFor();
    expect(await dialog.getByText("2 selected:").count()).toBe(1);
    await dialog.getByLabel("Limit").fill("5");
    await dialog.getByRole("button", { name: "Create budget" }).click();
    await dialog.waitFor({ state: "hidden" });
    const both = budgetCard(page, "openai-both");
    await both.getByText("of $5").waitFor();

    // The meter the first test's reservations charged stays, and the question says why.
    await openSetting(page, "Meters");
    await choose(page, meterRow(page, meter), "Remove meter");
    const confirm = page.getByRole("alertdialog");
    await confirm.getByRole("button", { name: "Remove meter" }).click();
    expect(await confirm.getByRole("alert").innerText()).toBe(
      `Can't remove meter ${meter} because spend has already been recorded on it.`,
    );
    await confirm.getByRole("button", { name: "Cancel" }).click();
    await confirm.waitFor({ state: "hidden" });

    const row = meterRow(page, spare);
    await choose(page, row, "Remove meter");
    // With every budget that counts it, alone or with other meters.
    expect(await confirm.innerText()).toContain("This will also remove 2 budgets and 1 price.");
    await confirmed(page, "Remove meter");
    await row.waitFor({ state: "detached" });
    // The list is still there, without it.
    await meterRow(page, meter).waitFor();
    expect(await meterRow(page, spare).count()).toBe(0);
    await page.getByRole("link", { name: "Budgets", exact: true }).click();
    await budgetCard(page, "daily").waitFor();
    expect(await budgetCard(page, "spare-monthly").count()).toBe(0);
    expect(await budgetCard(page, "openai-both").count()).toBe(0);

    await openSetting(page, "History");
    const history = page.getByRole("main");
    await history.getByText(`removed meter ${spare}`).waitFor();
    const changes = (await history.getByRole("listitem").allInnerTexts())
      .slice(0, 4)
      .map((text) => text.replace(/^.*\n+/, ""));
    expect(changes.slice(0, 2)).toEqual([
      `Ada Admin removed meter ${spare} (openai: output_tokens).`,
      `Ada Admin removed price for ${spare} ($10.00 per 1M, from the start).`,
    ]);
    // Its budgets' removals, in the order of the ids Tidegate chose for them.
    expect(changes.slice(2).toSorted()).toEqual([
      "Ada Admin removed budget openai-both.",
      "Ada Admin removed budget spare-monthly.",
    ]);
  });

  it("lets an admin give an app a key and a budget of its own, and see its spend apart", async () => {
    const page = await signedIn("admin");

    await openSetting(page, "Apps");
    await page.getByRole("button", { name: "New app" }).click();
    let dialog = page.getByRole("dialog");
    await dialog.getByLabel("ID").fill("nudge");
    await dialog.getByRole("button", { name: "Create app" }).click();
    await dialog.waitFor({ state: "hidden" });
    const app = page.getByRole("row", { name: /^nudge / });
    await app.waitFor();

    // A key of the app's own: what it reserves is the app's, with nothing in the request to say so.
    await openSetting(page, "Keys");
    await page.getByRole("button", { name: "New key" }).click();
    dialog = page.getByRole("dialog");
    await dialog.getByLabel("Name").fill("nudge-api");
    await pick(page, dialog.getByLabel("App", { exact: true }), "nudge");
    await dialog.getByRole("button", { name: "Create key" }).click();
    const secret = await page
      .getByRole("dialog")
      .getByLabel("Secret", { exact: true })
      .inputValue();
    await page.getByRole("button", { name: "Done" }).click();
    expect(await page.getByRole("row", { name: /nudge-api/ }).innerText()).toMatch(
      /nudge-api\s[\s\S]*\bnudge\s+production\s+spender/,
    );

    // The app's part of the daily-dollars budget, which the first test's key, without an app,
    // spent $3.75 of.
    await page.getByRole("link", { name: "Budgets", exact: true }).click();
    const daily = budgetCard(page, "daily");
    const dailyDollars = budgetCard(page, "daily-dollars");
    dialog = await budgetForm(page);
    await dialog.getByLabel("Name").fill("daily-nudge");
    await dialog.getByRole("checkbox", { name: meter, exact: true }).check();
    await pick(page, dialog.getByLabel("Resets", { exact: true }), "Daily");
    await pick(page, dialog.getByLabel("App", { exact: true }), "nudge");
    await dialog.getByLabel("Limit").fill("2.50");
    await dialog.getByRole("button", { name: "Create budget" }).click();
    await dialog.waitFor({ state: "hidden" });
    const own = budgetCard(page, "daily-nudge");
    // What it counts beyond daily-dollars: the app's reservations alone.
    expect(await own.innerText()).toMatch(/^daily-nudge\s+nudge app\s/);
    // Within daily-dollars, beside the budget the first test drew within it.
    await dailyDollars.getByRole("button", { name: "daily-dollars", exact: true }).click();
    expect(await page.getByRole("dialog", { name: "daily-dollars" }).innerText()).toMatch(
      /Sub-budgets\s*daily-nudge\s*daily-summaries\s*Summaries, each member/,
    );
    await page.keyboard.press("Escape");
    await page.getByRole("dialog").waitFor({ state: "hidden" });

    const reserve = (id: string, tokens: number) =>
      fetch(`${origin}/tenants/${tenant}/reservations`, {
        method: "POST",
        headers: { authorization: `Bearer ${secret}`, "content-type": "application/json" },
        body: JSON.stringify({ id, quantities: { [meter]: tokens }, labels: {} }),
      });
    expect((await reserve("nudge-1", 700)).status).toBe(200);
    // Past the app's own limit, with room to spare in the organization's.
    const denied = await reserve("nudge-2", 301);
    expect(denied.status).toBe(429);
    // By the id Tidegate chose for it, and by its name.
    const refusal: unknown = await denied.json();
    expect(refusal).toMatchObject({ _tag: "Denied", budgetName: "daily-nudge" });
    expect(JSON.stringify(refusal)).toMatch(/"budget":"bgt_[0-9a-z]{10}"/);

    await page.reload();
    await own.getByText("$1.75 of $2.50").waitFor();
    expect(await daily.innerText()).toContain("2,200 of 8,000");

    // An app that has spent stays, and the question says why.
    await openSetting(page, "Apps");
    expect(await app.innerText()).toMatch(/^nudge\s+1\s+1\s/);
    await choose(page, app, "Remove app");
    const confirm = page.getByRole("alertdialog");
    expect(await confirm.innerText()).toContain("This will also remove 1 budget.");
    await confirm.getByRole("button", { name: "Remove app" }).click();
    expect(await confirm.getByRole("alert").innerText()).toBe(
      "Can't remove app nudge because its keys have recorded spend.",
    );
    await confirm.getByRole("button", { name: "Cancel" }).click();
    await confirm.waitFor({ state: "hidden" });

    // What the app spent, from its name: by meter, its 700 tokens at $2.50 per thousand.
    await app.getByRole("link", { name: "nudge", exact: true }).click();
    await page.waitForURL(/\/spend\?/);
    const main = page.getByRole("main");
    await main.getByText("$1.75", { exact: true }).first().waitFor();
    // Against the 30 days before, when none of these tests had spent anything.
    await main.getByText("No spend in the prior 30 days").waitFor();
    expect(await page.getByLabel("Group by").innerText()).toBe("Meter");
    expect(await page.getByRole("row", { name: new RegExp(`^${meter} `) }).innerText()).toMatch(
      /\$1\.75\s+100\.0%/,
    );
    // Everyone's spend by app: the first test's key, which has no app, spent 1,500 tokens.
    await main.getByRole("button", { name: "Remove" }).click();
    await pick(page, page.getByLabel("Group by"), "App");
    const noApp = page.getByRole("row", { name: /^No app / });
    await noApp.waitFor();
    expect(await noApp.innerText()).toMatch(/\$3\.75\s+68\.2%/);
    const nudge = page.getByRole("row", { name: /^nudge / });
    expect(await nudge.innerText()).toMatch(/\$1\.75\s+31\.8%/);
    await main.getByText("$5.50", { exact: true }).first().waitFor();
    // Then by meter: each app heads its own meters' spend.
    await pick(page, page.getByLabel("Then by"), "Meter");
    const byMeter = page.getByRole("row", { name: new RegExp(`^${meter} `) });
    await byMeter.nth(1).waitFor();
    expect(await byMeter.nth(0).innerText()).toMatch(/\$3\.75\s+68\.2%/);
    expect(await byMeter.nth(1).innerText()).toMatch(/\$1\.75\s+31\.8%/);
    expect(await nudge.innerText()).toMatch(/\$1\.75\s+31\.8%/);
    // Breaking a row down keeps just it, grouped by the facet chosen; back steps out again.
    await pick(page, page.getByLabel("Break No app down by"), "Meter");
    await nudge.waitFor({ state: "hidden" });
    expect(await page.getByLabel("Group by").innerText()).toBe("Meter");
    expect(await page.getByLabel("Then by").innerText()).toBe("None");
    expect(await byMeter.innerText()).toMatch(/\$3\.75\s+100\.0%/);
    // Its app is held to one value, so it isn't offered again.
    expect(
      await page.getByLabel(`Break ${meter} down by`).locator("option").allInnerTexts(),
    ).not.toContain("App");
    await page.goBack();
    await nudge.waitFor();
    expect(await page.getByLabel("Then by").innerText()).toBe("Meter");
    // Only the app's again, from its row.
    await nudge.getByRole("button", { name: "Only this" }).click();
    await noApp.waitFor({ state: "hidden" });
    await main.getByText("$1.75", { exact: true }).first().waitFor();

    await openSetting(page, "History");
    const history = page.getByRole("main");
    await history.getByText("created app nudge").waitFor();
    const changes = (await history.getByRole("listitem").allInnerTexts())
      .slice(0, 3)
      .map((text) => text.replace(/^.*\n+/, ""));
    expect(changes).toEqual([
      `Ada Admin created budget daily-nudge on ${meter} for app nudge with a $2.50 limit. Daily.`,
      "Ada Admin created spender key nudge-api for app nudge in production.",
      "Ada Admin created app nudge.",
    ]);
  });

  it("counts usage on a meter with no price in its units, beside the dollars, never as $0.00", async () => {
    const page = await signedIn("admin");
    const searches = `serp-${run}`;

    let dialog = await meterForm(page);
    await dialog.getByLabel("ID").fill(searches);
    await dialog.getByLabel("Vendor", { exact: true }).fill("serpapi");
    await dialog.getByLabel("Vendor meter").fill("searches");
    await dialog.getByLabel(/^No price yet/).check();
    // With no price, New budget, which counts dollars, has nothing to offer it: the dialog closes.
    await dialog.getByRole("button", { name: "Create meter", exact: true }).click();
    await dialog.waitFor({ state: "hidden" });

    await openSetting(page, "Keys");
    await page.getByRole("button", { name: "New key" }).click();
    dialog = page.getByRole("dialog");
    await dialog.getByLabel("Name").fill("searcher");
    await dialog.getByRole("button", { name: "Create key" }).click();
    const secret = await page
      .getByRole("dialog")
      .getByLabel("Secret", { exact: true })
      .inputValue();
    await page.getByRole("button", { name: "Done" }).click();
    const reserved = await fetch(`${origin}/tenants/${tenant}/reservations`, {
      method: "POST",
      headers: { authorization: `Bearer ${secret}`, "content-type": "application/json" },
      body: JSON.stringify({ id: "search-1", quantities: { [searches]: 107 }, labels: {} }),
    });
    expect(reserved.status).toBe(200);

    // Everyone's spend by meter: the searches follow the dollars, and keep a row of their own.
    await page.goto(`${origin}/spend?group=meter`);
    const main = page.getByRole("main");
    await main.getByText(new RegExp(`, plus 107 ${searches} \\(unpriced\\)$`)).waitFor();
    const row = page.getByRole("row", { name: new RegExp(`^${searches} `) });
    expect(await row.innerText()).toContain(`107 ${searches} (unpriced)`);

    // Alone, nothing of it has a price, so it reads in its units.
    await row.getByRole("button", { name: "Only this" }).click();
    await main.getByText(new RegExp(`^107 ${searches} from `)).waitFor();
    expect(await page.getByLabel("Measure").innerText()).toBe("Units");
    await main.getByText("No spend in the prior 30 days").waitFor();
    // In dollars, by choice, the units still lead, and the page says why there's no chart.
    await pick(page, page.getByLabel("Measure"), "Dollars");
    await main.getByText(new RegExp(`^107 ${searches} \\(unpriced\\) from `)).waitFor();
    await main
      .getByText("No prices are set for this usage, so there's no dollar total to chart.")
      .waitFor();
    expect(new URL(page.url()).searchParams.get("measure")).toBe("dollars");
  });

  it("offers every label to group by instead when a report is too large to show", async () => {
    const page = await signedIn("member");
    // Grouped by a label the test names, the report is refused; every other one is the server's.
    await page.route(/\/spend$/, async (route) => {
      if (route.request().postData()?.includes('"key":"job"') !== true) return route.fallback();
      return route.fulfill({
        status: 422,
        json: { _tag: "SpendReportTooLarge", message: "too large", maxBytes: 1 },
      });
    });
    await page.goto(`${origin}/spend?group=label:job`);
    const main = page.getByRole("main");
    await main.getByRole("alert").getByText("This report is too large to show.").waitFor();

    await pick(page, page.getByLabel("Group by"), "Label member");
    await page.getByRole("columnheader", { name: "member" }).waitFor();
    expect(await main.getByRole("alert").count()).toBe(0);
    await page.context().close();
  });

  it("shows the present window's values in a split budget left open, never the last window's", async () => {
    const page = await signedIn("member");
    const day = 86_400_000;
    const today = Math.floor(Date.now() / day) * day;
    // One budget, as the server would answer it: `held` of the `splits` that spent in the window
    // that starts at `start`, each named for that window.
    const state = (window: string, start: number, held: number, splits: number) => ({
      status: "active",
      alerts: [],
      definition: {
        id: "crowded",
        name: "crowded",
        meters: [meter],
        unit: "units",
        limit: 1_000_000,
        app: null,
        environment: null,
        labels: {},
        splitBy: ["member"],
        window: { length: { _tag: "Duration", milliseconds: day }, anchor: today },
      },
      window: { start, end: start + day },
      anchor: today,
      limitMicrodollars: null,
      spend: Array.from({ length: held }, (_, index) => ({
        split: { member: `${window}-${index + 1}` },
        quantity: splits - index,
        microdollars: 0,
        unpriced: splits - index,
      })),
      splits,
      total: { quantity: splits, microdollars: 0, unpriced: splits },
    });
    let listed = state("first", today, 2, 1500);
    let alone = async (route: Route) => route.fulfill({ json: state("first", today, 1000, 1500) });
    await page.route(/\/tenants\/[^/]+\/budgets$/, (route) => route.fulfill({ json: [listed] }));
    await page.route(/\/tenants\/[^/]+\/budgets\/crowded$/, (route) => alone(route));
    // Someone comes back to the page after long enough that it reads the list again.
    await page.clock.install();
    const comeBack = async () => {
      await page.clock.fastForward(60_000);
      await page.evaluate("window.dispatchEvent(new Event('visibilitychange'))");
    };
    await page.reload();
    const card = budgetCard(page, "crowded");
    const values = card.getByRole("listitem");

    await card.getByRole("button", { name: "1,500 members" }).click();
    expect(await values.count()).toBe(2);
    await card.getByRole("button", { name: "Show the top 1,000 of 1,500" }).click();
    await card.getByText("500 more with less spend aren't shown.").waitFor();
    expect(await values.count()).toBe(1000);

    // The next window has few values, and the list holds them all.
    listed = state("second", today + day, 5, 5);
    await comeBack();
    await card.getByRole("button", { name: "5 members" }).waitFor();
    expect(await values.count()).toBe(5);
    expect(await card.innerText()).toMatch(/second-1\b/);
    expect(await card.innerText()).not.toMatch(/first-|shown/);

    // The one after has more than the list holds: the list's own, until the rest are read.
    const read = Promise.withResolvers<void>();
    alone = async (route) => {
      await read.promise;
      await route.fulfill({ json: state("third", today + 2 * day, 1000, 1200) });
    };
    listed = state("third", today + 2 * day, 2, 1200);
    await comeBack();
    await card.getByText("Loading…").waitFor();
    expect(await values.count()).toBe(2);
    expect(await card.innerText()).toMatch(/third-1\b/);
    read.resolve();
    await card.getByText("200 more with less spend aren't shown.").waitFor();
    expect(await values.count()).toBe(1000);

    // Later in it, the list holds as many as one answer can, so it needs no other read, and the
    // one before is out of date.
    listed = state("third", today + 2 * day, 1000, 1201);
    await comeBack();
    await card.getByText("201 more with less spend aren't shown.").waitFor();
    await page.context().close();
  });

  it("keeps each budget's name beside its spend in a narrow window and in its panel", async () => {
    const page = await signedIn("member");
    const card = budgetCard(page, "daily-summaries");
    await card.getByRole("button", { name: "1 member" }).click();
    const name = card.getByRole("button", { name: "daily-summaries", exact: true });
    const width = async (locator: Locator) => (await locator.boundingBox())?.width ?? 0;
    for (const size of [1280, 1100, 780]) {
      await page.setViewportSize({ width: size, height: 720 });
      expect(await width(name), `the name at ${size}px`).toBeGreaterThan(80);
      expect(await width(card.getByText("alice")), `alice at ${size}px`).toBeGreaterThan(80);
    }
    await page.setViewportSize({ width: 1280, height: 720 });
    await name.click();
    const panel = page.getByRole("dialog", { name: "daily-summaries" });
    expect(await width(panel.getByText("alice"))).toBeGreaterThan(80);
    await page.context().close();
  });

  it("asks for the person's account while its page's code is still loading", async () => {
    const page = await signedIn("member", "/budgets");
    await page.getByRole("heading", { name: "Budgets" }).waitFor();
    let asked = false;
    page.on("request", (request) => {
      if (new URL(request.url()).pathname === "/account") asked = true;
    });
    // The Budgets page's chunk is held back on the next load until the account is asked for, or
    // five seconds pass. (Routing a request also keeps the browser from taking it from its cache.)
    let askedWhileHeld: boolean | undefined;
    await page.route(/\/assets\/budgets-[^/]*\.js$/, async (route) => {
      const deadline = Date.now() + 5_000;
      while (!asked && Date.now() < deadline) await setTimeout(20);
      askedWhileHeld = asked;
      await route.continue();
    });
    await page.reload();
    await page.getByRole("heading", { name: "Budgets" }).waitFor();
    expect(askedWhileHeld).toBe(true);
    await page.context().close();
  });

  it("lets a member read everything but change nothing", async () => {
    const page = await signedIn("member");
    await budgetCard(page, "daily").waitFor();
    expect(await page.getByRole("button", { name: "New budget" }).count()).toBe(0);
    expect(await page.getByRole("button", { name: /^Actions for / }).count()).toBe(0);
    await openSetting(page, "Meters");
    await page.getByText("$2.50 per 1,000").waitFor();
    expect(await page.getByRole("button", { name: /New meter|^Actions for / }).count()).toBe(0);
    await openSetting(page, "Apps");
    await page.getByRole("cell", { name: "nudge", exact: true }).waitFor();
    expect(await page.getByRole("button", { name: /New app|^Actions for / }).count()).toBe(0);
    await openSetting(page, "Keys");
    await page.getByRole("cell", { name: /^summarizer/ }).waitFor();
    expect(await page.getByRole("button", { name: /New key|^Actions for / }).count()).toBe(0);
    await openSetting(page, "History");
    await page.getByText("revoked manager key").waitFor();
  });

  it("lets an admin add people and change their roles, keeping an admin, and a member only look", async () => {
    const page = await signedIn("admin", "/settings/people");
    const email = `new-${run}@example.test`;
    await page.getByRole("cell", { name: DEVELOPMENT.member.email, exact: true }).waitFor();
    await page.getByRole("button", { name: "Add person" }).click();
    const dialog = page.getByRole("dialog");
    // Mailing them is the default.
    expect(await dialog.getByRole("checkbox", { name: /Send email invitation/ }).isChecked()).toBe(
      true,
    );
    await dialog.getByLabel("Email or GitHub username", { exact: true }).fill(email);
    await dialog.getByRole("button", { name: "Add person" }).click();
    await dialog.waitFor({ state: "hidden" });
    const row = page.getByRole("row").filter({ hasText: email });
    expect(await row.innerText()).toContain("Not signed in yet");
    expect(await invitationsTo(email)).toEqual([
      `[Tidegate] ${DEVELOPMENT.admin.name} added you to ${DEVELOPMENT.organization.name}`,
    ]);
    // An admin who'll tell them themselves unchecks it, and nothing is mailed.
    const told = `told-${run}@example.test`;
    await page.getByRole("button", { name: "Add person" }).click();
    await dialog.getByLabel("Email or GitHub username", { exact: true }).fill(told);
    await dialog.getByRole("checkbox", { name: /Send email invitation/ }).uncheck();
    await dialog.getByRole("button", { name: "Add person" }).click();
    await dialog.waitFor({ state: "hidden" });
    await page.getByRole("row").filter({ hasText: told }).waitFor();
    expect(await invitationsTo(told)).toEqual([]);
    // By GitHub username: there's no address to mail, so the dialog says to tell them instead, and
    // the row names the account.
    const login = `gh-${run}`;
    await page.getByRole("button", { name: "Add person" }).click();
    await dialog.getByLabel("Email or GitHub username", { exact: true }).fill(`@${login}`);
    await dialog.getByText("Tidegate doesn't have an email for GitHub accounts").waitFor();
    expect(await dialog.getByRole("checkbox", { name: /Send email invitation/ }).count()).toBe(0);
    await dialog.getByRole("button", { name: "Add person" }).click();
    await dialog.waitFor({ state: "hidden" });
    await page.getByRole("cell", { name: `@${login} on GitHub`, exact: true }).waitFor();

    await choose(page, row, "Make admin");
    await page.getByRole("dialog").getByRole("button", { name: "Make admin" }).click();
    await row.getByText("admin", { exact: true }).waitFor();
    await choose(page, row, "Remove");
    await confirmed(page, "Remove");
    await row.waitFor({ state: "detached" });

    await openSetting(page, "History");
    await page.getByText(`Ada Admin removed ${email} (was an admin).`).waitFor();
    expect(await page.locator("main ol").first().innerText()).toContain(
      `Ada Admin changed ${email}'s role from member to admin.`,
    );
    await page.context().close();

    const member = await signedIn("member", "/settings/people");
    await member.getByRole("cell", { name: DEVELOPMENT.admin.email, exact: true }).waitFor();
    // A member adds no one and changes no one else; their own row offers only leaving.
    expect(await member.getByRole("button", { name: "Add person" }).count()).toBe(0);
    expect(
      await member.getByRole("button", { name: `Actions for ${DEVELOPMENT.admin.email}` }).count(),
    ).toBe(0);
    await member.context().close();
  });

  it("lets an admin change a budget's alerts, and a short window's says why it has none", async () => {
    const page = await signedIn("admin");
    // A new budget has the default alerts; the dialog lists them, and saves the set sorted.
    const daily = budgetCard(page, "daily");
    await choose(page, daily, "Change alerts");
    const dialog = page.getByRole("dialog");
    expect(await dialog.getByRole("spinbutton").count()).toBe(2);
    await dialog.getByRole("button", { name: "Remove alert 2" }).click();
    await dialog.getByRole("button", { name: "Add alert" }).click();
    await pick(page, dialog.getByRole("combobox", { name: "Alert 2: kind" }), "On pace for");
    await dialog.getByLabel("Alert 2: percent of the limit").fill("150");
    await dialog.getByRole("button", { name: "Add alert" }).click();
    await dialog.getByLabel("Alert 3: percent of the limit").fill("80");
    await dialog.getByRole("button", { name: "Save alerts" }).click();
    await dialog.waitFor({ state: "hidden" });
    await daily.getByRole("button", { name: "daily", exact: true }).click();
    const panel = page.getByRole("dialog", { name: "daily" });
    expect(await panel.innerText()).toMatch(
      /Alerts\s*80% spent\s*·\s*100% spent\s*·\s*on pace for 150%/,
    );
    await page.keyboard.press("Escape");
    await panel.waitFor({ state: "hidden" });

    // An hourly budget can't have alerts: its menu has no way to change them, and its panel says
    // why, with the guide's page on them.
    const form = await budgetForm(page);
    await form.getByLabel("Name").fill("hourly");
    await form.getByRole("checkbox", { name: meter, exact: true }).check();
    await form.getByLabel("Limit").fill("5");
    await pick(page, form.getByLabel("Resets", { exact: true }), "Custom");
    await pick(page, form.getByLabel("Unit", { exact: true }), "hours");
    await form.getByRole("button", { name: "Create budget" }).click();
    await form.waitFor({ state: "hidden" });
    const hourly = budgetCard(page, "hourly");
    await hourly.getByRole("button", { name: /^Actions for / }).click();
    await page.getByRole("menuitem", { name: "Change limit" }).waitFor();
    expect(await page.getByRole("menuitem", { name: "Change alerts" }).count()).toBe(0);
    await page.keyboard.press("Escape");
    await hourly.getByRole("button", { name: "hourly", exact: true }).click();
    const short = page.getByRole("dialog", { name: "hourly" });
    await short.getByText("Unavailable for windows under a day.").waitFor();
    expect(await short.getByRole("link", { name: "Why?" }).getAttribute("href")).toBe(
      guidePage("alerts"),
    );
    await page.keyboard.press("Escape");

    // An alert's mail links to the budget on this page, in its organization, which the page
    // opens and then takes out of the address; it marks the budget.
    await page.goto(`${origin}/budgets?organization=${tenant}#budget-daily`);
    await page.locator('article[aria-current="location"]').waitFor();
    await page.waitForURL(`${origin}/budgets#budget-daily`);
    expect(
      await page.locator('article[aria-current="location"]').getAttribute("aria-labelledby"),
    ).toBe(await daily.getByRole("heading", { name: "daily", exact: true }).getAttribute("id"));

    await openSetting(page, "History");
    await page
      .getByText(
        "Ada Admin changed alerts on daily from 100% spent and on pace for 100% to 80% spent, 100% spent, and on pace for 150%.",
      )
      .waitFor();
    await page.context().close();
  });

  it("lets an admin set the alert address, which someone there confirms, replacing admins' default", async () => {
    const address = `alerts-${run}@example.test`;
    const page = await signedIn("admin", "/settings/account");
    const alerts = page.getByRole("switch", { name: /Email me budget alerts/ });
    await page.getByText("On (default for admins when no alert address is set)").waitFor();
    expect(await alerts.getAttribute("aria-checked")).toBe("true");

    await openSetting(page, "Alerts");
    await page.getByRole("button", { name: "Set address" }).click();
    const dialog = page.getByRole("dialog");
    await dialog.getByLabel("Email").fill(address);
    await dialog.getByRole("button", { name: "Set address" }).click();
    await dialog.waitFor({ state: "hidden" });
    await page.getByText("Pending confirmation").waitFor();

    // Whoever reads the address confirms it, signed in or not, and only once they press Confirm.
    if (browser === undefined) throw new Error("the browser is not ready");
    const link = await confirmationLink(address);
    const reader = await (await browser.newContext()).newPage();
    await reader.goto(`${origin}${link}`);
    await reader.getByRole("heading", { name: "Confirm alert address" }).waitFor();
    await reader.getByRole("button", { name: "Confirm" }).click();
    await reader.getByText(`${address} will now receive Development's budget alerts.`).waitFor();
    // The link works once.
    await reader.goto(`${origin}${link}`);
    await reader.getByRole("button", { name: "Confirm" }).click();
    await reader.getByRole("heading", { name: "Link invalid or expired" }).waitFor();
    await reader.context().close();

    await page.reload();
    await page.getByText("Confirmed", { exact: true }).waitFor();
    await openSetting(page, "Your account");
    await page.getByText(`Off (alerts go to ${address} instead of admins by default)`).waitFor();
    expect(await alerts.getAttribute("aria-checked")).toBe("false");
    await openSetting(page, "History");
    await page.getByText(`Ada Admin set the alert address to ${address}`).waitFor();
    await page.context().close();
  });

  it("lets an admin add a Slack channel through Slack, choose what it gets, access changes too, and remove it", async () => {
    const page = await signedIn("admin", "/settings/alerts");
    await page.getByRole("button", { name: "Add channel" }).click();
    const adding = page.getByRole("dialog");
    await adding.getByRole("button", { name: "Continue to Slack" }).click();
    // Slack asks which channel, then sends the admin back to the page, which says how it went.
    await page.getByRole("heading", { name: "Post to which channel?" }).waitFor();
    await page.getByRole("button", { name: "#team-web" }).click();
    await page.getByText("Channel added.", { exact: false }).waitFor();
    await page.waitForURL(`${origin}/settings/alerts`);
    const row = page.getByRole("listitem").filter({ hasText: "#team-web" });
    await row.getByText("Budget alerts: all budgets.").waitFor();
    expect(await row.getByText("Access changes: on.").count()).toBe(0);

    await choose(page, row, "Change alerts");
    const changing = page.getByRole("dialog");
    await changing.getByLabel("Selected budgets and apps").check();
    await changing.getByRole("checkbox", { name: "daily", exact: true }).check();
    await changing.getByRole("button", { name: "Save" }).click();
    await changing.waitFor({ state: "hidden" });
    await row.getByText("Budget alerts: daily.").waitFor();

    // A channel can get access changes alone, but not nothing at all.
    await choose(page, row, "Change alerts");
    await changing.getByRole("radio", { name: "None" }).check();
    await changing.getByRole("button", { name: "Save" }).click();
    await changing.getByText("Choose budget alerts, access changes, or both.").waitFor();
    await changing.getByRole("checkbox", { name: /Access changes/ }).check();
    await changing.getByRole("button", { name: "Save" }).click();
    await changing.waitFor({ state: "hidden" });
    await row.getByText("Budget alerts: none.").waitFor();
    await row.getByText("Access changes: on.").waitFor();

    await choose(page, row, "Remove");
    await confirmed(page, "Remove");
    await row.waitFor({ state: "detached" });
    await openSetting(page, "History");
    await page.getByText("Ada Admin removed Slack channel #team-web in Development.").waitFor();
    const history = await page.locator("main ol").first().innerText();
    expect(history).toContain(
      "Ada Admin updated alerts for Slack channel #team-web in Development from all budgets to daily.",
    );
    expect(history).toContain(
      "Ada Admin updated alerts for Slack channel #team-web in Development from daily to access changes.",
    );
    await page.context().close();
  });

  it("lets a member turn their own alerts on, and back to their role's default", async () => {
    const page = await signedIn("member", "/settings/account");
    const alerts = page.getByRole("switch", { name: /Email me budget alerts/ });
    await page.getByText("Off (default for members)").waitFor();
    await alerts.click();
    await page.getByText("On (your preference)").waitFor();
    await page.reload();
    await page.getByText("On (your preference)").waitFor();
    expect(await alerts.getAttribute("aria-checked")).toBe("true");
    await page.getByRole("button", { name: "Reset to default" }).click();
    await page.getByText("Off (default for members)").waitFor();
    expect(await alerts.getAttribute("aria-checked")).toBe("false");
    // A member reads the organization's alert address and Slack channels, and changes nothing.
    await openSetting(page, "Alerts");
    await page.getByText("Confirmed", { exact: true }).waitFor();
    expect(
      await page
        .getByRole("button", { name: /Set address|Change address|Remove|Resend|Add channel/ })
        .count(),
    ).toBe(0);
    await page.context().close();
  });

  it("offers the docs and help from the sidebar's Support menu, and shows where services call the API", async () => {
    const page = await signedIn("member");
    // The sidebar's pages are the app's own; the docs and help open beside it, from one menu.
    const pages = page.getByRole("navigation", { name: "Pages" });
    await pages.getByRole("link", { name: "Spend" }).waitFor();
    expect(await pages.getByRole("link").allInnerTexts()).toEqual(["Spend", "Budgets", "Settings"]);
    await page.getByRole("banner").getByRole("button", { name: "Support" }).click();
    const links = {
      Docs: GUIDE,
      "Connect an agent": guidePage("agents"),
      "Ask the community": SUPPORT_URL,
      [`Email support ${SUPPORT_EMAIL}`]: `mailto:${SUPPORT_EMAIL}`,
    };
    for (const [name, href] of Object.entries(links)) {
      expect(await page.getByRole("menuitem", { name }).getAttribute("href")).toBe(href);
    }

    await page.goto(`${origin}/settings/keys`);
    await page.getByText(`${origin}/tenants/${tenant}`, { exact: true }).waitFor();

    // The app's old addresses for the guide go on to it, here a stand-in for Attune's site.
    await page.route(`${GUIDE}{,/**}`, (route) => route.fulfill({ body: "The guide" }));
    await page.goto(`${origin}/guide/agents`);
    await page.waitForURL(guidePage("agents"));
    await page.goto(`${origin}/guide/introduction`);
    await page.waitForURL(GUIDE);
  });

  it("names the person and their organization, and keeps Support and the account on a phone", async () => {
    const page = await signedIn("member");
    const { member, organization } = DEVELOPMENT;
    const banner = page.getByRole("banner");
    const account = banner.getByRole("button", {
      name: `Account: ${member.name}, ${organization.name}`,
      exact: true,
    });
    // The account's button says who and where.
    await account.click();
    await page.getByRole("menuitem", { name: "Sign out" }).waitFor();
    await page.keyboard.press("Escape");

    // A phone's screen asks for a wider one in place of the page, under a bar that still offers
    // Support and the person's menu, and no pages.
    await page.setViewportSize({ width: 390, height: 640 });
    await page.getByRole("heading", { name: "Tidegate needs a wider screen" }).waitFor();
    expect(await banner.getByRole("navigation", { name: "Pages" }).count()).toBe(0);
    await banner.getByRole("button", { name: "Support" }).click();
    expect(await page.getByRole("menuitem", { name: "Docs" }).getAttribute("href")).toBe(GUIDE);
    await page.keyboard.press("Escape");
    await account.click();
    await page.getByRole("menuitem", { name: "Sign out" }).waitFor();
    await page.keyboard.press("Escape");

    // Widened, the page and the sidebar come back, and a menu left open in the bar closes with it.
    await banner.getByRole("button", { name: "Support" }).click();
    await page.getByRole("menuitem", { name: "Docs" }).waitFor();
    await page.setViewportSize({ width: 1280, height: 800 });
    await page.getByRole("menuitem", { name: "Docs" }).waitFor({ state: "detached" });
    await banner
      .getByRole("navigation", { name: "Pages" })
      .getByRole("link", { name: "Spend" })
      .click();
    await page.waitForURL(`${origin}/spend`);
    await page.context().close();
  });

  // Last of the app's, since its second vendor folds the Budgets page the tests above read open.
  it("folds the Budgets page by vendor, each with its budgets' counts and its spend this month", async () => {
    const page = await signedIn("admin");
    await budgetCard(page, "daily").waitFor();
    const tokens = `claude-${run}`;
    const dialog = await meterForm(page);
    await dialog.getByLabel("ID").fill(tokens);
    await dialog.getByLabel("Vendor", { exact: true }).fill("anthropic");
    await dialog.getByLabel("Vendor meter").fill("input_tokens");
    await dialog.getByLabel(/^No price yet/).check();
    await dialog.getByRole("button", { name: "Create meter", exact: true }).click();
    await dialog.waitFor({ state: "hidden" });
    await page.getByRole("link", { name: "Budgets", exact: true }).click();
    await defineThroughApi(page, {
      id: "claude-daily",
      meters: [tokens],
      unit: "units",
      limit: 1000,
      app: null,
      environment: null,
      labels: {},
      splitBy: [],
      window: { length: { _tag: "Duration", milliseconds: 86_400_000 }, anchor: null },
    });

    // Two vendors: each one line, folded, saying how many budgets it has and what it spent.
    const openai = page.getByRole("button", { name: "openai", exact: true });
    const anthropic = page.getByRole("button", { name: "anthropic", exact: true });
    await openai.waitFor();
    expect(await openai.getAttribute("aria-expanded")).toBe("false");
    expect(await anthropic.getAttribute("aria-expanded")).toBe("false");
    expect(await budgetCard(page, "daily").count()).toBe(0);
    const section = page.getByRole("region", { name: "openai", exact: true });
    await section.getByText(/^\$[\d,.]+ this month$/).waitFor();
    await section.getByText(/^\d+ budgets$/).waitFor();
    await page
      .getByRole("region", { name: "anthropic", exact: true })
      .getByText("1 budget", { exact: true })
      .waitFor();

    // Its heading opens it, and folds it again.
    await openai.click();
    await budgetCard(page, "daily").waitFor();
    expect(await budgetCard(page, "claude-daily").count()).toBe(0);
    await openai.click();
    await budgetCard(page, "daily").waitFor({ state: "detached" });

    // A link to a budget opens its vendor's section, and only that one.
    await page.goto(`${origin}/budgets#budget-claude-daily`);
    await budgetCard(page, "claude-daily").waitFor();
    expect(await openai.getAttribute("aria-expanded")).toBe("false");
    await page.context().close();
  });
});

/** Where the agents' OAuth client says it listens; the test reads the code from the request. */
const callback = "http://127.0.0.1:9/callback";

const base64url = (bytes: Uint8Array) =>
  bytes.toBase64({ alphabet: "base64url", omitPadding: true });

/**
 * An access token for Tidegate's MCP endpoint, as an agent gets one: it registers itself with the
 * authorization server the endpoint names, which is Tidegate, as `name`, and `who` signs in and
 * lets it in on Tidegate's consent page, for their organization.
 */
async function signInAgent(who: Who, name = `Test agent ${run}`): Promise<string> {
  if (browser === undefined) throw new Error("the browser is not ready");
  const metadata = await (await fetch(`${origin}/.well-known/oauth-protected-resource/mcp`)).json();
  expect(metadata).toMatchObject({ authorization_servers: [origin] });

  const registration = await fetch(`${origin}/oauth/register`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({
      client_name: name,
      redirect_uris: [callback],
      token_endpoint_auth_method: "none",
      grant_types: ["authorization_code"],
      response_types: ["code"],
    }),
  });
  const { client_id: client } = Schema.decodeUnknownSync(
    Schema.Struct({ client_id: Schema.String }),
  )(await registration.json());

  const verifier = base64url(crypto.getRandomValues(new Uint8Array(32)));
  const challenge = base64url(
    new Uint8Array(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(verifier))),
  );
  const authorize = new URL(`${origin}/oauth/authorize`);
  for (const [key, value] of Object.entries({
    response_type: "code",
    client_id: client,
    redirect_uri: callback,
    code_challenge: challenge,
    code_challenge_method: "S256",
    resource: `${origin}/mcp`,
    state: run,
  })) {
    authorize.searchParams.set(key, value);
  }

  // The person signs in, on the way to the consent page, and lets the agent in.
  const page = await signedIn(who, `${authorize.pathname}${authorize.search}`);
  await page.getByRole("heading", { name: `Connect ${name} to Tidegate?` }).waitFor();
  expect(await page.getByLabel("Organization").innerText()).toContain(
    DEVELOPMENT.organization.name,
  );
  expect(await page.locator("main").innerText()).toContain("127.0.0.1:9");
  // The page sends the browser to the callback, which nothing listens for, so the code is read
  // from the request.
  const redirected = page.waitForRequest((request) => request.url().startsWith(callback));
  await page.getByRole("button", { name: "Allow" }).click();
  const back = new URL((await redirected).url());
  expect(back.searchParams.get("state")).toBe(run);
  expect(back.searchParams.get("iss")).toBe(origin);
  const code = back.searchParams.get("code") ?? "";
  await page.context().close();

  const exchange = await fetch(`${origin}/oauth/token`, {
    method: "POST",
    headers: { "content-type": "application/x-www-form-urlencoded" },
    body: new URLSearchParams({
      grant_type: "authorization_code",
      code,
      redirect_uri: callback,
      client_id: client,
      code_verifier: verifier,
      resource: `${origin}/mcp`,
    }),
  });
  expect(exchange.status).toBe(200);
  return Schema.decodeUnknownSync(Schema.Struct({ access_token: Schema.String }))(
    await exchange.json(),
  ).access_token;
}

/** Calls a tool on Tidegate's MCP endpoint, as a 2026-07-28 client does. */
async function callTool(
  token: string,
  name: string,
  args: Record<string, unknown> = {},
): Promise<unknown> {
  const response = await toolCall(token, name, args);
  expect(response.status).toBe(200);
  return response.json();
}

/** The response to a tool call on Tidegate's MCP endpoint, as a 2026-07-28 client sends it. */
function toolCall(
  token: string,
  name: string,
  args: Record<string, unknown> = {},
): Promise<Response> {
  return fetch(`${origin}/mcp`, {
    method: "POST",
    headers: {
      authorization: `Bearer ${token}`,
      "content-type": "application/json",
      accept: "application/json, text/event-stream",
      "mcp-protocol-version": "2026-07-28",
      "mcp-method": "tools/call",
      "mcp-name": name,
    },
    body: JSON.stringify({
      jsonrpc: "2.0",
      id: 1,
      method: "tools/call",
      params: {
        name,
        arguments: args,
        _meta: {
          "io.modelcontextprotocol/protocolVersion": "2026-07-28",
          "io.modelcontextprotocol/clientCapabilities": {},
        },
      },
    }),
  });
}

describe("an agent", () => {
  it("signs in through Tidegate, and acts in its person's organization, with their role", async () => {
    const admin = await signInAgent("admin");
    const member = await signInAgent("member");

    const agentMeter = `agent-${run}`;
    const definition = { id: agentMeter, vendor: "openai", vendorMeter: agentMeter };
    expect(await callTool(admin, "define_meter", definition)).toMatchObject({
      result: { structuredContent: { meter: definition } },
    });
    // The member's agent reads what the admin's defined, in the same organization, and is
    // refused a change, with the role they hold.
    const listed = Schema.decodeUnknownSync(
      Schema.Struct({
        result: Schema.Struct({
          structuredContent: Schema.Struct({ meters: Schema.Array(Schema.Unknown) }),
        }),
      }),
    )(await callTool(member, "list_meters"));
    expect(listed.result.structuredContent.meters).toContainEqual(definition);
    expect(await callTool(member, "remove_meter", { id: agentMeter })).toMatchObject({
      result: { isError: true },
    });
    expect(await callTool(admin, "remove_meter", { id: agentMeter })).toMatchObject({
      result: { structuredContent: { removed: agentMeter } },
    });
  });

  it("is listed on its person's account, which disconnects it, refusing its next call", async () => {
    const name = `Disconnected agent ${run}`;
    const token = await signInAgent("member", name);
    expect((await toolCall(token, "list_meters")).status).toBe(200);

    const page = await signedIn("member", "/settings/account");
    await page.getByRole("heading", { name: "Connected agents" }).waitFor();
    const row = page.getByRole("row").filter({ hasText: name });
    expect(await row.innerText()).toContain(DEVELOPMENT.organization.name);
    await choose(page, row, "Disconnect");
    expect(await page.getByRole("alertdialog").innerText()).toContain("immediately lose access");
    await confirmed(page, "Disconnect");
    await row.waitFor({ state: "detached" });

    expect((await toolCall(token, "list_meters")).status).toBe(401);
  });
});
