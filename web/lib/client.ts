// The one client every page calls the API through, at the origin the app was loaded from. It
// reads the session's token on each call (`lib/session.ts`), so it holds nothing that signing in
// or out changes. It is apart from `lib/api.ts` because it needs a browser to build, and that
// module's tests run without one.

import { makeClient } from "./api.ts";
import { sessionToken } from "./session.ts";

export const client = makeClient(globalThis.location.origin, sessionToken);
