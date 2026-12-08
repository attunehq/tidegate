// The community build's sign-in words (`Extensions.useSignInWords`): only a person some
// organization added signs in: with Google, by the email they were added by; or with GitHub, by
// the account they were added by or have linked. There is nowhere else to sign in from, so the page
// links nowhere.

import type { SignInProvider } from "../../src/model.ts";
import type { SignInWords } from "./extensions.ts";

/** The lead, which says who signs in. */
export const LEAD = "Sign in with the account your organization added.";

/**
 * The line under the buttons where GitHub is offered: it signs in an account an organization
 * added, or one linked first.
 */
export const GITHUB_FOOT =
  "Sign in with GitHub if your organization added your username, or after linking GitHub in account settings.";

/** The community's words, for `providers`. */
export function signInWords(providers: readonly SignInProvider[] | undefined): SignInWords {
  return {
    lead: LEAD,
    foot: providers?.includes("github") === true ? GITHUB_FOOT : null,
    link: null,
  };
}
