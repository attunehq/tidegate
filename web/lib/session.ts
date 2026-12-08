// The signed-in person's session: the token the sign-in callback keeps in the browser
// (`crates/server/src/sign_in.rs`), which every call to the API carries as its bearer token.

/** Where the callback keeps the token. The server names the same key (`SESSION_STORAGE_KEY`). */
const SESSION_KEY = "tidegate:session";

/** The session's token, or null before the person signs in, or where the browser keeps nothing. */
export function sessionToken(): string | null {
  try {
    return globalThis.localStorage.getItem(SESSION_KEY);
  } catch {
    return null;
  }
}

/**
 * Calls `onChange` when another tab signs in, signs out, or clears the browser's storage, so a
 * page drawn for one person never goes on calling as another. Returns what stops it.
 */
export function watchSession(onChange: () => void): () => void {
  const onStorage = (event: StorageEvent) => {
    if (event.key === SESSION_KEY || event.key === null) onChange();
  };
  globalThis.addEventListener("storage", onStorage);
  return () => globalThis.removeEventListener("storage", onStorage);
}

/** Forgets the session, so the next page load signs in again. */
export function forgetSession(): void {
  try {
    globalThis.localStorage.removeItem(SESSION_KEY);
  } catch {
    // Nothing was kept.
  }
}

/**
 * Sends the person to choose how to sign in (`app/sign-in.tsx`), and back here once they have:
 * the path, query, and fragment, so a mailed link to one budget (`/budgets#budget-…`) still opens
 * at it after signing in.
 */
export function signIn(): void {
  const { pathname, search, hash } = globalThis.location;
  const here = `${pathname}${search}${hash}`;
  globalThis.location.assign(`/sign-in?return_to=${encodeURIComponent(here)}`);
}
