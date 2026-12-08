import { type ReactNode, useId, useState } from "react";
import { GUIDE, guidePage } from "../../src/guide.ts";
import { cn } from "../lib/cn.ts";
import { useTenant } from "../lib/tenant.ts";
import { Button } from "./ui/button.tsx";
import { Dialog, dialogDescription, dialogTitle } from "./ui/dialog.tsx";
import { control, fieldLabel } from "./ui/field.tsx";

/**
 * The first step of setting something up: with an agent, which defines it through Tidegate's MCP
 * server, or by hand, in a form. Two choices, as cards, inside a dialog something else opens.
 */
export function SetupChoice({
  title,
  description,
  agent,
  manual,
  onAgent,
  onManual,
  cancel = "Cancel",
}: {
  /** The button that closes the dialog instead: "Not now", for a step that's optional. */
  readonly cancel?: string;
  readonly title: ReactNode;
  readonly description?: ReactNode;
  /** What the agent does, in a line. */
  readonly agent: string;
  /** What the form asks for, in a line. */
  readonly manual: string;
  readonly onAgent: () => void;
  readonly onManual: () => void;
}) {
  const card =
    "flex w-full cursor-pointer items-start gap-3.5 rounded-2xl border border-line bg-surface p-4 text-left transition-colors hover:border-ink/40 hover:bg-sunken focus-visible:outline-2 focus-visible:outline-accent";
  return (
    <>
      <Dialog.Title className={dialogTitle}>{title}</Dialog.Title>
      {description === undefined ? null : (
        <Dialog.Description className={dialogDescription}>{description}</Dialog.Description>
      )}
      <div className="mt-5 flex flex-col gap-3">
        <button
          aria-label="Set up with your agent"
          className={card}
          onClick={onAgent}
          type="button"
        >
          <span
            aria-hidden
            className="grid size-9 shrink-0 place-items-center rounded-xl bg-light text-[#0d1b1e]"
          >
            <svg
              fill="none"
              height="18"
              stroke="currentColor"
              strokeLinecap="round"
              strokeLinejoin="round"
              strokeWidth="1.6"
              viewBox="0 0 18 18"
              width="18"
            >
              <path d="M9 2.5v2M9 13.5v2M2.5 9h2M13.5 9h2M4.4 4.4l1.4 1.4M12.2 12.2l1.4 1.4M4.4 13.6l1.4-1.4M12.2 5.8l1.4-1.4" />
              <circle cx="9" cy="9" r="2" />
            </svg>
          </span>
          <span>
            <span className="flex items-center gap-2 font-medium">
              Set up with your agent
              <span className="rounded-full bg-panel px-2 py-px text-xs font-medium text-accent">
                Recommended
              </span>
            </span>
            <span className="mt-0.5 block text-[13px] text-soft">{agent}</span>
          </span>
        </button>
        <button aria-label="Set up manually" className={card} onClick={onManual} type="button">
          <span
            aria-hidden
            className="grid size-9 shrink-0 place-items-center rounded-xl bg-panel text-ink"
          >
            <svg
              fill="none"
              height="18"
              stroke="currentColor"
              strokeLinecap="round"
              strokeLinejoin="round"
              strokeWidth="1.6"
              viewBox="0 0 18 18"
              width="18"
            >
              <rect height="12" rx="2" width="12" x="3" y="3" />
              <path d="M6 7h6M6 10h4" />
            </svg>
          </span>
          <span>
            <span className="block font-medium">Set up manually</span>
            <span className="mt-0.5 block text-[13px] text-soft">{manual}</span>
          </span>
        </button>
      </div>
      <div className="mt-5 flex justify-end">
        <Dialog.Close render={<Button />}>{cancel}</Dialog.Close>
      </div>
    </>
  );
}

