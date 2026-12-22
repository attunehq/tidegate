import { useQuery, useQueryClient } from "@tanstack/react-query";
import { Result } from "effect";
import { extensions } from "#extensions";
import { useRef, useState } from "react";
import {
  type AddedMember,
  type Member,
  type MemberRequest,
  type PersonRole,
} from "../../src/model.ts";
import { Confirm } from "../components/confirm.tsx";
import { FormDialog } from "../components/form-dialog.tsx";
import {
  Card,
  Chip,
  Empty,
  ErrorMessage,
  Loading,
  PageHeader,
  td,
  th,
} from "../components/page.tsx";
import { Button } from "../components/ui/button.tsx";
import { Dialog, dialogDescription, DialogPopup, dialogTitle } from "../components/ui/dialog.tsx";
import { Field, Input } from "../components/ui/field.tsx";
import { Select } from "../components/ui/select.tsx";
import { type MenuAction, RowMenu } from "../components/ui/menu.tsx";
import { useCan } from "../lib/access.ts";
import type { People } from "../lib/extensions.ts";
import { run } from "../lib/api.ts";
import { client } from "../lib/client.ts";
import { useFormChange } from "../lib/change.ts";
import { cn } from "../lib/cn.ts";
import { useMailOn, useSignInProviders } from "../lib/features.ts";
import { text } from "../lib/form.ts";
import { addressee, memberRequest, shownAddress } from "../lib/people.ts";
import { queryKeys, useSigned, useTenant } from "../lib/tenant.ts";

/** What each role may do, as the pages and the dialogs say it. */
const ROLES: Record<PersonRole, string> = {
  admin: "Admins can manage apps, meters, prices, budgets, keys, and people.",
  member: "Members have read-only access.",
};

export default function PeoplePage() {
  const tenant = useTenant();
  const canManage = useCan("members");
  const canLeave = useCan("leave");
  const members = useQuery({
    queryKey: queryKeys.members(tenant.id),
    queryFn: () => run(client.tenant.members({ params: { tenant: tenant.id } })),
  });
  // The build's parts, if any (`lib/extensions.ts`), and otherwise the page's own. Typed as
  // `People`, since a build's module may leave out any of them.
  const people: People = extensions.people;
  const Add = people.AddPerson;
  const add = Add === undefined ? <AddPerson /> : <Add Default={AddPerson} />;
  const After = people.After;
  return (
    <>
      <PageHeader
        action={canManage ? add : undefined}
        title="People"
        help={
          <p>
            Members of {tenant.name} and their roles. {ROLES.admin} {ROLES.member} Connected agents
            inherit their user's role.
          </p>
        }
      />
      {members.isPending ? (
        <Loading />
      ) : members.isError ? (
        <ErrorMessage error={members.error} />
      ) : members.data.length === 0 ? (
        <Empty>No one is in this organization.</Empty>
      ) : (
        <Card className="overflow-x-auto">
          <table className="w-full border-collapse text-left">
            <thead>
              <tr>
                <th className={th}>Name</th>
                <th className={th}>Account</th>
                <th className={th}>Role</th>
                {canManage || canLeave ? (
                  <th className={th}>
                    <span className="sr-only">Actions</span>
                  </th>
                ) : null}
              </tr>
            </thead>
            <tbody>
              {members.data.map((member) => (
                <Row
                  actions={canManage || canLeave}
                  canLeave={canLeave}
                  canManage={canManage}
                  key={member.person}
                  member={member}
                />
              ))}
            </tbody>
          </table>
        </Card>
      )}
      {After === undefined ? null : <After />}
    </>
  );
}

/**
 * A member, with what the person may do to them: change their role or remove them, with the
 * members capability, and, on their own row, leave.
 */
