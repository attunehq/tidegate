// Every address the app answers, and the page each draws. The server answers signing in and the
// API itself, and every other address loads the app (`crates/domain/src/paths.rs`), `/` included,
// which sends a person on to Spend, the first page, as signing in does. Every page but the one for
// choosing how to sign in, the one an alert address's confirmation link opens, and any the build
// adds for anyone, needs a signed-in person (`app/layout.tsx`); the organization's pages draw beside its sidebar, its
// settings under `/settings` beside their own list (`app/settings.tsx`), and the consent page
// agents send people to, on its own.
//
// Each page is its own chunk of the build, loaded when its address is first drawn, or as soon as a
// link to it is hovered or focused, so a deploy that changes one page leaves the rest, and the
// dependencies (`vite.config.ts`), in browsers' caches. A page's chunk loads alongside the
// person's account, not after it.
//
// The build's own pages (`#extensions`, `lib/extensions.ts`) go under the same four parents as
// the app's: the root, beside signing in, for pages anyone may open; the signed-in pages; the
// organization's pages; and its settings.

import {
  createRootRoute,
  createRoute,
  createRouter,
  lazyRouteComponent,
  redirect,
  type RouteComponent,
} from "@tanstack/react-router";
import { Option, Schema } from "effect";
import { routes } from "#extensions";
import { SpendFilter } from "../src/model.ts";
import { GUIDE, guidePage } from "../src/guide.ts";
import PageError from "./app/error.tsx";
import RootLayout, { Shell, SignedLayout } from "./app/layout.tsx";
import SettingsLayout, { SETTINGS } from "./app/settings.tsx";
import { OUTCOME_KEYS } from "./lib/slack-channels.ts";
import { PERIOD_KEYS, type Period, type Preset, PRESET_KEYS } from "./lib/spend-report.ts";
import NotFound from "./app/not-found.tsx";
import { Loading } from "./components/page.tsx";
import type { Routes } from "./lib/extensions.ts";

const AccountPage = lazyRouteComponent(() => import("./app/account.tsx"));
const AlertsPage = lazyRouteComponent(() => import("./app/alerts.tsx"));
const AppsPage = lazyRouteComponent(() => import("./app/apps.tsx"));
const AuthorizePage = lazyRouteComponent(() => import("./app/authorize.tsx"));
const BudgetsPage = lazyRouteComponent(() => import("./app/budgets.tsx"));
const ConfirmAlertAddressPage = lazyRouteComponent(() => import("./app/confirm-alert-address.tsx"));
const GitHubPage = lazyRouteComponent(() => import("./app/github.tsx"));
const HistoryPage = lazyRouteComponent(() => import("./app/history.tsx"));
const KeysPage = lazyRouteComponent(() => import("./app/keys.tsx"));
const MetersPage = lazyRouteComponent(() => import("./app/meters.tsx"));
const PeoplePage = lazyRouteComponent(() => import("./app/people.tsx"));
const SignInPage = lazyRouteComponent(() => import("./app/sign-in.tsx"));
const SpendPage = lazyRouteComponent(() => import("./app/spend.tsx"));

const root = createRootRoute({ component: RootLayout });

/**
 * Where someone who isn't signed in chooses how to, and the page they go back to once they have,
 * which the server checks again before it sends them there.
 */
const signIn = createRoute({
  getParentRoute: () => root,
  path: "/sign-in",
  validateSearch: (search: Record<string, unknown>): { return_to?: string | undefined } => ({
    return_to: typeof search["return_to"] === "string" ? search["return_to"] : undefined,
  }),
  component: SignInPage,
  head: () => ({ meta: [{ title: "Sign in · Tidegate" }] }),
});

/**
 * Where the link mailed to an organization's new alert address lands, with its token, which needs
 * no sign-in: whoever reads the address confirms it, member or not (`app/confirm-alert-address.tsx`).
 */
const confirmAlertAddress = createRoute({
  getParentRoute: () => root,
  path: "/confirm-alert-address",
  validateSearch: (search: Record<string, unknown>): { token?: string | undefined } => ({
    token: typeof search["token"] === "string" ? search["token"] : undefined,
  }),
  component: ConfirmAlertAddressPage,
  head: () => ({ meta: [{ title: "Confirm alert address · Tidegate" }] }),
});

