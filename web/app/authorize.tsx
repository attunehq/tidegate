import { useMutation, useQuery } from "@tanstack/react-query";
import { useState } from "react";
import type { AuthorizationRequest } from "../../src/api.ts";
import { extensions } from "#extensions";
import type { Extensions } from "../lib/extensions.ts";
import { ErrorMessage, Loading } from "../components/page.tsx";
import { Button } from "../components/ui/button.tsx";
import { run } from "../lib/api.ts";
import { client } from "../lib/client.ts";
import { type Tenant, useSigned } from "../lib/tenant.ts";
import { Frame, SignOutButton } from "./layout.tsx";

/** The agent's request, as it sent it here, for the server to check. */
function requestOf(search: URLSearchParams): AuthorizationRequest {
  const optional = (name: string) => search.get(name) ?? undefined;
  return {
    clientId: search.get("client_id") ?? "",
    redirectUri: optional("redirect_uri"),
    responseType: optional("response_type"),
    codeChallenge: optional("code_challenge"),
    codeChallengeMethod: optional("code_challenge_method"),
    state: optional("state"),
    resource: optional("resource"),
  };
}

/**
 * Where an agent sends its person to let it in (`/oauth/authorize`, `crates/server/src/oauth.rs`): the server
 * checks the agent's request, and the person lets it act in their organization, as them, or turns
 * it away. Either way the page sends them back to the agent, which the request names. A build
 * that holds more organizations may let them choose which (`lib/extensions.ts`).
 */
export default function AuthorizePage() {
  const { account, tenant } = useSigned();
  const [request] = useState(() => requestOf(new URLSearchParams(globalThis.location.search)));
  const check = useQuery({
    queryKey: ["authorization", request],
    queryFn: () => run(client.account.checkAuthorization({ payload: request })),
    staleTime: Infinity,
  });
  const [organization, setOrganization] = useState<Tenant | undefined>(tenant);
  const decide = useMutation({
    mutationFn: (allow: boolean) =>
      run(
        client.account.decideAuthorization({
          payload: {
            request,
            decision:
              allow && organization !== undefined
                ? { _tag: "Allow", organization: organization.id }
                : { _tag: "Deny" },
          },
        }),
      ),
    onSuccess: (decided) => {
      if (decided._tag === "Redirect") globalThis.location.assign(decided.to);
    },
  });

  if (check.isPending) {
    return (
      <Frame>
        <Loading />
      </Frame>
    );
  }
  if (check.isError) {
    return (
      <Frame>
        <ErrorMessage error={check.error} />
      </Frame>
    );
  }
  if (check.data._tag === "Invalid") {
    return (
      <Frame>
        <h1 className="font-display text-2xl font-semibold tracking-[-0.03em]">
          Unable to connect agent
        </h1>
        <p className="mt-2 text-soft">{check.data.message}</p>
      </Frame>
    );
  }
  if (check.data._tag === "Redirect") {
    // Anyone may register an agent, so the page never sends a person to one's address without
    // their asking: that would make Tidegate a link to anywhere.
    const back = new URL(check.data.to);
    return (
      <Frame>
        <h1 className="font-display text-2xl font-semibold tracking-[-0.03em]">
          Unable to connect agent
        </h1>
        <p className="mt-2 text-soft">
          The authorization request was rejected (
          {back.searchParams.get("error_description") ?? back.searchParams.get("error")}). Return to
          the agent to try again.
        </p>
        <Button className="mt-5" onClick={() => globalThis.location.assign(back.href)}>
          Back to {hostOf(back.href)}
        </Button>
      </Frame>
    );
  }
  const { client: agent, redirectUri } = check.data;
  const refused = decide.data?._tag === "Invalid" ? decide.data.message : undefined;
  const sent = decide.isSuccess && refused === undefined;
  return (
    <Frame>
      <h1 className="font-display text-2xl font-semibold tracking-[-0.03em]">
        Connect {agent.name} to Tidegate?
      </h1>
      <p className="mt-2 text-soft">
        This agent will act as you ({account.person.email}) with your permissions in this
        organization until you disconnect it. Afterward, you'll be redirected to{" "}
        <span className="font-medium text-ink">{hostOf(redirectUri)}</span>.
      </p>
      <p className="mt-2 text-soft">
        The agent provided its own name — only allow access if you just initiated this connection.
      </p>
      {tenant === undefined ? (
        <p className="mt-5">You don't belong to an organization yet.</p>
      ) : (
        <div className="mt-5">
          <AgentOrganization onChange={setOrganization} value={organization ?? tenant} />
        </div>
      )}
      {decide.error === null ? null : (
        <div className="mt-4">
          <ErrorMessage error={decide.error} />
        </div>
      )}
      {refused === undefined ? null : <p className="mt-4 text-limit">{refused}</p>}
      <div className="mt-6 flex flex-wrap items-center gap-2">
        <Button
          disabled={decide.isPending || sent || organization === undefined}
          onClick={() => decide.mutate(true)}
          variant="primary"
        >
          Allow
        </Button>
        <Button disabled={decide.isPending || sent} onClick={() => decide.mutate(false)}>
          Deny
        </Button>
        <span className="ml-auto">
          <SignOutButton />
        </span>
      </div>
    </Frame>
  );
}

/**
 * The build's way to show, or choose, the organization the agent acts in, read through what every
 * build provides (`lib/extensions.ts`), so the page passes it all of it.
 */
const { AgentOrganization }: Extensions = extensions;

/** Where the agent's address points, as a person reads it: its host, or its own scheme. */
function hostOf(uri: string): string {
  try {
    const url = new URL(uri);
    return url.host === "" ? `${url.protocol}…` : url.host;
  } catch {
    return uri;
  }
}
