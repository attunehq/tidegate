// What the person may do in the organization the pages show, which every control is shown by.

import { useQuery } from "@tanstack/react-query";
import type { Capability } from "../../src/model.ts";
import { run } from "./api.ts";
import { client } from "./client.ts";
import { allows } from "./allows.ts";
import { queryKeys, useTenant } from "./tenant.ts";

/**
 * Whether the person may do `capability` in the organization the pages show, as the API reports
 * it (`GET …/access`), not as the name of their role implies, so a control shows for whoever may
 * use it: an admin, a member, or a caller the server lets act there some other way. False until
 * the answer arrives, so a control appears once it would work, never vanishes after; and false for
 * every capability that changes something in an organization shown read-only (`Tenant`'s
 * `readOnly`), whose server refuses the change, so no control offers one.
 */
export function useCan(capability: Capability): boolean {
  const tenant = useTenant();
  const access = useQuery({
    queryKey: queryKeys.access(tenant.id),
    queryFn: () => run(client.tenant.access({ params: { tenant: tenant.id } })),
  });
  return allows(access.data?.capabilities, tenant, capability);
}