/**
 * Tidegate's own address, which opens the first page, Spend, as signing in does when no page was
 * named (`FIRST_PAGE` in `crates/domain/src/sign_in.rs`). Someone not signed in is sent from there
 * to sign in, and comes back to it.
 */
const home = createRoute({
  getParentRoute: () => root,
  path: "/",
  beforeLoad: () => redirect({ to: "/spend", replace: true, throw: true }),
});

/**
 * Every page but signing in, confirming an alert address, and the build's pages for anyone, which
 * needs a signed-in person.
 */
const signed = createRoute({
  getParentRoute: () => root,
  id: "_signed",
  component: SignedLayout,
});

/** The organization's pages, beside the sidebar that moves between them. */
const shell = createRoute({ getParentRoute: () => signed, id: "_shell", component: Shell });

const authorize = createRoute({
  getParentRoute: () => signed,
  path: "/oauth/authorize",
  component: AuthorizePage,
  head: () => ({ meta: [{ title: "Connect an agent · Tidegate" }] }),
});

/**
 * The settings: the organization's meters, apps, keys, people, alerts, and history, and the
 * person's account.
 */
const settings = createRoute({
  getParentRoute: () => shell,
  path: "/settings",
  component: SettingsLayout,
});

const setting = <P extends string>(path: P, title: string, component: RouteComponent) =>
  createRoute({
    getParentRoute: () => settings,
    path,
    component,
    head: () => ({ meta: [{ title: `${title} · Tidegate` }] }),
  });

// The settings open at their first page.
const settingsIndex = createRoute({
  getParentRoute: () => settings,
  path: "/",
  beforeLoad: () => redirect({ to: SETTINGS[0].to, replace: true, throw: true }),
});

type Setting = (typeof SETTINGS)[number]["to"];

/** A settings page's address before it moved under `/settings`, which links may still name. */
const moved = <P extends string>(path: P, to: Setting) =>
  createRoute({
    getParentRoute: () => shell,
    path,
    beforeLoad: ({ location }) => redirect({ to, hash: location.hash, replace: true, throw: true }),
  });

/**
 * The Alerts settings, with how adding a Slack channel ended when Slack sends the admin back
 * (`slack=`, from the server's `InstallOutcome`); one this build doesn't know is read as none.
 */
const alertsRoute = createRoute({
  getParentRoute: () => settings,
  path: "/alerts",
  component: AlertsPage,
  validateSearch: (
    search: Record<string, unknown>,
  ): { slack?: (typeof OUTCOME_KEYS)[number] | undefined } => ({
    slack: read(Schema.Literals(OUTCOME_KEYS))(search["slack"]),
  }),
  head: () => ({ meta: [{ title: "Alerts · Tidegate" }] }),
});

/**
 * What the Spend page shows: a preset range, or a custom one from one day through another, its
 * periods, what it groups by (as `groupParam` spells it), its measure, and its filter. Each is
 * read on its own, and one that isn't valid is read as left out, which the page fills in.
 */
interface SpendSearch {
  readonly range?: Preset | "custom" | undefined;
  readonly from?: string | undefined;
  readonly to?: string | undefined;
  readonly by?: Period | undefined;
  readonly group?: string | undefined;
  /** The measure the reader chose; left out, the page picks one for the report. */
  readonly measure?: "dollars" | "units" | undefined;
  readonly filter?: SpendFilter | undefined;
}

const read = <A,>(schema: Schema.Decoder<A>) => {
  const decode = Schema.decodeUnknownOption(schema);
  return (value: unknown): A | undefined => Option.getOrUndefined(decode(value));
};

const spendSearch = {
  range: read(Schema.Literals([...PRESET_KEYS, "custom"])),
  text: read(Schema.String),
  by: read(Schema.Literals(PERIOD_KEYS)),
  measure: read(Schema.Literals(["dollars", "units"])),
  filter: read(SpendFilter),
};

