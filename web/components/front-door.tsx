import { Link } from "@tanstack/react-router";
import type { ReactNode } from "react";
import { GUIDE, SUPPORT_URL } from "../../src/guide.ts";
import type { SignInProvider } from "../../src/model.ts";
import { Wordmark } from "../app/layout.tsx";
import { ErrorMessage } from "./page.tsx";
import { Gauge } from "./spend.tsx";
import { buttonVariants } from "./ui/button.tsx";
import googleG from "../assets/google-g.svg";
import { cn } from "../lib/cn.ts";
import type { SignInWords } from "../lib/extensions.ts";
import type { useSignInProviders } from "../lib/features.ts";

/** Where each provider's sign-in starts, on the server (`crates/server/src/sign_in.rs`). */
const START: Record<
  SignInProvider,
  { readonly path: string; readonly name: string; readonly icon: () => ReactNode }
> = {
  google: { path: "/auth/sign-in", name: "Google", icon: GoogleIcon },
  github: { path: "/auth/github/sign-in", name: "GitHub", icon: GitHubIcon },
};

/** Tidegate's own page on Attune's site, which says what it is: where its wordmark goes from here. */
const ABOUT = "https://attune.inc/tidegate";

interface FrontDoorProps {
  /** The page's title, such as "Sign in to Tidegate". */
  readonly heading: string;
  /** What each provider's button does, before "with Google": "Continue", or "Sign up". */
  readonly action: string;
  /**
   * The providers this Tidegate signs people in with (`useSignInProviders`), a button for each.
   */
  readonly providers: ReturnType<typeof useSignInProviders>;
  /** What the page says besides its title and buttons; undefined, and left out, while it loads. */
  readonly words: SignInWords | undefined;
  /** The page to send the person back to once they have signed in, if any. */
  readonly returnTo: string | undefined;
}

/**
 * A page where someone who isn't signed in starts to: a choice of the providers this Tidegate
 * offers, under the page's words for who signs in and with what. Each goes through the server,
 * which signs the person in, making their account first where the deployment takes sign-ups, and
 * sends them back to `returnTo` once they have (the server reads it again, and sends them only to
 * the app's own pages). The sign-in page is one (`app/sign-in.tsx`); a build may add another, such
 * as a page to sign up from, which its words and the sign-in page's then link between.
 *
 * It is the app's front door: `/` sends anyone not signed in here, and Tidegate's own page, which
 * says what it is, is on Attune's site, where the wordmark goes. So it stands on its own, as a
 * product's sign-in page does: the choice on one side, and on a wide screen, beside it, a glimpse
 * of what is behind it (`Glimpse`).
 */
export function FrontDoor({ heading, action, providers, words, returnTo }: FrontDoorProps) {
  const query = returnTo === undefined ? "" : `?return_to=${encodeURIComponent(returnTo)}`;
  return (
    <div className="grid min-h-svh lg:grid-cols-[minmax(0,1fr)_minmax(0,1.1fr)]">
      {/* One column: the wordmark, the choice, and the links at its foot share its left edge. */}
      <div className="mx-auto flex min-h-svh w-full max-w-[24rem] flex-col px-5 sm:px-0">
        <header className="flex h-16 items-center sm:h-24">
          <Wordmark href={ABOUT} />
        </header>
        {/* Its content hangs from a fixed height rather than centering, so the buttons stay where
            they first appear however many there are and whatever the words under them say. */}
        <main className="flex-1 pt-[max(2.5rem,12svh)] pb-16">
          <h1 className="font-display text-[2rem] leading-[1.1] font-semibold tracking-[-0.035em] sm:text-[2.375rem]">
            {heading}
          </h1>
          {/* Its lines are held open while the words load, so the buttons don't move under it. */}
          <p className="mt-3 min-h-[3rem] text-[15px] leading-6 text-pretty text-soft">
            {words?.lead}
          </p>
          <div className="mt-8 flex flex-col gap-3">
            {providers.isPending ? (
              <>
                <output className="sr-only">Loading sign-in options…</output>
                <Placeholder />
                <Placeholder />
              </>
            ) : null}
            {providers.isError ? <ErrorMessage error={providers.error} /> : null}
            {providers.data?.providers.map((provider) => {
              const { path, name, icon: Icon } = START[provider];
              return (
                <a
                  className={cn(
                    buttonVariants({ variant: "secondary" }),
                    "h-12 w-full gap-3 text-[15px] no-underline shadow-[0_1px_2px_rgb(13_27_30/0.05)]",
                  )}
                  href={`${path}${query}`}
                  key={provider}
                >
                  <Icon />
                  {action} with {name}
                </a>
              );
            })}
          </div>
          {words === undefined || words.foot === null ? null : (
            <p className="mt-6 text-[13px] leading-5 text-pretty text-soft">{words.foot}</p>
          )}
          {/* The other page keeps where the person goes once signed in (`search`). */}
          {words === undefined || words.link === null ? null : (
            <p className="mt-8 text-[14px] leading-5 text-soft">
              {words.link.prompt}{" "}
              <Link className="font-medium text-ink" search={true} to={words.link.to}>
                {words.link.label}
              </Link>
            </p>
          )}
        </main>
        <footer className="flex flex-wrap items-center gap-x-6 gap-y-2 pb-8 text-[13px] text-soft">
          {[
            { href: GUIDE, label: "Guide" },
            { href: SUPPORT_URL, label: "Help" },
            { href: "https://attune.inc", label: "Attune" },
          ].map(({ href, label }) => (
            <a
              className="no-underline transition-colors hover:text-ink"
              href={href}
              key={label}
              rel="noreferrer"
              target="_blank"
            >
              {label}
            </a>
          ))}
        </footer>
      </div>
      <Glimpse />
    </div>
  );
}

