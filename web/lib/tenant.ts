import { createContext, use } from "react";
import type { Account, TenantId } from "../../src/model.ts";

/**
 * The organization the pages show. A Tidegate holds one, so it is the person's, if they are in
 * it; a build that offers more (`lib/extensions.ts`) shows the one the person chose. What they may
 * do in it is the API's to say (`lib/access.ts`), not their role's name.
 */
export interface Tenant {
  readonly id: TenantId;
  readonly name: string;
  /**
   * Whether the person may only read it, though what they may do says more: as a build that lets
   * some people look into organizations they aren't in, without changing them, says
   * (`lib/extensions.ts`). Left out, they may do all that it says. A person's own organization
   * never is.
   */
  readonly readOnly?: boolean;
}

/** The signed-in person, and the organization the pages show, which the layout provides. */
export interface Signed {
  readonly account: Account;
  /** None when the person isn't in it: as when they were removed. */
  readonly tenant: Tenant | undefined;
}

export const SignedContext = createContext<Signed | null>(null);

/** The signed-in person and their organization. */
export function useSigned(): Signed {
  const signed = use(SignedContext);
  if (signed === null) throw new Error("The pages render only for a signed-in person");
  return signed;
}

/**
 * The organization the pages show. The organization's pages render only for a person in it
 * (`app/layout.tsx`), so there always is one.
 */
export function useTenant(): Tenant {
  const { tenant } = useSigned();
  if (tenant === undefined)
    throw new Error("The pages render only for a person in an organization");
  return tenant;
}

/**
 * The query parameter a link names its organization by, as mail's and Slack's do (the server's
 * `rules::alerts` and `slack`). The layout takes it out of the address once it has read it, and
 * hands it to the build's organization (`lib/extensions.ts`), which may open it.
 */
export const LINKED_KEY = "organization";

/**
 * The organization a person is in, as the app shows it, or null: the community build's. The
 * account lists the person's memberships, of which a Tidegate that holds one organization has
 * one at most.
 */
export function membership(account: Account): Tenant | null {
  const [organization] = account.organizations;
  return organization === undefined ? null : { id: organization.id, name: organization.name };
}

/** The query keys of a tenant's reads, so a change can refresh what it touched. */
export const queryKeys = {
  /** The signed-in person's account: their organization, and their role in it. */
  account: ["account"] as const,
  /** The agents the person connected. */
  agents: ["account", "agents"] as const,
  /** What the person may do in the organization, which every control is shown by. */
  access: (tenant: TenantId) => ["tenant", tenant, "access"] as const,
  apps: (tenant: TenantId) => ["tenant", tenant, "apps"] as const,
  environments: (tenant: TenantId) => ["tenant", tenant, "environments"] as const,
  meters: (tenant: TenantId) => ["tenant", tenant, "meters"] as const,
  prices: (tenant: TenantId) => ["tenant", tenant, "prices"] as const,
  budgets: (tenant: TenantId) => ["tenant", tenant, "budgets"] as const,
  keys: (tenant: TenantId) => ["tenant", tenant, "keys"] as const,
  /** The GitHub installations connected to the organization. */
  github: (tenant: TenantId) => ["tenant", tenant, "github"] as const,
  members: (tenant: TenantId) => ["tenant", tenant, "members"] as const,
  spend: (tenant: TenantId) => ["tenant", tenant, "spend"] as const,
  history: (tenant: TenantId) => ["tenant", tenant, "history"] as const,
  /** The organization's alert address, and whether it is confirmed. */
  alertAddress: (tenant: TenantId) => ["tenant", tenant, "alertAddress"] as const,
  /** The person's own budget alerts there. */
  alertPreference: (tenant: TenantId) => ["tenant", tenant, "alertPreference"] as const,
  /** The Slack channels its alerts are posted to. */
  slackChannels: (tenant: TenantId) => ["tenant", tenant, "slackChannels"] as const,
};
