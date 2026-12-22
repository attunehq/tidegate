// How the pages call the API: through a client built from the API's own definition
// (`src/api.ts`), so a change to the API the pages do not follow fails the type check. The pages
// share one (`lib/client.ts`), whose every request carries the signed-in person's session token
// (`lib/session.ts`); the server finds their role in the organization a call names as it answers
// it.

import { Effect, Layer } from "effect";
import { FetchHttpClient, HttpClientRequest } from "effect/http";
import { HttpApiClient, HttpApiMiddleware } from "effect/http-api";
import { Authentication, TidegateApi } from "../../src/api.ts";

export type Client = HttpApiClient.ForApi<typeof TidegateApi>;

/**
 * Whatever a tenant endpoint, linking a sign-in account, confirming an alert address, or
 * disconnecting an agent can fail with, as the client decodes it.
 */
export type CallError =
  | Effect.Error<ReturnType<Client["tenant"][keyof Client["tenant"]]>>
  | Effect.Error<ReturnType<Client["account"]["link"]>>
  | Effect.Error<ReturnType<Client["confirmAlertAddress"]>>
  | Effect.Error<ReturnType<Client["account"]["disconnectAgent"]>>;

/** What a failed call means to the person who made it. */
export function describe(error: CallError): string {
  switch (error._tag) {
    case "Unauthorized":
      return "Your session expired. Reload the page to sign in again.";
    case "Forbidden":
      return "You don't have permission to do that in this organization.";
    // The deployment says why, in words meant for the person.
    case "NotAdmitted":
      return error.message;
    case "Unavailable":
      return error.retryAfter === null
        ? error.message
        : `${error.message} Try again in ${seconds(error.retryAfter)}.`;
    case "TooManyRequests":
      return `Too many requests at once. Try again in ${seconds(error.retryAfter)}.`;
    case "AppNotFound":
      return `App ${error.id} no longer exists.`;
    case "AppHasSpend":
      return `Can't remove app ${error.id} because its keys have recorded spend.`;
    case "AppHasKeys":
      return `Can't remove app ${error.id} while keys belong to it. Revoke them first.`;
    case "UnknownApp":
      return `No app found with ID ${error.app}.`;
    case "MeterConflict":
      return `A meter with ID ${error.id} already exists with different settings.`;
    case "MeterNotFound":
      return `Meter ${error.id} no longer exists.`;
    case "MeterHasSpend":
      return `Can't remove meter ${error.id} because spend has already been recorded on it.`;
    case "PriceConflict":
      return `Meter ${error.meter} already has a price starting at that time. Remove the existing one first.`;
    case "PriceNotFound":
      return "That price no longer exists.";
    case "PriceInUse":
      return `Can't remove the earliest price for ${error.meter} while dollar budget ${error.budget} depends on it. Add an earlier price or remove the budget first.`;
    case "UnpricedMeter":
      return `Meter ${error.meter} needs a price covering the start of budget ${error.budget}'s window, or use a unit-based budget instead.`;
    case "BudgetConflict":
      return `A budget with ID ${error.id} already exists with different settings.`;
    case "BudgetNameTaken":
      return `A budget named “${error.name}” already exists. Rename or archive it first.`;
    case "UnknownMeter":
      return `No meter found with ID ${error.meter}.`;
    case "BudgetNotFound":
      return `Budget ${error.id} no longer exists.`;
    case "KeyNotFound":
      return "That key no longer exists.";
    case "MemberNotFound":
      return "That person is no longer in this organization.";
    case "MemberConflict":
      return `${error.email} is already in this organization with a different role. Change their role instead.`;
    case "MembershipNeedsAcceptance":
      return error.message;
    case "GitHubAccountNotFound":
      return `Couldn't find GitHub user ${error.login}. Check the username and try again.`;
    case "GitHubUnavailable":
      return "Couldn't reach GitHub. Try again in a moment.";
    case "AlertsNeedDailyWindows":
      return `Budget ${error.budget} resets more often than once a day, so alerts aren't supported.`;
    case "SpendReportTooLarge":
      return "This report is too large to show. Choose a shorter range, longer periods, a filter, or a different grouping.";
    case "MailOff":
      return "Email isn't enabled on this server.";
    case "SlackOff":
      return "Slack alerts aren't enabled on this server.";
    case "SlackChannelNotFound":
      return "That Slack channel is no longer connected.";
    case "UnknownBudget":
      return `No budget found with ID ${error.budget}.`;
    case "TooManyConfirmations":
      return "Too many confirmation emails have been sent today. Try again tomorrow.";
    case "ConfirmationNotFound":
      return "This link is invalid or expired. Ask an organization admin to resend it from Settings → Alerts.";
    case "LastAdmin":
      return "Organizations need at least one admin. Promote someone else first.";
    case "SignInAgain":
      return "Please sign in again — linking an account requires a sign-in within the last 10 minutes.";
    case "AgentNotFound":
      return "That agent is no longer connected.";
    case "ProviderOff":
      return `${error.provider === "github" ? "GitHub" : "Google"} sign-in isn't enabled on this server.`;
    case "GitHubAppOff":
      return "No GitHub App is configured on this server.";
    case "GitHubNotLinked":
      return "Link your GitHub account under Settings → Your account first so Tidegate can verify organization ownership.";
    case "NotGitHubOwner":
      return `Your linked GitHub account isn't an owner of ${error.account}. Ask an owner of ${error.account} to connect it.`;
    case "InstallationNotFound":
      return "Your linked GitHub account doesn't own that GitHub App installation. Check that the app is installed on GitHub and not suspended, and that the account linked under Settings → Your account is an owner there.";
    case "InstallationConnected":
      return "That GitHub installation is already connected to another organization. Disconnect it there first.";
    case "GitHubConnectionNotFound":
      return "That GitHub installation is no longer connected.";
    // People never reserve or settle, so these reach a page only if the API changes under it.
    case "Denied":
    case "ReservationNotFound":
    case "ReservationConflict":
    case "AlreadySettled":
    case "MetersMismatch":
      return `Request rejected (${error._tag}).`;
    case "HttpClientError":
      return describeHttpError(error.reason);
    case "SchemaError":
      return "Received an unexpected response. Reload the page to get the latest version.";
  }
}

