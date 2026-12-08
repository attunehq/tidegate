import { Menu } from "@base-ui/react/menu";
import { QueryClient, QueryClientProvider, useQuery } from "@tanstack/react-query";
import {
  HeadContent,
  Link,
  Outlet,
  useLocation,
  useMatchRoute,
  useRouter,
} from "@tanstack/react-router";
import { type ReactNode, useEffect, useId, useState, useSyncExternalStore } from "react";
import { extensions } from "#extensions";
import { GUIDE, guidePage, SUPPORT_EMAIL, SUPPORT_URL } from "../../src/guide.ts";
import type { Account } from "../../src/model.ts";
import { ErrorMessage, Loading } from "../components/page.tsx";
import { Button } from "../components/ui/button.tsx";
import { menuItem } from "../components/ui/menu.tsx";
import { ApiError, run } from "../lib/api.ts";
import { client } from "../lib/client.ts";
import { cn } from "../lib/cn.ts";
import type { Extensions } from "../lib/extensions.ts";
import { forgetSession, sessionToken, signIn, watchSession } from "../lib/session.ts";
import { LINKED_KEY, queryKeys, SignedContext, useSigned } from "../lib/tenant.ts";
import { SETTINGS } from "./settings.tsx";

/** Every page: what it has read, and its title. */
export default function RootLayout() {
  return (
    <Queries>
      <HeadContent />
      <Outlet />
    </Queries>
  );
}

/**
 * Every page but signing in needs a signed-in person. Someone without a session is sent to choose
 * how to sign in (`app/sign-in.tsx`), and comes back to the page they came from once they have.
 */
export function SignedLayout() {
  return (
    <SignedIn>
      <Outlet />
    </SignedIn>
  );
}

/** A refused or malformed call fails the same way again, so only a lost connection is retried. */
function retryable(failures: number, error: Error): boolean {
  return failures < 2 && !(error instanceof ApiError && error.error._tag !== "HttpClientError");
}

/**
 * What every page has read, kept for 30 seconds before a page that shows it, or the window
 * regaining focus, reads it again, so moving between pages reuses what was just read rather than
 * asking the server again. Someone else's change shows within that, and a person's
 * own at once, since each change reads again what it touches (`lib/change.ts`). Spend, which
 * services move between visits, is read on each visit to Budgets and Spend all the same.
 */
function Queries({ children }: { readonly children: ReactNode }) {
  const [queries] = useState(
    () => new QueryClient({ defaultOptions: { queries: { retry: retryable, staleTime: 30_000 } } }),
  );
  return <QueryClientProvider client={queries}>{children}</QueryClientProvider>;
}

/** Draws its children once the person's account has loaded, or sends them to sign in. */
function SignedIn({ children }: { readonly children: ReactNode }) {
  const [token] = useState(sessionToken);
  const account = useQuery({
    queryKey: queryKeys.account,
    queryFn: () => run(client.account.account()),
    enabled: token !== null,
  });
  const ended = account.error instanceof ApiError && account.error.error._tag === "Unauthorized";
  const signingIn = token === null || ended;
  // The client reads the token as it calls, so a session another tab replaces would answer for
  // someone else under this person's name: start over as whoever is signed in now.
  useEffect(() => watchSession(() => globalThis.location.reload()), []);
  useEffect(() => {
    if (!signingIn) return;
    forgetSession();
    signIn();
  }, [signingIn]);
  if (signingIn || account.isPending) return <Frame>{<Loading />}</Frame>;
  // Only an account never read stops the pages. Reading it again, as the window regains focus,
  // may fail for a moment; the pages go on with the one read before, so whatever is open, such as
  // a key's secret shown once, stays open.
  if (account.data === undefined) {
    return (
      <Frame>
        <ErrorMessage error={account.error ?? new Error("the account didn't load")} />
      </Frame>
    );
  }
  return <Shown account={account.data}>{children}</Shown>;
}

/**
 * Draws its children with the organization the app shows the person, from the build
 * (`lib/extensions.ts`), once it has it.
 */
