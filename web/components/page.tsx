import type { ReactNode } from "react";
import { ApiError } from "../lib/api.ts";
import { cn } from "../lib/cn.ts";
import { Invalid } from "../lib/form.ts";
import { Help } from "./ui/help.tsx";

/**
 * A page's title, and the admin's action for it, if any. What the page holds and how it works is
 * `help`, behind a question mark beside the title, for whoever is new to it; `children` is a
 * line that everyone needs, such as what went wrong.
 */
export function PageHeader({
  title,
  help,
  children,
  action,
}: {
  readonly title: string;
  readonly help?: ReactNode;
  readonly children?: ReactNode;
  readonly action?: ReactNode;
}) {
  return (
    <header className="mb-6 flex flex-wrap items-center justify-between gap-x-6 gap-y-3">
      <div className="max-w-2xl">
        <div className="flex items-center gap-2">
          <h1 className={pageTitle}>{title}</h1>
          {help === undefined ? null : (
            <Help className="size-6 [&_svg]:size-[1.125rem]" wide>
              <div className="flex flex-col gap-2">{help}</div>
            </Help>
          )}
        </div>
        {children === undefined ? null : <p className="mt-1.5 text-soft">{children}</p>}
      </div>
      {action}
    </header>
  );
}

/** A page's heading, in attune.inc's display face. */
export const pageTitle =
  "font-display text-[1.75rem] leading-tight font-semibold tracking-[-0.03em]";

/** A section's heading on a page, such as a vendor's on Budgets. */
export const sectionTitle = "font-display text-base font-semibold tracking-[-0.01em]";

/** The surface a page's rows sit on. */
export function Card({
  className,
  children,
}: {
  readonly className?: string;
  readonly children: ReactNode;
}) {
  return (
    <div
      className={cn(
        "overflow-hidden rounded-2xl border border-line bg-surface shadow-[0_1px_2px_rgb(13_27_30/0.04)]",
        className,
      )}
    >
      {children}
    </div>
  );
}

/** A table's cells: its header's, on the card's sunken strip, and its rows'. */
export const th = "bg-sunken px-4 py-2.5 text-left text-xs font-medium text-soft";
export const td = "border-t border-line px-4 py-3 align-top";

/** Why a call or a form was refused, or what else went wrong, for a page or a form. */
export function ErrorMessage({ error }: { readonly error: Error }) {
  return (
    <p
      className="rounded-lg border border-limit/30 bg-limit-wash px-3 py-2 text-[13px]"
      role="alert"
    >
      {error instanceof ApiError || error instanceof Invalid
        ? error.message
        : `Something went wrong: ${error.message}`}
    </p>
  );
}

/** What a page shows before its data arrives. */
export function Loading() {
  return <p className="text-soft">Loading…</p>;
}

/** What a page shows when it has nothing yet, and how to add the first. */
export function Empty({ children }: { readonly children: ReactNode }) {
  return (
    <p className="rounded-[20px] border-[1.5px] border-dashed border-line-strong px-6 py-14 text-center text-soft">
      {children}
    </p>
  );
}

/** An id or other machine name, as the API and callers spell it. */
export function Code({ children }: { readonly children: ReactNode }) {
  return <code className="font-mono text-[0.93em]">{children}</code>;
}

/** A label a reservation carries, or a key it is split by, set apart as the literal it is. */
export function Chip({ children }: { readonly children: ReactNode }) {
  return (
    <code className="rounded-md bg-panel px-1.5 py-px font-mono text-xs text-ink">{children}</code>
  );
}
