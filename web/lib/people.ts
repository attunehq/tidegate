// How the People page names a person: what an admin types to add one, and how a member is shown.

import { Result } from "effect";
import { Email, GitHubLogin, githubLoginOf, MemberRequest } from "../../src/model.ts";
import { decodeForm, type Invalid } from "./form.ts";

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

/**
 * The request to add whom `named` names, with the rest of the request from `fields`. Who they are
 * is checked alone first, so a refusal is about the one kind of name the admin typed.
 */
export function memberRequest(
  named: ReturnType<typeof addressee>,
  fields: { readonly role: string; readonly mail?: boolean },
): Result.Result<MemberRequest, Invalid> {
  const who: Result.Result<string, Invalid> =
    "email" in named ? decodeForm(Email, named.email) : decodeForm(GitHubLogin, named.github);
  return Result.flatMap(who, () => decodeForm(MemberRequest, { ...named, ...fields }));
}
