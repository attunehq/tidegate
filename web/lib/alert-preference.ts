import type { AlertPreference, PersonRole } from "../../src/model.ts";

// A person's own budget alerts, on Your account (`app/account.tsx`): whether they get them, and
// why, as the server decides it (`wants_alerts` in `crates/domain/src/rules/alerts.rs`).

/** What decides a person's alerts besides their own setting. */
export interface AlertDefaults {
  /** Their role in the organization. */
  readonly role: PersonRole;
  /** The organization's name. */
  readonly organization: string;
  /** The organization's alert address, if it has a confirmed one. */
  readonly confirmedAddress: string | null;
}

/** Whether a person's role has alerts on when they haven't chosen: admins, unless the organization has a confirmed alert address. */
export function onByDefault({ role, confirmedAddress }: AlertDefaults): boolean {
  return role === "admin" && confirmedAddress === null;
}

/**
 * Whether the person's alerts are on, and why, in a line for the page. Where this Tidegate sends
 * no mail the page doesn't show it: their setting still stands, for when it does.
 */
export function preferenceWords(
  { setting }: Pick<AlertPreference, "setting">,
  defaults: AlertDefaults,
): { readonly on: boolean; readonly why: string } {
  const byDefault = onByDefault(defaults);
  const on = setting ?? byDefault;
  if (setting !== null) {
    return { on, why: on ? "On (your preference)" : "Off (your preference)" };
  }
  if (defaults.role === "member") return { on, why: "Off (default for members)" };
  if (defaults.confirmedAddress === null) {
    return {
      on,
      why: "On (default for admins when no alert address is set)",
    };
  }
  return {
    on,
    why: `Off (alerts go to ${defaults.confirmedAddress} instead of admins by default)`,
  };
}