function Shown({ account, children }: { readonly account: Account; readonly children: ReactNode }) {
  // A link may name its organization, as mail's do. The build's organization reads it, and then
  // it leaves the address, so a reload is the page alone.
  const linked = useLocation({
    select: (location) => new URLSearchParams(location.searchStr).get(LINKED_KEY) ?? undefined,
  });
  const tenant = useOrganization(account, linked);
  const router = useRouter();
  useEffect(() => {
    if (linked === undefined || tenant === undefined) return;
    const address = new URL(globalThis.location.href);
    address.searchParams.delete(LINKED_KEY);
    void router.navigate({
      href: `${address.pathname}${address.search}${address.hash}`,
      replace: true,
    });
  }, [linked, tenant, router]);
  if (tenant === undefined) return <Frame>{<Loading />}</Frame>;
  return <SignedContext value={{ account, tenant: tenant ?? undefined }}>{children}</SignedContext>;
}

/**
 * The build's organization and sidebar links, read through what every build provides
 * (`lib/extensions.ts`), so the layout passes it all of it.
 */
const { useOrganization, useSidebar }: Extensions = extensions;

/** A page on its own, under the wordmark, for an agent's consent and for confirming an alert address. */
export function Frame({ children }: { readonly children: ReactNode }) {
  return (
    <div className="min-h-svh">
      <header className={masthead}>
        <div className="mx-auto flex h-14 max-w-5xl items-center px-4 sm:px-6">
          <Wordmark />
        </div>
      </header>
      <main className="mx-auto max-w-xl px-4 py-12 sm:px-6">{children}</main>
    </div>
  );
}

/** The header a page on its own sits under, as attune.inc's masthead: paper, over a hairline. */
const masthead = "sticky top-0 z-20 border-b border-line bg-page/90 backdrop-blur-md";

const wordmark =
  "flex items-center gap-2 font-display text-[1.1875rem] leading-none font-semibold tracking-[-0.03em] text-ink no-underline";

/**
 * Attune's mark, then the product's name in Attune's display face, linking to the organization's
 * spend; or, given `href`, to that address, such as Tidegate's own page on Attune's site.
 */
export function Wordmark({ href }: { readonly href?: string }) {
  return href === undefined ? (
    <Link className={wordmark} to="/spend">
      <AttuneMark />
      Tidegate
    </Link>
  ) : (
    <a className={wordmark} href={href}>
      <AttuneMark />
      Tidegate
    </a>
  );
}

/**
 * Attune's mark, from attune.inc's favicon: an A in the ink, over a bar of the mark's light. The
 * A takes the text's color, so it turns light in the dark scheme as the favicon's does.
 */
function AttuneMark() {
  // Its own gradient's name, so two marks on one page never share one, where hiding the first
  // would hide the second's too.
  const light = useId();
  return (
    <svg aria-hidden className="size-[1.375rem]" viewBox="96 40 320 448">
      <defs>
        <linearGradient id={light} x1="0" x2="1" y1="0" y2="0">
          <stop offset="0" stopColor="var(--color-light-start)" />
          <stop offset="1" stopColor="var(--color-light-end)" />
        </linearGradient>
      </defs>
      <path
        d="M223 89H289L375 423H320L300 338H213L192 423H137Z M256 162L225 291H288Z"
        fill="currentColor"
        fillRule="evenodd"
        transform="translate(256 220) scale(1.22) translate(-256 -256)"
      />
      <rect fill={`url(#${light})`} height="48" rx="24" width="320" x="96" y="440" />
    </svg>
  );
}

/** A page of the sidebar: where its link goes, the addresses it stays lit on, and its icon. */
interface Page {
  readonly to: string;
  readonly section: string;
  readonly label: string;
  readonly icon: ReactNode;
}

/** The pages at the sidebar's top, which people use day to day. */
const NAV: readonly Page[] = [
  { to: "/spend", section: "/spend", label: "Spend", icon: <SpendIcon /> },
  { to: "/budgets", section: "/budgets", label: "Budgets", icon: <BudgetsIcon /> },
];

