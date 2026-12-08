import type { Actor, ApiKey, BudgetState, HistoryEntry, KeyId, Member } from "../../src/model.ts";

// How the History page names who made each change, and the budgets the changes were to.

/**
 * Who made each change: a person by their name or email, from the organization's people and the
 * history's own record of them, and a key by its name, from the keys and the history's record of
 * them. A person the history recorded with a label, such as someone the deployment let act who
 * isn't a member, shows as it, and so does the deployment acting itself, such as a scheduled job,
 * which is never looked up among the members. Someone no page has named shows as their id, and a
 * key, as its id.
 */
export function actorNames(
  entries: readonly HistoryEntry[],
  members: readonly Member[],
  keys: readonly ApiKey[],
): (actor: Actor) => string {
  const people = new Map<string, string>();
  const keyNames = new Map<KeyId, string>();
  for (const { change } of entries) {
    if (change._tag === "KeyCreated" || change._tag === "KeyRevoked")
      keyNames.set(change.key.id, change.key.name);
    if (change._tag === "MemberAdded" || change._tag === "MemberRemoved")
      people.set(change.member.person, change.member.email);
    if (change._tag === "MemberRoleChanged") people.set(change.person, change.email);
  }
  for (const member of members) people.set(member.person, member.name ?? member.email);
  for (const key of keys) keyNames.set(key.id, key.name);
  return (actor) => {
    switch (actor._tag) {
      case "Person":
        return actor.label ?? people.get(actor.user) ?? actor.user;
      case "Key":
        return `The key ${keyNames.get(actor.key) ?? actor.key}`;
      case "Deployment":
        return actor.label;
    }
  };
}

/**
 * A budget's name by its id, for the changes that carry only its id: its name now, from the
 * budgets, or, for one since removed, the newest name the history's own entries give it, as it
 * was defined, renamed, or removed. One no entry names shows as its id.
 */
export function budgetNames(
  entries: readonly HistoryEntry[],
  budgets: readonly BudgetState[],
): (budget: string) => string {
  const names = new Map<string, string>();
  // Newest first, so the first name found for a budget is its newest.
  for (const { change } of entries) {
    const named =
      change._tag === "BudgetRenamed"
        ? ([change.budget, change.after] as const)
        : change._tag === "BudgetDefined" || change._tag === "BudgetRemoved"
          ? ([change.budget.id, change.budget.name] as const)
          : undefined;
    if (named !== undefined && !names.has(named[0])) names.set(named[0], named[1]);
  }
  for (const { definition } of budgets) names.set(definition.id, definition.name);
  return (budget) => names.get(budget) ?? budget;
}