/** Copies `text`, and says so for a moment on the button that did. */
function useCopy(): [copied: boolean, copy: (text: string) => void] {
  const [copied, setCopied] = useState(false);
  return [
    copied,
    (text) => {
      navigator.clipboard.writeText(text).then(
        () => {
          setCopied(true);
          setTimeout(() => setCopied(false), 1500);
        },
        () => setCopied(false),
      );
    },
  ];
}

/**
 * How to have an agent set something up: connect it to Tidegate's MCP server, then hand it a
 * prompt built from what the person describes, which asks it to read the guide and what's
 * defined, and to propose before it changes anything.
 */
export function AgentSetup({
  title,
  task,
  placeholder,
  context,
  back,
}: {
  readonly title: ReactNode;
  /** What the agent is to do, as the prompt's verb phrase: "set up budgets". */
  readonly task: string;
  readonly placeholder: string;
  /** What the prompt says beyond the person's own words, such as the meter it's for. */
  readonly context?: string | undefined;
  readonly back: () => void;
}) {
  const tenant = useTenant();
  const described = useId();
  const [want, setWant] = useState("");
  const [copiedCommand, copyCommand] = useCopy();
  const [copiedPrompt, copyPrompt] = useCopy();
  const command = `claude mcp add --transport http tidegate ${globalThis.location.origin}/mcp`;
  const prompt = [
    `Use the Tidegate MCP server to ${task} in my organization, ${tenant.name}.`,
    ...(context === undefined ? [] : [context]),
    want.trim() === "" ? "Help me decide what I need." : `What I want: ${want.trim()}`,
    `Before changing anything, read the Tidegate guide (${GUIDE}; if you can't fetch it, ask me for the pages you need) and list what's already defined. Then propose exactly what you'll define, and wait for my go-ahead.`,
  ].join("\n\n");
  const step =
    "grid size-6 shrink-0 place-items-center rounded-full bg-panel text-xs font-semibold";
  return (
    <>
      <Dialog.Title className={dialogTitle}>{title}</Dialog.Title>
      <ol className="mt-5 flex flex-col gap-5">
        <li className="flex gap-3">
          <span aria-hidden className={step}>
            1
          </span>
          <div className="min-w-0 flex-1">
            <p className="font-medium">Connect Tidegate</p>
            <p className="mt-0.5 text-[13px] text-soft">
              Add the MCP server in Claude Code, then run <code className="font-mono">/mcp</code> to
              sign in. You only need to do this once.{" "}
              <a href={guidePage("agents")} rel="noreferrer" target="_blank">
                Other agents
              </a>
            </p>
            <div className="mt-2 flex items-center gap-2">
              <code className="min-w-0 flex-1 truncate rounded-lg border border-line bg-sunken px-3 py-2 font-mono text-[12.5px]">
                {command}
              </code>
              <Button onClick={() => copyCommand(command)} size="sm">
                {copiedCommand ? "Copied" : "Copy"}
              </Button>
            </div>
          </div>
        </li>
        <li className="flex gap-3">
          <span aria-hidden className={step}>
            2
          </span>
          <div className="min-w-0 flex-1">
            <label className={cn(fieldLabel, "block text-sm")} htmlFor={described}>
              Describe what you want
            </label>
            <p className="mt-0.5 text-[13px] text-soft">
              We'll turn this into a prompt you can paste into your agent.
            </p>
            <textarea
              className={cn(control, "mt-2 h-auto min-h-20 resize-y py-2 leading-relaxed")}
              id={described}
              onChange={(event) => setWant(event.target.value)}
              placeholder={placeholder}
              rows={3}
              value={want}
            />
          </div>
        </li>
      </ol>
      <div className="mt-6 flex items-center justify-end gap-2">
        <Button className="mr-auto" onClick={back} variant="quiet">
          ← Back
        </Button>
        <Dialog.Close render={<Button />}>Done</Dialog.Close>
        <Button onClick={() => copyPrompt(prompt)} variant="primary">
          {copiedPrompt ? "Copied" : "Copy prompt"}
        </Button>
      </div>
    </>
  );
}