/**
 * Settings, at the sidebar's foot under Support. It opens at its first page, so clicking it there
 * doesn't add a step to the browser's history.
 */
const SETTINGS_PAGE: Page = {
  to: SETTINGS[0].to,
  section: "/settings",
  label: "Settings",
  icon: <SettingsIcon />,
};

/**
 * The organization's pages, the width of the window, beside the sidebar that moves between them:
 * Attune's mark at its top, then Spend and Budgets; Support, Settings, and the person and their
 * organization at its foot. A screen narrower than the pages are drawn for, a phone's, has a bar
 * across its top instead, with the mark, Support, and the person's menu, over a line asking for a
 * wider screen (`NarrowScreen`).
 */
export function Shell() {
  const { tenant } = useSigned();
  // One measure decides the sidebar, the bar, and whether the pages draw, so they never disagree;
  // and only one of the sidebar and the bar is drawn, so a menu open in one closes with it.
  const wide = useWide();
  return (
    <div className={cn("min-h-svh", wide && "grid grid-cols-[15rem_minmax(0,1fr)]")}>
      {wide ? (
        <header className="sticky top-0 z-20 flex h-svh overflow-y-auto border-r border-line bg-page">
          <Sidebar />
        </header>
      ) : (
        <header className={cn(masthead, "flex h-14 items-center gap-1 px-4")}>
          <div className="mr-auto">
            <Wordmark />
          </div>
          <SupportMenu compact />
          <AccountMenu compact />
        </header>
      )}
      <main className="min-w-0 px-4 py-8 sm:px-6 sm:py-10 lg:px-10">
        {/* The build's notices, if any (`lib/extensions.ts`). */}
        <extensions.Notices />
        {/* Someone in no organization reads how to be added at any width. The pages mount only
            once the screen is wide, rather than hiding there, so what they do as they open, such
            as scrolling to a linked budget, happens where it can be seen. */}
        {tenant === undefined ? (
          <extensions.NoOrganization />
        ) : wide ? (
          <Outlet />
        ) : (
          <NarrowScreen />
        )}
      </main>
    </div>
  );
}

/** The sidebar's contents. */
function Sidebar() {
  const { tenant } = useSigned();
  const added = useSidebar();
  return (
    <div className="flex min-h-full w-full flex-col gap-4 p-3">
      <div className="flex h-10 items-center justify-between pl-2.5">
        <Wordmark />
      </div>
      <nav aria-label="Pages" className="flex flex-1 flex-col gap-0.5">
        {tenant === undefined ? null : NAV.map((page) => <PageLink key={page.label} page={page} />)}
        <div className="mt-auto flex flex-col gap-0.5">
          {/* The build's links, if any (`lib/extensions.ts`). */}
          {added?.map((entry) => (
            <PageLink
              key={entry.label}
              page={{
                to: entry.to,
                section: entry.to,
                label: entry.label,
                icon: <Icon>{entry.icon}</Icon>,
              }}
            />
          ))}
          <SupportMenu />
          {tenant === undefined ? null : <PageLink page={SETTINGS_PAGE} />}
        </div>
      </nav>
      <AccountMenu />
    </div>
  );
}

/** A page's link in the sidebar, lit on any of its addresses. */
function PageLink({ page: { to, section, label, icon } }: { readonly page: Page }) {
  const matchRoute = useMatchRoute();
  const active = matchRoute({ to: section, fuzzy: true }) !== false;
  return (
    <Link
      aria-current={active ? "page" : undefined}
      className={cn(
        row,
        active ? "bg-panel text-ink" : "text-soft hover:bg-panel/60 hover:text-ink",
      )}
      to={to}
    >
      {icon}
      {label}
    </Link>
  );
}

/**
 * What the organization's pages show on a screen narrower than they're drawn for, a phone's: its
 * tables and charts need the width, so it asks for a wider one rather than drawing them cramped.
 * Signing in, an agent's consent, and the page for someone in no organization stay usable at any
 * width.
 */
