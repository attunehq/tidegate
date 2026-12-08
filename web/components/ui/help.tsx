import { Popover } from "@base-ui/react/popover";
import { createContext, type ReactNode, use, useState } from "react";
import { cn } from "../../lib/cn.ts";

/**
 * Closes the explanation around it, for something in it that opens more, such as a dialog, which
 * would otherwise open under it: the explanation sits above dialogs, to explain their fields.
 */
const CloseHelp = createContext<() => void>(() => undefined);

/** Closes the `Help` this is drawn in, if any. */
export function useCloseHelp(): () => void {
  return use(CloseHelp);
}

/**
 * What a field, a form, or a page means, behind a small question mark beside its name, so the
 * explanation is there for whoever wants it without taking room from everyone who doesn't. It
 * opens on hover, and on a click or a tap, which also keeps it open to read or follow a link in.
 *
 * The trigger is named only "Help", not after what it explains: a screen reader already hears
 * the explanation as the control's description (`Field`), and a name holding the field's own
 * would be found by its label too.
 */
export function Help({
  children,
  className,
  wide = false,
}: {
  readonly children: ReactNode;
  readonly className?: string;
  /** Room for a page's explanation, a paragraph or two. */
  readonly wide?: boolean;
}) {
  const [open, setOpen] = useState(false);
  return (
    <Popover.Root onOpenChange={setOpen} open={open}>
      <Popover.Trigger
        aria-label="Help"
        className={cn(
          "inline-grid size-[1.125rem] shrink-0 cursor-pointer place-items-center rounded-full text-faint transition-colors hover:bg-panel hover:text-accent data-[popup-open]:bg-panel data-[popup-open]:text-accent",
          className,
        )}
        closeDelay={120}
        delay={120}
        openOnHover
      >
        <HelpIcon />
      </Popover.Trigger>
      <Popover.Portal>
        {/* Above a dialog (`dialog.tsx`), whose fields it explains. */}
        <Popover.Positioner
          align="start"
          alignOffset={-10}
          className="z-50"
          collisionPadding={12}
          sideOffset={6}
        >
          <Popover.Popup
            className={cn(
              "rounded-xl border border-line bg-surface px-3.5 py-3 text-[13px] leading-relaxed text-soft shadow-[0_12px_32px_-12px_rgb(13_27_30/0.28)] outline-none [&_strong]:font-medium [&_strong]:text-ink",
              wide ? "w-[min(26rem,calc(100vw-1.5rem))]" : "w-[min(18rem,calc(100vw-1.5rem))]",
            )}
          >
            <CloseHelp value={() => setOpen(false)}>{children}</CloseHelp>
          </Popover.Popup>
        </Popover.Positioner>
      </Popover.Portal>
    </Popover.Root>
  );
}

/** A question mark in a ring. */
function HelpIcon() {
  return (
    <svg
      aria-hidden
      fill="none"
      height="14"
      stroke="currentColor"
      strokeLinecap="round"
      strokeLinejoin="round"
      strokeWidth="1.4"
      viewBox="0 0 16 16"
      width="14"
    >
      <circle cx="8" cy="8" r="6.25" />
      <path d="M6.3 6.2a1.75 1.75 0 0 1 3.4.6c0 1.2-1.7 1.5-1.7 2.6" />
      <circle cx="8" cy="11.4" fill="currentColor" r="0.25" />
    </svg>
  );
}