/**
 * Budgets as the app draws them, with the app's own gauges: one month of an organization's, made
 * up, so it shows what signing in leads to, not anyone's spend. One budget is near its limit, so
 * the gauges show the colors they speak in.
 */
const GLIMPSE = [
  { name: "Support assistant", spent: 318, limit: 500 },
  { name: "Search indexing", spent: 1_140, limit: 1_250 },
  { name: "Call transcription", spent: 86, limit: 400 },
  { name: "Nightly evals", spent: 1_520, limit: 2_000 },
] as const;

const whole = new Intl.NumberFormat("en-US", {
  style: "currency",
  currency: "USD",
  maximumFractionDigits: 0,
});

/**
 * The page's other side, on a wide screen only: a glimpse of Budgets, and one line of what
 * Tidegate does. It is a picture, so screen readers skip it. Its gauges fill once as it appears,
 * unless the reader asks for less motion.
 */
function Glimpse() {
  return (
    <aside
      aria-hidden
      className="relative m-3 hidden overflow-hidden rounded-[1.75rem] bg-panel lg:flex lg:flex-col lg:justify-center"
    >
      <div className="bg-dawn absolute inset-0" />
      <div className="relative mx-auto w-full max-w-[28rem] px-10">
        <div className="overflow-hidden rounded-2xl border border-line bg-surface shadow-[0_24px_48px_-24px_rgb(13_27_30/0.25)]">
          <div className="flex items-baseline justify-between bg-sunken px-5 py-3">
            <span className="font-display text-base font-semibold tracking-[-0.01em]">Budgets</span>
            <span className="text-xs text-soft">This month</span>
          </div>
          {GLIMPSE.map(({ name, spent, limit }) => (
            <div className="border-t border-line px-5 py-4" key={name}>
              <div className="flex items-baseline justify-between gap-4">
                <span className="font-medium">{name}</span>
                <span className="text-[13px] text-soft tabular-nums">
                  <span className="text-ink">{whole.format(spent)}</span> of {whole.format(limit)}
                </span>
              </div>
              <Gauge
                className="mt-2.5 motion-safe:[&>:first-child]:origin-left motion-safe:[&>:first-child]:animate-fill"
                limit={limit}
                spent={spent}
              />
            </div>
          ))}
        </div>
        <p className="mt-10 font-display text-[1.5rem] leading-[1.25] font-semibold tracking-[-0.025em] text-pretty">
          Spend that stops at the limit you set.
        </p>
        <p className="mt-3 text-[15px] leading-6 text-pretty text-soft">
          Services reserve the cost of each paid API call before making it. Tidegate blocks calls
          that would exceed a budget.
        </p>
      </div>
    </aside>
  );
}

/** A button's place while the providers load. */
function Placeholder() {
  return <div aria-hidden className="h-12 rounded-full bg-track motion-safe:animate-pulse" />;
}

/**
 * Google's G, its standard gradient, from the assets Google gives its sign-in buttons, as its
 * branding guidelines ask (developers.google.com/identity/branding-guidelines).
 */
function GoogleIcon() {
  return <img alt="" className="size-[1.125rem] shrink-0" height={18} src={googleG} width={18} />;
}

/** GitHub's mark, in the text's color, so it turns light in the dark scheme. */
function GitHubIcon() {
  return (
    <svg aria-hidden className="size-[1.125rem] shrink-0" fill="currentColor" viewBox="0 0 16 16">
      <path d="M8 0C3.58 0 0 3.58 0 8c0 3.54 2.29 6.53 5.47 7.59.4.07.55-.17.55-.38 0-.19-.01-.82-.01-1.49-2.01.37-2.53-.49-2.69-.94-.09-.23-.48-.94-.82-1.13-.28-.15-.68-.52-.01-.53.63-.01 1.08.58 1.23.82.72 1.21 1.87.87 2.33.66.07-.52.28-.87.51-1.07-1.78-.2-3.64-.89-3.64-3.95 0-.87.31-1.59.82-2.15-.08-.2-.36-1.02.08-2.12 0 0 .67-.21 2.2.82.64-.18 1.32-.27 2-.27.68 0 1.36.09 2 .27 1.53-1.04 2.2-.82 2.2-.82.44 1.1.16 1.92.08 2.12.51.56.82 1.27.82 2.15 0 3.07-1.87 3.75-3.65 3.95.29.25.54.73.54 1.48 0 1.07-.01 1.93-.01 2.2 0 .21.15.46.55.38A8.013 8.013 0 0 0 16 8c0-4.42-3.58-8-8-8Z" />
    </svg>
  );
}