function NarrowScreen() {
  return (
    <div className="mx-auto max-w-sm py-10 text-center">
      <h1 className="font-display text-xl font-semibold tracking-[-0.02em]">
        Tidegate needs a wider screen
      </h1>
      <p className="mt-2 text-soft">
        Budgets and spend tables need more room. Open Tidegate on a computer or widen this window.
      </p>
    </div>
  );
}

/**
 * As wide as the pages are drawn for: 768 pixels at the browser's default text size, in rem as
 * Tailwind's `md` is, so it scales with a person's chosen text size as the page's own styles do.
 */
const WIDE = "(min-width: 48rem)";

function subscribeWide(onChange: () => void) {
  const query = globalThis.matchMedia(WIDE);
  query.addEventListener("change", onChange);
  return () => query.removeEventListener("change", onChange);
}

/** Whether the screen is as wide as the pages are drawn for, following it as it changes. */
function useWide(): boolean {
  return useSyncExternalStore(subscribeWide, () => globalThis.matchMedia(WIDE).matches);
}

/** A row of the sidebar: a page, or a menu at its foot. */
const row =
  "flex h-9 w-full cursor-pointer items-center gap-2.5 rounded-lg px-2.5 text-left text-[15px] font-medium no-underline transition-colors";

const popup =
  "min-w-52 rounded-xl border border-line bg-surface p-1 text-sm text-ink shadow-[0_12px_32px_-12px_rgb(13_27_30/0.28)] outline-none";
const trigger =
  "flex h-8 cursor-pointer items-center gap-2 rounded-full px-3 font-medium text-ink transition-colors hover:bg-panel data-[popup-open]:bg-panel";
/** A sidebar menu's trigger, lit while it is open. */
const menuRow = cn(
  row,
  "text-soft hover:bg-panel/60 hover:text-ink data-[popup-open]:bg-panel data-[popup-open]:text-ink",
);
/** A narrow screen's bar's button: a round icon. */
const iconButton = cn(trigger, "size-9 justify-center px-0");

/**
 * Where a menu opens: upward from the sidebar's foot, or, `compact` in a narrow screen's bar,
 * downward from its right end; over the sticky bar either way.
 */
function opening(compact: boolean) {
  return compact
    ? ({ align: "end", className: "z-40", side: "bottom", sideOffset: 6 } as const)
    : ({ align: "start", className: "z-40", side: "top", sideOffset: 4 } as const);
}

/**
 * Where to learn Tidegate and where to get help with it, none of which is a page of the app, so
 * each opens beside it: the docs (the user guide, on Attune's site) and its page on connecting an
 * agent, then Tidegate's community on GitHub (through the server's `/community`), for questions
 * and bugs, and Attune's email, for paid plans and anything that shouldn't be public.
 */
function SupportMenu({ compact = false }: { readonly compact?: boolean }) {
  const away = { className: menuItem, closeOnClick: true, rel: "noreferrer", target: "_blank" };
  return (
    <Menu.Root>
      {compact ? (
        <Menu.Trigger aria-label="Support" className={iconButton}>
          <HelpIcon />
        </Menu.Trigger>
      ) : (
        <Menu.Trigger className={menuRow}>
          <HelpIcon />
          Support
        </Menu.Trigger>
      )}
      <Menu.Portal>
        <Menu.Positioner {...opening(compact)}>
          <Menu.Popup className={popup}>
            <Menu.LinkItem {...away} href={GUIDE}>
              <DocsIcon />
              <span className="flex-1">Docs</span>
              <Away />
            </Menu.LinkItem>
            <Menu.LinkItem {...away} href={guidePage("agents")}>
              <AgentIcon />
              <span className="flex-1">Connect an agent</span>
              <Away />
            </Menu.LinkItem>
            <Menu.Separator className="my-1 h-px bg-line" />
            <Menu.LinkItem {...away} href={SUPPORT_URL}>
              <CommunityIcon />
              <span className="flex-1">Ask the community</span>
              <Away />
            </Menu.LinkItem>
            <Menu.LinkItem
              className={cn(menuItem, "items-start")}
              closeOnClick
              href={`mailto:${SUPPORT_EMAIL}`}
            >
              <span className="mt-0.5 flex">
                <EmailIcon />
              </span>
              <span className="flex flex-col">
                Email support
                <span className="text-[13px] text-soft">{SUPPORT_EMAIL}</span>
              </span>
            </Menu.LinkItem>
          </Menu.Popup>
        </Menu.Positioner>
      </Menu.Portal>
    </Menu.Root>
  );
}

