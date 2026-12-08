// `useCan`'s rule (`lib/access.ts`), apart from the API it asks, so it is tested on its own.

import type { Capability } from "../../src/model.ts";
import type { Tenant } from "./tenant.ts";

/** The capabilities that only read, which an organization shown read-only still answers. */
const READS: ReadonlySet<Capability> = new Set(["read", "audit"]);

/**
 * Whether `capabilities`, the API's answer (undefined until it arrives), let the person use
 * `capability` in `tenant`: none until the answer arrives, and none that changes something in an
 * organization shown read-only.
 */
export function allows(
  capabilities: readonly Capability[] | undefined,
  tenant: Pick<Tenant, "readOnly">,
  capability: Capability,
): boolean {
  if (tenant.readOnly === true && !READS.has(capability)) return false;
  return capabilities?.includes(capability) ?? false;
}