function Row({
  member,
  actions,
  canManage,
  canLeave,
}: {
  readonly member: Member;
  /** Whether the table has a column of actions, for any row. */
  readonly actions: boolean;
  readonly canManage: boolean;
  readonly canLeave: boolean;
}) {
  const { account } = useSigned();
  const tenant = useTenant();
  const [action, setAction] = useState<"role" | "remove" | "leave" | null>(null);
  const close = () => setAction(null);
  const you = member.person === account.person.id;
  const menu: MenuAction[] = [];
  if (canManage) {
    menu.push({
      label: member.role === "admin" ? "Make member" : "Make admin",
      onSelect: () => setAction("role"),
    });
  }
  if (you && canLeave) {
    menu.push({
      label: `Leave ${tenant.name}`,
      onSelect: () => setAction("leave"),
      destructive: true,
    });
  } else if (!you && canManage) {
    menu.push({ label: "Remove", onSelect: () => setAction("remove"), destructive: true });
  }
  return (
    <tr>
      <td className={cn(td, "font-medium")}>
        {member.name ?? <span className="text-faint">Not signed in yet</span>}
        {you ? <span className="ml-2 font-normal text-soft">(you)</span> : null}
      </td>
      <td className={td}>{shownAddress(member.email)}</td>
      <td className={td}>
        <Chip>{member.role}</Chip>
      </td>
      {actions ? (
        <td className={cn(td, "w-px py-1.5 text-right")}>
          {menu.length === 0 ? null : (
            <RowMenu actions={menu} label={`Actions for ${shownAddress(member.email)}`} />
          )}
          {action === "role" ? <ChangeRole member={member} onClose={close} you={you} /> : null}
          {action === "remove" ? <RemovePerson member={member} onClose={close} /> : null}
          {action === "leave" ? <Leave member={member} onClose={close} /> : null}
        </td>
      ) : null}
    </tr>
  );
}

/**
 * What a change to the people touches: the list, and, if it is the person's own, their roles and
 * what they may do.
 */
const touches = (tenant: Parameters<typeof queryKeys.members>[0]) => [
  queryKeys.members(tenant),
  queryKeys.account,
  queryKeys.access(tenant),
];

function AddPerson() {
  const tenant = useTenant();
  const mailOn = useMailOn();
  const queries = useQueryClient();
  // Whether the admin asked for the person to be mailed, as the last request said.
  const asked = useRef(false);
  // An address Tidegate didn't mail though the admin asked, past the day's invitation mail.
  const [unmailed, setUnmailed] = useState<string | null>(null);
  const form = useFormChange({
    call: (request: MemberRequest) => {
      asked.current = mailOn === true && "email" in request && request.mail !== false;
      return client.tenant.addMember({ params: { tenant: tenant.id }, payload: request });
    },
    touches: touches(tenant.id),
    onSuccess: (added) => {
      // The list is still the one before the addition: someone in it already wasn't added, so
      // there was nothing to mail them.
      const listed = queries
        .getQueryData<readonly Member[]>(queryKeys.members(tenant.id))
        ?.some((member) => member.person === added.person);
      if (asked.current && !added.mailed && listed !== true) {
        setUnmailed(added.email);
      }
    },
  });
  return (
    <>
      <AddPersonForm form={form} mailOn={mailOn} />
      {unmailed === null ? null : <Unmailed email={unmailed} onDone={() => setUnmailed(null)} />}
    </>
  );
}

function AddPersonForm({
  form,
  mailOn,
}: {
  readonly form: ReturnType<typeof useFormChange<MemberRequest, AddedMember>>;
  readonly mailOn: boolean | undefined;
}) {
  const github = useSignInProviders().data?.providers.includes("github") === true;
  // What the admin has typed, which says whether there is an email to mail.
  const [typed, setTyped] = useState("");
  const byGitHub = github && "github" in addressee(typed) && typed.trim() !== "";
  return (
    <FormDialog
      {...form}
      description={
        github
          ? "Enter the Gmail or Google Workspace address, or the GitHub username, they'll sign in with."
          : mailOn === true
            ? "Enter the Gmail or Google Workspace address they'll sign in with."
            : "Enter the Gmail or Google Workspace address they'll sign in with. Tidegate won't email them, so let them know to sign in here."
      }
      onSubmit={(data) => {
        const named = github
          ? addressee(text(data, "who"))
          : { email: text(data, "who").toLowerCase() };
        form.submit(
          memberRequest(named, {
            role: text(data, "role"),
            ...(mailOn === true && "email" in named ? { mail: data.get("mail") === "on" } : {}),
          }),
        );
      }}
      submit="Add person"
      title="Add person"
      trigger="Add person"
    >
      <Field label={github ? "Email or GitHub username" : "Email"}>
        <Input
          autoComplete="off"
          name="who"
          onChange={(event) => setTyped(event.target.value)}
          placeholder={github ? "ada@example.com or @ada" : "ada@example.com"}
          required
          type={github ? "text" : "email"}
        />
      </Field>
      <Field description={`${ROLES.member} ${ROLES.admin}`} label="Role">
        <Select
          choices={[
            { value: "member", label: "Member" },
            { value: "admin", label: "Admin" },
          ]}
          defaultValue="member"
          name="role"
        />
      </Field>
      {byGitHub ? (
        <p className="text-[13px] text-soft">
          Tidegate doesn't have an email for GitHub accounts, so let them know to sign in at{" "}
          {globalThis.location.origin} with GitHub.
        </p>
      ) : mailOn === true ? (
        <label className="flex items-start gap-2 text-[13px]">
          <input
            className="mt-0.5 size-4 shrink-0 accent-accent"
            defaultChecked
            name="mail"
            type="checkbox"
          />
          <span>
            Send email invitation
            <span className="block text-soft">
              If unchecked, let them know to sign in at {globalThis.location.origin} with Google.
            </span>
          </span>
        </label>
      ) : null}
    </FormDialog>
  );
}