/** A count of seconds, in words. */
function seconds(count: number): string {
  return count === 1 ? "1 second" : `${count} seconds`;
}

/**
 * What a failure the endpoint doesn't declare means: no answer, or an answer outside the call's
 * own errors. The server answers every one of the latter with an error envelope (`_tag` and
 * `message`), such as `Internal` (500), `Unavailable` (503), or `BadRequest` (400), which the
 * client can't decode as the call's errors, so it arrives here with its status.
 */
function describeHttpError(reason: Extract<CallError, { _tag: "HttpClientError" }>["reason"]) {
  switch (reason._tag) {
    case "TransportError":
    case "InvalidUrlError":
      return "Couldn't reach Tidegate. Check your connection and try again.";
    case "EncodeError":
      return "Couldn't send that request. Reload the page to get the latest version.";
    case "StatusCodeError":
    case "DecodeError":
    case "EmptyBodyError":
      return reason.response.status >= 500
        ? "Something went wrong on the server. Try again in a moment."
        : "That request wasn't accepted. Reload the page to get the latest version.";
  }
}

/** A failed call, with what it means as its message. */
export class ApiError extends Error {
  readonly error: CallError;

  constructor(error: CallError) {
    super(describe(error));
    this.error = error;
  }
}

/** Runs a call as a promise, as TanStack Query takes it, which rejects with an `ApiError`. */
export function run<A>(call: Effect.Effect<A, CallError>): Promise<A> {
  return Effect.runPromise(call.pipe(Effect.mapError((error) => new ApiError(error))));
}

/** A client for the API at `baseUrl` that sends the token `getToken` returns, if any. */
export function makeClient(baseUrl: string, getToken: () => string | null): Client {
  const bearer = HttpApiMiddleware.layerClient(Authentication, ({ next, request }) =>
    Effect.suspend(() => {
      const token = getToken();
      return next(token === null ? request : HttpClientRequest.bearerToken(request, token));
    }),
  );
  return HttpApiClient.make(TidegateApi, { baseUrl }).pipe(
    Effect.provide(Layer.merge(FetchHttpClient.layer, bearer)),
    Effect.runSync,
  );
}