const spendRoute = createRoute({
  getParentRoute: () => shell,
  path: "/spend",
  component: SpendPage,
  // A key left undefined is left out of the address.
  validateSearch: (search: Record<string, unknown>): SpendSearch => ({
    range: spendSearch.range(search["range"]),
    from: spendSearch.text(search["from"]),
    to: spendSearch.text(search["to"]),
    by: spendSearch.by(search["by"]),
    group: spendSearch.text(search["group"]),
    measure: spendSearch.measure(search["measure"]),
    filter: spendSearch.filter(search["filter"]),
  }),
  head: () => ({ meta: [{ title: "Spend · Tidegate" }] }),
});

/**
 * What the Budgets page shows: the budget whose panel is open, by id. One that isn't valid is read
 * as left out, and a budget the organization doesn't have opens no panel.
 */
interface BudgetsSearch {
  readonly budget?: string | undefined;
}

const budgetsSearch = {
  // An id of digits alone, in a link typed or pasted by hand, reads as the number it spells.
  budget: (value: unknown): string | undefined =>
    typeof value === "number" && Number.isSafeInteger(value) && value >= 0
      ? String(value)
      : read(Schema.String)(value),
};

const budgetsRoute = createRoute({
  getParentRoute: () => shell,
  path: "/budgets",
  component: BudgetsPage,
  validateSearch: (search: Record<string, unknown>): BudgetsSearch => ({
    budget: budgetsSearch.budget(search["budget"]),
  }),
  head: () => ({ meta: [{ title: "Budgets · Tidegate" }] }),
});

// The guide moved to Attune's site; its old addresses go there. The server answers them with a
// 301 itself (`crates/server/src/web.rs`); these send on a navigation inside an app already loaded.
const guideIndex = createRoute({
  getParentRoute: () => root,
  path: "/guide",
  beforeLoad: () => redirect({ href: GUIDE, replace: true, throw: true }),
});

const guideRoute = createRoute({
  getParentRoute: () => root,
  path: "/guide/$page",
  beforeLoad: ({ params }) =>
    redirect({ href: guidePage(params.page), replace: true, throw: true }),
});

/**
 * The routes the build's pages go under (`lib/extensions.ts`). Its `root` is the signed-in pages',
 * so a page a build adds there needs a signed-in person; only one under `public`, the app's own
 * root, beside signing in, doesn't.
 */
export interface Parents {
  readonly public: typeof root;
  readonly root: typeof signed;
  readonly shell: typeof shell;
  readonly settings: typeof settings;
}

const added = routes({ public: root, root: signed, shell, settings }) satisfies Routes;

export const router = createRouter({
  routeTree: root.addChildren([
    home,
    signIn,
    confirmAlertAddress,
    ...added.public,
    signed.addChildren([
      shell.addChildren([
        budgetsRoute,
        spendRoute,
        settings.addChildren([
          settingsIndex,
          setting("/meters", "Meters", MetersPage),
          setting("/apps", "Apps", AppsPage),
          setting("/keys", "Keys", KeysPage),
          setting("/github", "GitHub", GitHubPage),
          setting("/people", "People", PeoplePage),
          alertsRoute,
          setting("/history", "History", HistoryPage),
          setting("/account", "Your account", AccountPage),
          ...added.settings,
        ]),
        moved("/meters", "/settings/meters"),
        moved("/apps", "/settings/apps"),
        moved("/keys", "/settings/keys"),
        moved("/people", "/settings/people"),
        moved("/history", "/settings/history"),
        guideIndex,
        guideRoute,
        ...added.shell,
      ]),
      authorize,
      ...added.root,
    ]),
  ]),
  defaultErrorComponent: PageError,
  defaultNotFoundComponent: NotFound,
  // While a page's chunk loads, it says so at once, and the sidebar and the person's account load
  // beside it. The router otherwise holds the whole app back, the account included, until the
  // chunk arrives or a second passes. Hovering or focusing a link loads its page's chunk early.
  defaultPendingComponent: Loading,
  defaultPendingMs: 0,
  defaultPendingMinMs: 0,
  defaultPreload: "intent",
  // Back and Forward return to where each page was scrolled to, such as the Budgets page's list
  // as its panel closes, rather than to the top.
  scrollRestoration: true,
});

declare module "@tanstack/react-router" {
  interface Register {
    router: typeof router;
  }
}