/** Says that Tidegate didn't mail a person just added, past the day's invitation mail. */
function Unmailed({ email, onDone }: { readonly email: string; readonly onDone: () => void }) {
  return (
    <Dialog.Root onOpenChange={(open) => (open ? undefined : onDone())} open>
      <DialogPopup>
        <Dialog.Title className={dialogTitle}>Let {email} know directly</Dialog.Title>
        <Dialog.Description className={dialogDescription}>
          They've been added, but Tidegate didn't send an email because the daily invitation limit
          was reached. Let them know to sign in at {globalThis.location.origin} with Google.
        </Dialog.Description>
        <div className="mt-5 flex justify-end">
          <Dialog.Close render={<Button variant="primary" />}>Done</Dialog.Close>
        </div>
      </DialogPopup>
    </Dialog.Root>
  );
}

function ChangeRole({
  member,
  you,
  onClose,
}: {
  readonly member: Member;
  readonly you: boolean;
  readonly onClose: () => void;
}) {
  const tenant = useTenant();
  const role: PersonRole = member.role === "admin" ? "member" : "admin";
  const form = useFormChange(
    {
      call: () =>
        client.tenant.setMemberRole({
          params: { tenant: tenant.id, person: member.person },
          payload: { role },
        }),
      touches: touches(tenant.id),
    },
    onClose,
  );
  const who = you ? "You" : shownAddress(member.email);
  return (
    <FormDialog
      {...form}
      description={`${ROLES[role]}${you && role === "member" ? " You won't be able to undo this yourself." : ""}`}
      onSubmit={() => form.submit(Result.succeed(undefined))}
      submit={role === "admin" ? "Make admin" : "Make member"}
      title={
        you
          ? `Change your role to ${role}?`
          : `Make ${who} ${role === "admin" ? "an admin" : "a member"}?`
      }
    >
      {null}
    </FormDialog>
  );
}

function RemovePerson({
  member,
  onClose,
}: {
  readonly member: Member;
  readonly onClose: () => void;
}) {
  const tenant = useTenant();
  const form = useFormChange(
    {
      call: () =>
        client.tenant.removeMember({ params: { tenant: tenant.id, person: member.person } }),
      touches: touches(tenant.id),
    },
    onClose,
  );
  return (
    <Confirm
      {...form}
      confirm="Remove"
      description={`They'll lose access to ${tenant.name} and any agents they connected will be disconnected. Past activity stays in History, and you can re-add them anytime.`}
      onConfirm={() => form.submit(Result.succeed(undefined))}
      title={`Remove ${shownAddress(member.email)} from ${tenant.name}?`}
    />
  );
}

/**
 * The person removing themselves. Once they have, their account is read again, and the pages say
 * they are in no organization; nothing of the one they left is read again, since they may no
 * longer read it.
 */
function Leave({ member, onClose }: { readonly member: Member; readonly onClose: () => void }) {
  const tenant = useTenant();
  const form = useFormChange(
    {
      call: () =>
        client.tenant.removeMember({ params: { tenant: tenant.id, person: member.person } }),
      touches: [queryKeys.account],
    },
    onClose,
  );
  return (
    <Confirm
      {...form}
      confirm="Leave"
      description={`You'll lose access to ${tenant.name} and any agents you connected will be disconnected. Past activity stays in History, and an admin can re-add you later.`}
      onConfirm={() => form.submit(Result.succeed(undefined))}
      title={`Leave ${tenant.name}?`}
    />
  );
}
