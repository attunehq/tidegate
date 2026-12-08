// The words the Alerts page says Slack channels in (`components/slack-channels.tsx`): what a
// channel gets (budget alerts, access changes, or both), why Slack stopped taking its posts, and
// how adding one ended.

import type { ChannelAlerts, SlackProblem } from "../../src/model.ts";

/** `words` as a list in a sentence: `a`, `a and b`, or `a, b, and c`. */
export function listed(words: readonly string[]): string {
  if (words.length <= 2) return words.join(" and ");
  return `${words.slice(0, -1).join(", ")}, and ${words.at(-1)}`;
}

/**
 * Which budgets' alerts a channel gets, in words that follow "gets": every budget's, the chosen
 * budgets' and apps', none (as an admin chose), or nothing, once every chosen budget and app was
 * removed. A budget is said by its name, as `nameOf` finds it, or by its id.
 */
export function channelGets(
  alerts: ChannelAlerts,
  nameOf: (budget: string) => string = (budget) => budget,
): string {
  if (alerts._tag === "All") return "all budgets";
  if (alerts._tag === "None") return "none";
  const { apps } = alerts;
  const budgets = alerts.budgets.map(nameOf);
  const ofApps = `all budgets for ${apps.length === 1 ? "app" : "apps"} ${listed(apps)}`;
  if (budgets.length === 0 && apps.length === 0)
    return "nothing (selected budgets and apps were removed)";
  if (apps.length === 0) return listed(budgets);
  if (budgets.length === 0) return ofApps;
  return `${listed(budgets)}, plus ${ofApps}`;
}

/**
 * Everything a channel gets, in words that follow "for": its budgets' alerts (as `channelGets`
 * says them) and access changes, either, or both.
 */
export function channelPosts(
  alerts: ChannelAlerts,
  accessChanges: boolean,
  nameOf: (budget: string) => string = (budget) => budget,
): string {
  if (alerts._tag === "None") return accessChanges ? "access changes" : "nothing";
  const budgets = channelGets(alerts, nameOf);
  if (!accessChanges) return budgets;
  // A list that already has its own "and" or commas takes a comma before the last item.
  return `${budgets}${/,| and /.test(budgets) ? ", and" : " and"} access changes`;
}

/** Why Slack stopped taking a channel's posts, and what brings it back. */
export const PROBLEMS: Record<SlackProblem, string> = {
  archived: "This channel was archived in Slack. Unarchive it there, then add it again.",
  channel_not_found: "Slack can no longer find this channel. Re-add or remove it.",
  removed: "Tidegate was removed from this Slack workspace. Add the channel again to resume posts.",
  prohibited:
    "Tidegate doesn't have permission to post in this channel. Pick another channel or ask a Slack admin.",
};

/** How adding a channel at Slack ended, as the server sends the admin back with it (`slack=`). */
export const OUTCOME_KEYS = [
  "added",
  "cancelled",
  "expired",
  "forbidden",
  "failed",
  "off",
] as const;

export type Outcome = (typeof OUTCOME_KEYS)[number];

/** What the Alerts page says of each way adding a channel ended. */
export const OUTCOMES: Record<Outcome, string> = {
  added: "Channel added. Tidegate will post a welcome message shortly.",
  cancelled: "Canceled in Slack. Nothing changed.",
  expired: "This Slack setup link expired or was already used. Try adding the channel again.",
  forbidden: "You don't have permission to add Slack channels in this organization.",
  failed: "Slack couldn't add the channel. Try again in a moment.",
  off: "Slack alerts aren't enabled on this server.",
};
