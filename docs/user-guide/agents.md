---
title: "Connecting an agent"
summary: "Connect Claude Code, Codex, Antigravity, Grok Build, or another MCP client to Tidegate so an agent can inspect spend and manage your budgets."
order: 13
---

# Connecting an agent

Tidegate exposes an MCP server so coding agents can inspect your budgets and spend, and (if you're
an admin) configure apps, meters, prices, budgets, and API keys on your behalf. The agent acts
under your identity in the organization you select during sign-in, with the same permissions as
your role there.

MCP server URL:

```
https://tidegate.attune.inc/mcp
```

## Setup

:::tabs

### Claude Code

Add the server:

```sh
claude mcp add --transport http tidegate https://tidegate.attune.inc/mcp
```

Then run `/mcp` in Claude Code, select `tidegate`, and sign in.

### Codex

Tidegate requires MCP protocol version `2026-07-28`. Until Codex enables it by default, add this
to `~/.codex/config.toml` first:

```toml
[features]
mcp_2026_07_28 = true
```

Then add the server:

```sh
codex mcp add tidegate --url https://tidegate.attune.inc/mcp
```

Codex detects OAuth automatically and opens your browser to sign in. To sign in again later, run
`codex mcp login tidegate`.

### Antigravity

Add the server:

```sh
agy mcp add tidegate https://tidegate.attune.inc/mcp
```

Then run `/mcp` in Antigravity CLI, select `tidegate`, and choose **Authenticate**.

### Grok Build

Add the server:

```sh
grok mcp add --transport http tidegate https://tidegate.attune.inc/mcp
```

Then run `/mcps` in Grok Build, select `tidegate`, and press `i` to authenticate.

:::

When you sign in, your browser opens Tidegate, prompts you to sign in if needed, and asks you to
approve the agent. Pick the organization the agent should access and confirm. Only approve
connections you just initiated; the consent page shows the client's name and redirect URL so you
can verify it.

## Other agents

Any MCP client can connect if it supports:

- Streamable HTTP transport at the URL above
- MCP protocol version `2026-07-28` (older protocol versions are rejected)
- OAuth sign-in (the client discovers the authorization server automatically from the server's
  `401` challenge)

Add the URL as a remote MCP server in your client's settings and sign in when prompted. If the
client reports `temporarily_unavailable`, too many new agents were connecting at once. Wait a few
seconds and try again.

## What an agent can do

Agents have tools for nearly everything you can do in the web app: list and define apps, meters,
prices, and budgets; rename budgets; update limits and [alerts](alerts.md); list environments;
list, create, and revoke API keys; query spend broken down by app, environment, vendor, meter, or
label over any date range; and read audit history. Agents cannot reserve or settle spend; that's
reserved for services using API keys. If you're a member, your agent has read-only access.
Connecting Slack channels for alerts remains web-only.

Any change made by an agent is attributed to you in [History](history.md). When an agent creates
an API key, the secret is returned to the agent once just like in the web app, so instruct the agent
to place it straight into your service's secret store.

Agents can also read this guide directly to understand Tidegate's rules before making changes.

## Seeing and disconnecting your agents

Go to **Settings > Your account** to view active connections under **Connected agents**, showing
each agent's name, organization, connection date, and expiration time. Active agents automatically
refresh their authorization as they work (each refresh extends access by 30 days), so agents in
regular use stay connected.

To revoke access, open the menu at the end of an agent's row and click **Disconnect**. Access ends
immediately; the agent's next request fails as if it had never signed in. Disconnecting doesn't
revert past changes: any [API key](keys.md) the agent created continues working until you revoke
it on the Keys page. This list is private to you; even organization admins can't view or disconnect
someone else's agents except by removing that person from the organization.

### Reconnecting an agent

You can reconnect a disconnected or expired agent at any time by signing in again from the agent.
Tidegate may have deleted the agent's registration, usually after at least a day without access, or
sooner if very many agents have registered. If the agent still uses the old one, your browser shows
**This agent isn't registered with Tidegate. Start signing it in again from the agent.** Go back to
the agent, clear its saved sign-in or remove the server, and set it up again as described in
[Setup](#setup). It then registers again, and you approve it as you did the first time.

You can have up to 100 connections in each organization. Connecting another one disconnects the
one that has gone unused the longest.

If you leave or are removed from an organization, any agents connected to it are disconnected
automatically. Role changes apply immediately on the agent's next tool call. Agents left idle for
30 days expire automatically. If you disconnect from the client side instead (for example, clearing
authentication via `/mcp` in Claude Code), the client forgets its local tokens, but the entry
remains on Tidegate until it expires. Disconnect it in Tidegate too if you want the server tokens
revoked right away.
