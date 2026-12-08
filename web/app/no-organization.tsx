import { SUPPORT_EMAIL, SUPPORT_URL } from "../../src/guide.ts";
import { useSigned } from "../lib/tenant.ts";

/** For someone the organization removed: they sign in, but see nothing. */
export default function NoOrganization() {
  const { account } = useSigned();
  return (
    <div className="mx-auto max-w-md py-10 text-center">
      <h1 className="font-display text-xl font-semibold tracking-[-0.02em]">
        You're not in an organization
      </h1>
      <p className="mt-2 text-soft">
        You're signed in as {account.person.email}, which isn't a member of this organization. Ask
        an admin to add you under Settings → People.
      </p>
      <p className="mt-2 text-soft">
        Not sure who to ask? Email {SUPPORT_EMAIL}, or ask in the{" "}
        <a href={SUPPORT_URL} rel="noreferrer" target="_blank">
          Tidegate community
        </a>
        .
      </p>
    </div>
  );
}