/**
 * Who is signed in and the organization the pages show, at the sidebar's foot: a menu, opening
 * upward, with the person, what the build adds about the organization (`lib/extensions.ts`), and
 * signing out. `compact`, in a narrow screen's bar, shows only the person's initial, and opens
 * downward.
 */
function AccountMenu({ compact = false }: { readonly compact?: boolean }) {
  const { account, tenant } = useSigned();
  const { name, email } = account.person;
  const signOut = async () => {
    // The session ends here whether or not the server heard; it expires there on its own.
    await run(client.account.signOut()).catch(() => undefined);
    forgetSession();
    globalThis.location.assign("/");
  };
  const label = `Account: ${name ?? email}${tenant === undefined ? "" : `, ${tenant.name}`}`;
  const initial = (
    <span
      aria-hidden
      className="bg-light grid size-7 shrink-0 place-items-center rounded-full font-display text-[13px] font-semibold text-[#0d1b1e]"
    >
      {(name ?? email).slice(0, 1).toUpperCase()}
    </span>
  );
  return (
    <Menu.Root>
      {compact ? (
        <Menu.Trigger aria-label={label} className={iconButton}>
          {initial}
        </Menu.Trigger>
      ) : (
        <Menu.Trigger aria-label={label} className={cn(menuRow, "h-auto py-2 text-ink")}>
          {initial}
          <span className="flex min-w-0 flex-1 flex-col leading-tight">
            <span className="truncate">{name ?? email}</span>
            {tenant === undefined ? null : (
              <span className="truncate text-[13px] font-normal text-soft">{tenant.name}</span>
            )}
          </span>
          <ChevronUp />
        </Menu.Trigger>
      )}
      <Menu.Portal>
        <Menu.Positioner {...opening(compact)}>
          <Menu.Popup className={popup}>
            <div className="px-2.5 py-1.5">
              {name === null ? null : <div className="font-medium">{name}</div>}
              <div className="text-soft">{email}</div>
            </div>
            {tenant === undefined ? null : <extensions.OrganizationMenu />}
            <Menu.Separator className="my-1 h-px bg-line" />
            <Menu.Item className={menuItem} onClick={() => void signOut()}>
              <SignOutIcon />
              Sign out
            </Menu.Item>
          </Menu.Popup>
        </Menu.Positioner>
      </Menu.Portal>
    </Menu.Root>
  );
}

/** A refusal page's way out, for someone signed in as the wrong person. */
export function SignOutButton() {
  return (
    <Button
      onClick={() => {
        void run(client.account.signOut())
          .catch(() => undefined)
          .then(() => {
            forgetSession();
            signIn();
          });
      }}
    >
      Sign in as someone else
    </Button>
  );
}

/** A chevron pointing up, for a menu that opens upward. */
function ChevronUp() {
  return (
    <svg
      aria-hidden
      className="shrink-0 text-soft"
      fill="none"
      height="12"
      stroke="currentColor"
      strokeWidth="1.5"
      viewBox="0 0 12 12"
      width="12"
    >
      <path d="m3 7.5 3-3 3 3" strokeLinecap="round" strokeLinejoin="round" />
    </svg>
  );
}

/** A plug, for connecting an agent. */
function AgentIcon() {
  return (
    <Icon>
      <path d="M5.5 1.5v3M10.5 1.5v3M3.5 4.5h9v2.5a4.5 4.5 0 0 1-9 0V4.5ZM8 11.5v3" />
    </Icon>
  );
}

