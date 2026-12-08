// How the People page names a person: what an admin types to add one, and how a member is shown.

import { githubLoginOf } from "../../src/model.ts";

/**
 * How a person is shown by their email: a GitHub account's no-reply address, which is the email
 * of a person added by their GitHub account, as its login; any other, as it is.
 */
export function shownAddress(email: string): string {
  const login = githubLoginOf(email);
  return login === null ? email : `@${login} on GitHub`;
}

/**
 * What an admin typed to name a person, as a request names them: an email, or else a GitHub
 * username, with or without its `@`. Lower case, as both are kept.
 */
export function addressee(typed: string): { email: string } | { github: string } {
  const value = typed.trim().toLowerCase();
  return value.includes("@") && !value.startsWith("@")
    ? { email: value }
    : { github: value.replace(/^@/, "") };
}
