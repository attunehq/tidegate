---
title: "People and roles"
summary: "What admins and members can view or change in an organization, and how to manage your team."
order: 16
---

# People and roles

People join an organization by creating one (as an admin) or accepting an admin's invitation. See
[Signing up and organizations](organizations.md) for Google and GitHub sign-in rules, account
linking, and the full invitation flow. Permissions within an organization depend on your role:

| Capability                                                           | Members | Admins |
| -------------------------------------------------------------------- | ------- | ------ |
| View apps, meters, prices, budgets, spend, keys, people, and history | Yes     | Yes    |
| Define and remove apps, meters, and prices                           | No      | Yes    |
| Define, freeze, and archive budgets; change limits and alerts        | No      | Yes    |
| Add, update, and remove Slack alert channels                         | No      | Yes    |
| Create and revoke API keys                                           | No      | Yes    |
| Invite and remove people, and change their roles                     | No      | Yes    |

Nobody can view an API key's secret after creation, and user accounts cannot reserve or settle
spend; only services can, using [API keys](keys.md).

## The People page

**Settings > People** lists everyone in your organization along with their name, sign-in identity,
and role.

- **Sign-in identity:** stays set to the address the account was created with (linking another
  provider doesn't change it). Users who signed up with GitHub appear with their handle, such as
  `@ada on GitHub`.
- **Display name:** updates from the user's latest sign-in. If a provider returns no display name
  (such as a GitHub account with no name set), the previous name is kept; anyone who has never
  signed in with a name displays as "Not signed in yet".
- **Inviting teammates:** admins click **Invite person** and enter an email address or GitHub
  username ([Inviting people](organizations.md#inviting-people)). Pending invitations sit under
  **Invited** until accepted. Tidegate emails an invitation to an address unless the admin unchecks
  **Send email invitation**; beyond that one email, it emails an invitee nothing until they join,
  [budget alerts](alerts.md) included.

Use the menu at the end of a person's row to change their role or remove them:

- Every organization must have at least one admin, so the last remaining admin cannot be demoted,
  removed, or leave.
- Role changes take effect on the person's next action in both the web app and connected
  [agents](agents.md).
- Removing someone immediately revokes their access to the organization and disconnects any agents
  they connected to it, while preserving their past entries in [History](history.md). Re-inviting
  them lets them rejoin once they accept.
- Anyone except the last admin can leave the organization from their own row's menu.

Organization-wide [Slack channels](alerts.md#slack-channels) for [budget alerts](alerts.md) are
configured on **Settings > Alerts**. A channel can also get
[access changes](alerts.md#access-changes): a post each time someone joins, leaves, or changes
role, and each time an API key is created or revoked.

## Signing in with GitHub

Tidegate never matches GitHub accounts to existing Tidegate accounts by email. To sign in with
GitHub on an existing account, link it under **Settings > Your account** (**Link GitHub**); to
start fresh or accept a GitHub-username invitation, use **Continue with GitHub** on the sign-in
page. See [Signing up with GitHub](organizations.md#signing-up-with-github) and
[Linking another sign-in](organizations.md#linking-another-sign-in) for full details and rules.

## More than one organization

If you belong to multiple organizations, your role is independent in each. Switch between them (or
create a new one) using your account menu at the bottom of the sidebar; your browser remembers
your last active organization. Any connected [agent](agents.md) acts with your role in whichever
organization you chose when authorizing it.
