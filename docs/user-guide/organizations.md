---
title: "Signing up and organizations"
summary: "Signing in with Google or GitHub, creating an organization, inviting teammates, accepting invitations, and closing an organization or deleting your account."
order: 15
---

# Signing up and organizations

Anyone with a Gmail address, a Google Workspace account, or a GitHub account can sign up at
[tidegate.attune.inc/sign-up](https://tidegate.attune.inc/sign-up). Signing up creates your
Tidegate account without an organization. From there, you can
[create an organization](#creating-an-organization) or
[accept an invitation](#accepting-an-invitation) to an existing one. An admin who invites you by
email address usually has Tidegate email you from noreply@tidegate.attune.inc. Tidegate has no email
for a GitHub account, so an admin who invites your GitHub username lets you know themselves.

## Signing in with Google

Click **Sign up with Google** on the sign-up page, or **Continue with Google** on the sign-in page.
Either one creates your account the first time and signs you in after that, and each page links to
the other. Tidegate accepts two types of Google accounts:

- A Gmail address ending in `@gmail.com`
- A Google Workspace account managed by your company

Tidegate rejects personal Google accounts registered with a non-Gmail domain, such as a
personal Google account someone created using a work address at a company that doesn't use Google
Workspace. Google only verifies those addresses once when the account is created, so it can't
confirm you still control the address, and Tidegate relies on verified addresses for organization
invitations. Signing in with one displays a "Not signed in" page with the message: "Google can't
vouch for this account's address, so Tidegate can't use it. Use your work Google account, or a
Gmail address." Trying to link such an account shows the same error, leaving you signed in with
nothing linked.

A self-hosted Tidegate shows a page titled "Google can't confirm your email" instead, and lets
someone who is already signed in link such an account.

An account created via Google takes your Google email address as its email, and updates its
display name from your most recent sign-in.

If the email address you sign in with already belongs to another Tidegate account (for instance,
when a company reassigns a former employee's email address), Tidegate shows an "Email already in
use" page: "_your address_ is already associated with another sign-in account. Sign in with your
existing account instead." Attempting to link a Google account with a conflicting address ends on
the same page. If the other account isn't yours, email
[support@tidegate.attune.inc](mailto:support@tidegate.attune.inc).

## Signing up with GitHub

Click **Sign up with GitHub** on the sign-up page, or **Continue with GitHub** on the sign-in page.
GitHub asks you to authorize Tidegate, which only reads your GitHub ID, username, and display name. On your first sign-in, Tidegate creates a
new account tied to your GitHub identity rather than to any email address on your GitHub profile.
Its internal email is set to GitHub's private noreply address (`@users.noreply.github.com`), and
the People page displays your GitHub username instead.

With a GitHub account, you can create organizations and accept invitations sent to your GitHub
username: ask an admin to invite you by username, then sign in with GitHub and accept. You can't
accept an email-based invitation while signed in with GitHub because GitHub doesn't vouch for
account email addresses; when signed in with GitHub, you only see invitations sent to your
username. To accept an invitation sent to an email address, you must sign in with the matching
Google account:

- **If you haven't signed in to Tidegate yet:** Sign in with that Google account and accept the
  invitation. Afterward, you can [link your GitHub account](#linking-another-sign-in) if you also
  want to sign in with GitHub.
- **If you signed up with GitHub and already belong to an organization:** Link that Google account
  first from **Settings > Your account** ([Linking another sign-in](#linking-another-sign-in)).
  Then [sign out](#switching-accounts), sign in with Google, and accept. Both sign-in methods will
  continue to open the same Tidegate account.
- **If you signed up with GitHub and don't belong to any organization yet:** Use the **Link
  Google** button on the welcome page, then click **Sign in with Google** and accept. If your
  GitHub sign-in is more than 10 minutes old, you'll see **Sign in again** instead; click it to
  refresh your GitHub session, then click **Link Google**.

If you signed up with GitHub, always link your Google account _before_ signing in with it. Signing
in directly with an unlinked Google account creates a separate Tidegate account, after which that
Google account can no longer be linked to your original one.

## Linking another sign-in

A Tidegate account can be accessed using any Google or GitHub account linked to it. Signing in
with an account that isn't linked opens a different Tidegate account (or creates a new one) with its
own organizations.

To add another sign-in method, go to **Settings > Your account** and click **Link Google** or
**Link GitHub**. Once linked, either method signs you into the same Tidegate account and all of
its organizations. (Settings becomes available once you belong to an organization; before that,
users who signed in with GitHub see a **Link Google** option directly on the landing page.)

Linking requires a sign-in from the last 10 minutes. If your session is older, Tidegate tells you:
"Sign in again first: linking an account needs a sign-in from the last ten minutes." Click **Sign
in again**, authenticate with your existing method, and retry linking. If you originally signed up
with GitHub, make sure to click **Continue with GitHub** rather than Google. Signing in with an
unlinked Google account will log you into a separate Tidegate account.

- Linking does not change your Tidegate account's primary email. Linking a Google account lets you
  accept invitations to that Google address once you sign in with it.
- Any linked Google account must be a Gmail or Google Workspace account whose address isn't
  already used by another Tidegate account.
- A Google or GitHub account that is already associated with another Tidegate account can't be
  linked to yours.
- Once a Google or GitHub account is linked, the button changes to **Link another Google account**
  or **Link another GitHub account**. Linking a new one replaces the previous one.

If linking fails, Tidegate explains why and leaves your existing sign-in methods unchanged.

## Switching accounts

To switch sign-in methods or use a different Google or GitHub account, sign out first: open your
account menu at the bottom of the sidebar (or tap your initial in the top-right corner on mobile)
and click **Sign out**. Then click **Continue with Google** or **Continue with GitHub**. Google
lets you pick which account to use; GitHub uses whichever account is currently signed in at
github.com, so switch accounts there first if needed.

## Creating an organization

If you're signed in and don't belong to any organization yet, you'll see **Create an
organization** below any pending invitations. To create another organization later, open your
account menu at the bottom of the sidebar and select **Create an organization** beneath your
organization list.

- **Organization name**: the display name members see. Names don't need to be unique; every
  organization gets its own unique ID.
- Check "I agree to the [Terms of Service](https://tidegate.attune.inc/terms) and
  [Privacy Policy](https://tidegate.attune.inc/privacy) on behalf of this organization." You are
  accepting these terms on behalf of the organization, not just individually.

Click **Create**. You start as the organization's admin on the Free plan and land on the Budgets
page. See [Plans and billing](plans.md) for what each plan includes, and
[Getting started](getting-started.md) for what to set up next.

## Inviting people

Admins can invite teammates from **Settings > People**. Click **Invite person**, enter their
**Email or GitHub username**, pick a **Role** (**Member** or **Admin**; see
[People and roles](people.md)), and click **Invite**.

For an email address, **Send email invitation** starts checked. Tidegate then emails the person from
noreply@tidegate.attune.inc with who invited them, to which organization, and with which role, and
tells them to accept by signing in at `tidegate.attune.inc` with the Google account for that
address. The email has no sign-in link or code, because accepting is signing in, so someone it's
forwarded to can't accept in their place. Uncheck it to let them know yourself. For a GitHub
username there's no email to send, so let them know to sign in with GitHub.

Tidegate sends at most three invitation emails a day to one address, across all organizations, and
at most 50 a day for each admin, across every organization they're an admin of. Past either limit,
the invitation is still created, and the dialog asks you to let them know directly.

When you invite a GitHub username, Tidegate looks up that account on GitHub and binds the
invitation to it. If you see "GitHub has no person's account named …", the username either doesn't
exist or belongs to a GitHub organization rather than a personal account. If the person renames
their GitHub account before accepting, the invitation won't reach them; invite them again under the
new username.

Pending invitations appear under **Invited** below the member list, showing the email address (or
`@ada on GitHub`), assigned role, who sent the invitation, and when. No display name is shown
until the person accepts. Everyone in the organization can view pending invitations, and admins
can click **Revoke** on any row to cancel one.

### Which addresses can accept

Accepting an email invitation requires signing in with a supported Google account (Gmail or Google
Workspace) for that exact address. If you invite a non-Gmail address and nobody in your
organization currently has an active Google Workspace session on that domain (sessions last up to
30 days or until sign-out), Tidegate displays a warning: "No sign-in Tidegate offers today can
accept an invitation to this address's domain: ask them for a Gmail or Google Workspace address."
If the address actually is a Google Workspace account, the invitation will still work. If their
email is hosted elsewhere (such as Microsoft 365), they won't be able to accept. Ask them for a
Gmail or Google Workspace address and invite that instead.

Invitations to a GitHub username can always be accepted by signing in with that GitHub account.
You can't type a `@users.noreply.github.com` address as an email invitation; invite GitHub users
by their username instead (as shown on the People page).

### How long an invitation lasts

- Invitations don't expire. They stay pending until accepted, declined, revoked, or deleted when
  the organization is [closed](#closing).
- An invitation remains active only while the admin who sent it is still an admin. If that person
  leaves, is removed, or is demoted to a member, their pending invitations disappear from the list
  and can't be accepted, and the next invitation anyone sends in the organization deletes them.
  Re-invite the person yourself to send a fresh invitation.
- Re-inviting an already invited address or username updates the role, sets you as the inviter,
  and resets the timestamp. For an address, it sends the invitation email again unless you uncheck
  **Send email invitation**. Inviting someone who is already in the organization fails with:
  "They're already a member of this organization."
- An organization can have up to 200 pending invitations at a time. Revoke unused ones or wait for
  people to respond before inviting more.

Every sent, revoked, declined, and accepted invitation is logged in [History](history.md).

## Accepting an invitation

Sign in with the Google account for the invited email address, or with GitHub if you were invited
by username. Pending invitations appear at the top of the page, showing the organization name,
role, and inviter (for example, "Acme invited you as a member (invited by ana@acme.com)."). Because
organization names aren't unique, double-check who sent the invitation. If the inviting admin
signed up with GitHub, their inviter address will appear as their `@users.noreply.github.com`
address containing their GitHub username; confirm it with them if you aren't sure.

- **Accept** adds you to the organization with that role and opens it.
- **Decline** removes the invitation and records in the organization's history that you declined
  (by your email).

Viewing and responding to invitations requires a sign-in from the last 10 minutes. If your session
is older, the page lets you know an invitation is waiting and prompts you to **Sign in again**
before showing or acting on it.

### Don't see your invitation?

- No email? Check your spam folder for one from noreply@tidegate.attune.inc. You don't need the
  email, though: sign in, and the invitation is there. The admin may also have chosen to tell you
  themselves.
- Make sure you signed in with the same provider used for the invitation: Google for an email
  address, GitHub for a GitHub username. Signing in with GitHub only shows invitations sent to
  your GitHub username.
- Confirm you're signed in to the exact Google email address or GitHub username that was invited.
  If not, [switch accounts](#switching-accounts).
- If both match, ask an admin to check the **Invited** list on the People page and resend the
  invitation if it's missing. Invitations disappear if they are revoked, if the organization closes,
  or if the admin who sent them is no longer an admin.

## More than one organization

A single Tidegate account can belong to as many organizations as you create or join. Switch
between them from your account menu at the bottom of the sidebar; your browser remembers which one
you viewed last. Your role is independent in each organization.

To leave an organization, open the menu at the end of your row on the People page and choose to
leave. An organization's last remaining admin can't leave; promote someone else to admin first.

## Closing

To close an organization, an admin must email Attune at
[support@tidegate.attune.inc](mailto:support@tidegate.attune.inc). Attune replies to the email
address on file for that admin and closes the organization once confirmed. If you signed up with
GitHub and don't have a deliverable email on your Tidegate account, mention that in your message
and Attune will verify with you another way.

Closing takes effect immediately:

- All API keys stop working right away.
- All configuration and membership changes are blocked, including inviting, joining, or leaving.
  Any attempted change returns an error with the scheduled deletion date (30 days after closing),
  which is also logged in the organization's history.
- All pending invitations are deleted.
- If the organization is on a paid plan, the subscription ends immediately with no refund for the
  remainder of the billing period ([Paying, invoices, and cancelling](plans.md#paying-invoices-and-cancelling)).

For 30 days after closing, members can still sign in with read-only access to view and copy spend
data and history, and an admin can request a full export from Attune. If you change your mind
before the deletion date, email Attune to reopen the organization (previously deleted invitations
won't be restored). Once the 30 days pass, all access is cut off and all organization data is
permanently deleted.

## Deleting your account

To delete your Tidegate account, email Attune at
[support@tidegate.attune.inc](mailto:support@tidegate.attune.inc). Attune replies to your account's
email address and deletes the account once you confirm. If you signed up with GitHub and don't
have a deliverable email on file, let Attune know so we can confirm another way.

Before deleting your account, leave all organizations you belong to (or have an admin remove you).
If you're the last admin of an organization, either promote someone else first or ask Attune to
close it. Because you can't leave an already closed organization, Attune will delete your account
once that organization's 30-day deletion window finishes.

Deleting your account signs you out everywhere and unlinks all Google and GitHub accounts.
Organization histories retain their entries, but your name and email are scrubbed so they no
longer identify you. Account deletion can't be undone.