/** A door, for signing out. */
function SignOutIcon() {
  return (
    <Icon>
      <path d="M6 2.5H3.5v11H6M10.5 5l3 3-3 3M13.5 8H6.5" />
    </Icon>
  );
}

/** A menu item's icon: 16 pixels, drawn in strokes of the muted ink. */
function Icon({ children }: { readonly children: ReactNode }) {
  return (
    <svg
      aria-hidden="true"
      className="shrink-0 text-soft"
      fill="none"
      height="16"
      stroke="currentColor"
      strokeLinecap="round"
      strokeLinejoin="round"
      strokeWidth="1.5"
      viewBox="0 0 16 16"
      width="16"
    >
      {children}
    </svg>
  );
}

/** A question mark in a ring, as the pages' own help (`components/ui/help.tsx`) has. */
function HelpIcon() {
  return (
    <svg
      aria-hidden
      className="shrink-0"
      fill="none"
      height="16"
      stroke="currentColor"
      strokeLinecap="round"
      strokeLinejoin="round"
      strokeWidth="1.5"
      viewBox="0 0 16 16"
      width="16"
    >
      <circle cx="8" cy="8" r="6.25" />
      <path d="M6.3 6.2a1.75 1.75 0 0 1 3.4.6c0 1.2-1.7 1.5-1.7 2.6" />
      <circle cx="8" cy="11.4" fill="currentColor" r="0.25" />
    </svg>
  );
}

/** An open book, for the docs. */
function DocsIcon() {
  return (
    <Icon>
      <path d="M8 4.5C6.8 3.4 4.9 3 2.5 3v9.5c2.4 0 4.3.4 5.5 1.5 1.2-1.1 3.1-1.5 5.5-1.5V3c-2.4 0-4.3.4-5.5 1.5ZM8 4.5V14" />
    </Icon>
  );
}

/** Two speech bubbles, for the community. */
function CommunityIcon() {
  return (
    <Icon>
      <path d="M10.5 6.5V3.5a1 1 0 0 0-1-1h-6a1 1 0 0 0-1 1v4a1 1 0 0 0 1 1h1v2l2-2" />
      <path d="M8.5 8.5v1a1 1 0 0 0 1 1h1.5l2 2v-2h.5a1 1 0 0 0 1-1v-3a1 1 0 0 0-1-1h-3" />
    </Icon>
  );
}

/** An envelope, for email. */
function EmailIcon() {
  return (
    <Icon>
      <rect height="10" rx="1.5" width="12" x="2" y="3" />
      <path d="m2.5 4 5.5 4.5L13.5 4" />
    </Icon>
  );
}

/** An arrow out, for a link that opens beside the app. */
function Away() {
  return (
    <svg
      aria-hidden="true"
      className="shrink-0 text-soft"
      fill="none"
      height="12"
      stroke="currentColor"
      strokeLinecap="round"
      strokeLinejoin="round"
      strokeWidth="1.5"
      viewBox="0 0 12 12"
      width="12"
    >
      <path d="M4.5 2.5h5v5M9.5 2.5 3 9" />
    </svg>
  );
}

/** Bars, for Spend. */
function SpendIcon() {
  return (
    <Icon>
      <path d="M3 13.5V9M6.5 13.5V5M10 13.5V7.5M13.5 13.5V3" />
    </Icon>
  );
}

/** A gauge, for Budgets. */
function BudgetsIcon() {
  return (
    <Icon>
      <path d="M2.5 12a5.5 5.5 0 1 1 11 0M8 12l2.5-3.5" />
      <circle cx="8" cy="12" fill="currentColor" r="0.75" />
    </Icon>
  );
}

/** Sliders, for Settings. */
function SettingsIcon() {
  return (
    <Icon>
      <path d="M2.5 5h6M12.5 5h1M2.5 11h1M7.5 11h6" />
      <circle cx="10.5" cy="5" r="1.75" />
      <circle cx="5.5" cy="11" r="1.75" />
    </Icon>
  );
}
