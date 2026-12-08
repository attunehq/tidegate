// The community build's choices for the web app's extension points (`lib/extensions.ts`): no
// pages, Settings entries, sidebar links, or notices beyond the app's own; the page for someone not in the
// organization; the organization the person is in, which the menu adds nothing to and an agent
// acts in; the People page as it is; and the sign-in page's words.
// The app imports this module only as `#extensions`, so another build can put a module of its own
// in its place, and spread these into it.

import { AgentOrganization } from "./components/agent-organization.tsx";
import NoOrganization from "./app/no-organization.tsx";
import type { Extensions } from "./lib/extensions.ts";
import { signInWords } from "./lib/sign-in-words.ts";
import { membership } from "./lib/tenant.ts";
import type { Parents } from "./router.tsx";

/** No pages beyond the app's own. */
export const routes = (_parents: Parents) => ({ public: [], root: [], shell: [], settings: [] });

export const extensions = {
  useSettings: () => [],
  useSidebar: () => [],
  NoOrganization,
  Notices: () => null,
  useOrganization: membership,
  OrganizationMenu: () => null,
  AgentOrganization,
  people: {},
  useSignInWords: signInWords,
} satisfies Extensions;
