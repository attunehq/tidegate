// What a build of the web app may add to it or replace, without forking it: the extension points.
//
// The app reads them from one module, imported only as `#extensions`, which `package.json`'s
// `imports` resolves to the community build's choices (`web/extensions.tsx`). Another build
// points `#extensions` at a module of its own, in its Vite config (`resolve.alias`) and its
// tsconfig (`compilerOptions.paths`). That module exports two things, as the community's does:
//
// - `routes`, a function of the app's parent routes (`Parents` in `router.tsx`) to the pages it
//   adds (`Routes`); and
// - `extensions`, everything else, typed with `satisfies Extensions`, which may spread the
//   community module's into its own.
//
// `routes` stands apart so that nothing types it but its own routes: given `Routes` as its
// context (as `satisfies` would), TypeScript infers each route as any route, and the router's
// types, which check every link and search in the app, then accept any address. The router checks
// it against `Routes` as it adds them. The app's code, routes, and pages stay as they are; what
// the build adds is built and type-checked with them, its pages typed in the router as the app's
// own are.

import type { AnyRoute, ToOptions } from "@tanstack/react-router";
import type { ComponentType, ReactNode } from "react";
import type { Account, SignInProvider } from "../../src/model.ts";
import type { Tenant } from "./tenant.ts";

/**
 * Pages a build adds, each a route under one of the app's own: `public`, a page on its own that
 * anyone may open, signed in or not, as the sign-in page is; `root`, a page on its own that needs
 * only a signed-in person, as the consent page is; `shell`, a page of the organization, beside its
 * sidebar; or `settings`, a settings page, beside their list. Like the app's, each page should load
 * its component lazily (`lazyRouteComponent`), so it is a chunk of its own, and its module is never
 * part of the app's first load. No page may take an address the server answers
 * (`crates/domain/src/paths.rs`).
 */
export interface Routes {
  readonly public: readonly AnyRoute[];
  readonly root: readonly AnyRoute[];
  readonly shell: readonly AnyRoute[];
  readonly settings: readonly AnyRoute[];
}

/**
 * A link in a list the app draws: where it goes, which must be one of the build's pages (its own
 * or the app's), and what it says.
 */
export interface Entry {
  readonly to: NonNullable<ToOptions["to"]>;
  readonly label: string;
}

/**
 * A link the sidebar draws, as it draws its own pages': an `Entry`, with its icon's strokes, which
 * the sidebar draws in the frame its own icons have (16 units square, a 1.5-unit round stroke, in
 * the current color), so the build's look like the app's.
 */
export interface SidebarEntry extends Entry {
  readonly icon: ReactNode;
}

/** Everything a build may add or replace, but its pages (`routes`, above). */
export interface Extensions {
  /**
   * Settings entries after the app's own (Meters, Apps, Keys, People, History, Your account),
   * each a page. A hook, called where the list is drawn, so it may read what decides them, such
   * as a setting of its server's or the organization's state; undefined, as empty, while it has
   * none to give.
   */
  readonly useSettings: () => readonly Entry[] | undefined;
  /**
   * Links at the sidebar's foot, above Support, each to a page: for every signed-in person the
   * sidebar is drawn for, in an organization or not. A hook, called where the sidebar is drawn,
   * so it may read what decides them, such as who the person is; undefined, as empty, while it
   * has none to give. A screen too narrow for the sidebar draws none of them, as it draws none of
   * the app's own pages.
   */
  readonly useSidebar: () => readonly SidebarEntry[] | undefined;
  /**
   * What a signed-in person sees when the app offers them no organization, beside the sidebar, in
   * place of the organization's pages.
   */
  readonly NoOrganization: ComponentType;
  /**
   * Drawn at the top of every page of the organization, above the page, across its width:
   * notices for the person, which draw nothing when there is nothing to say.
   */
  readonly Notices: ComponentType;
  /**
   * The organization the app shows the person, from their account and the organization a link
   * named, if one did (`LINKED_KEY` in `lib/tenant.ts`), or null for none: whose pages it shows.
   * A hook, called once the account has loaded, so it may read more; undefined until it has what
   * it needs, while the app waits. The community's is the person's membership, since a Tidegate
   * holds one organization; a build that holds more chooses among them, and may offer one the
   * person may open some other way, whose calls the server then answers by its own rules. One
   * the server lets the person only read there is `readOnly`, and the app draws no control that
   * would change it (`lib/access.ts`).
   */
  readonly useOrganization: (
    account: Account,
    linked: string | undefined,
  ) => Tenant | null | undefined;
  /**
   * Drawn in the person's menu, at the sidebar's foot, between who they are and signing out,
   * while the app shows them an organization, whose name the menu's button already shows. The
   * community's draws nothing; a build that holds more organizations draws a way between them.
   * The menu's items are `Menu` items (`@base-ui/react/menu`), drawn as `menuItem`
   * (`components/ui/menu.tsx`) draws them.
   */
  readonly OrganizationMenu: ComponentType;
  /**
   * The organization an agent the person lets in acts in, on its consent page (`app/authorize.tsx`),
   * drawn only for a person the app shows an organization: a field labeled Organization, showing
   * `value`, which starts as that organization. The community's names it; a build that holds more
   * may let the person choose another, calling `onChange` with it.
   */
  readonly AgentOrganization: ComponentType<{
    readonly value: Tenant;
    readonly onChange: (organization: Tenant) => void;
  }>;
  /** What the People page draws that a build may replace or add to (`app/people.tsx`). */
  readonly people: People;
  /**
   * What the sign-in page says besides its title and buttons, given the providers this Tidegate
   * offers (undefined while they load), and where it links to, such as a page of the build's to
   * sign up from. A hook, called where the page is drawn, so a build may read what decides them,
   * such as a setting of its server's; undefined while it waits, and the page leaves the words out
   * until then.
   */
  readonly useSignInWords: (
    providers: readonly SignInProvider[] | undefined,
  ) => SignInWords | undefined;
}

/**
 * The words of a page someone signs in from (`components/front-door.tsx`), such as the sign-in
 * page: who signs in, and with what.
 */
export interface SignInWords {
  /** The line under the title. */
  readonly lead: string;
  /** A line under the buttons, or null for none. */
  readonly foot: string | null;
  /**
   * A line at the end, which links to another page someone signs in from, as a page to sign up
   * from and the sign-in page link to each other, or null for none. The link keeps the page the
   * person goes back to once signed in (`return_to`), so that page must take it too.
   */
  readonly link: PageLink | null;
}

/** A link with a line before it: "New to Tidegate?", then "Create an account". */
export interface PageLink extends Entry {
  /** What comes before the link. */
  readonly prompt: string;
}

/**
 * The People page's parts a build may replace or add. Each reads the organization through the
 * app's hooks (`useTenant`, `useCan`). Each may be left out: the page's own control stays where
 * there is none, and loads with the page, as a part of it.
 */
export interface People {
  /**
   * How a person is added: the control in the page's header, in place of the app's own. Drawn,
   * as the app's own is, only for a person with the members capability. It is given the app's
   * own as `Default`, to draw instead, or beside its own, when it chooses.
   */
  readonly AddPerson?: ComponentType<{ readonly Default: ComponentType }>;
  /**
   * Drawn below the people table, or what the page shows in its place while it loads, fails, or
   * is empty, for anyone who may open the page. The page sets no space above it; it brings its
   * own.
   */
  readonly After?: ComponentType;
}
