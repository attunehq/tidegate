import { Select as Base } from "@base-ui/react/select";
import type { ReactNode } from "react";
import { cn } from "../../lib/cn.ts";
import { control, useFieldControl } from "./field.tsx";

/** One option: the value a form sends or a handler gets, and what the list shows for it. */
export interface Choice {
  readonly value: string;
  readonly label: ReactNode;
  readonly disabled?: boolean;
}

/** Options under a heading of their own, such as a filter's apps or meters. */
export interface ChoiceGroup {
  readonly group: string;
  readonly choices: readonly Choice[];
}

const grouped = (choice: Choice | ChoiceGroup): choice is ChoiceGroup => "group" in choice;

/**
 * A dropdown, drawn as the page's own rather than the browser's, so its list reads as the row
 * menus do in every browser: a card of options, the chosen one checked. In a form it sends
 * `name` as a native select would; in a `Field`, the field's label names it and its explanation
 * describes it. With no value, it shows `placeholder`, for one that acts on a choice and stays
 * empty, such as a menu of filters to add.
 */
export function Select({
  choices,
  value,
  defaultValue,
  onValueChange,
  name,
  disabled,
  placeholder,
  id,
  className,
  size = "md",
  quiet = false,
  "aria-label": ariaLabel,
}: {
  readonly choices: readonly (Choice | ChoiceGroup)[];
  readonly value?: string | null;
  readonly defaultValue?: string;
  readonly onValueChange?: (value: string) => void;
  readonly name?: string;
  readonly disabled?: boolean;
  readonly placeholder?: ReactNode;
  readonly id?: string;
  readonly className?: string;
  /** Short, for a row of filters or a table's row. */
  readonly size?: "md" | "sm";
  /** Without a border until hovered, for a control inside a row. */
  readonly quiet?: boolean;
  readonly "aria-label"?: string;
}) {
  const field = useFieldControl();
  const items = choices.flatMap((choice) => (grouped(choice) ? choice.choices : [choice]));
  const item = (choice: Choice) => (
    <Base.Item
      className="grid cursor-pointer grid-cols-[0.875rem_minmax(0,1fr)] items-center gap-2 rounded-lg py-1.5 pr-3 pl-2 outline-none select-none data-[disabled]:cursor-default data-[disabled]:text-faint data-[highlighted]:bg-panel"
      disabled={choice.disabled}
      key={choice.value}
      value={choice.value}
    >
      <Base.ItemIndicator className="col-start-1 text-accent">
        <svg
          aria-hidden
          fill="none"
          height="14"
          stroke="currentColor"
          strokeLinecap="round"
          strokeLinejoin="round"
          strokeWidth="1.8"
          viewBox="0 0 14 14"
          width="14"
        >
          <path d="M3 7.5 5.75 10 11 4" />
        </svg>
      </Base.ItemIndicator>
      <Base.ItemText className="col-start-2 truncate">{choice.label}</Base.ItemText>
    </Base.Item>
  );
  return (
    <Base.Root
      disabled={disabled}
      id={id ?? field?.id}
      items={items.map(({ value: each, label }) => ({ value: each, label }))}
      modal={false}
      name={name}
      onValueChange={(next) => {
        if (next !== null) onValueChange?.(next);
      }}
      {...(value === undefined ? { defaultValue } : { value })}
    >
      <Base.Trigger
        aria-describedby={field?.describedBy}
        aria-label={ariaLabel}
        className={cn(
          control,
          "flex cursor-pointer items-center justify-between gap-2 pr-2.5 text-left data-[popup-open]:border-accent data-[popup-open]:ring-3 data-[popup-open]:ring-accent/15",
          size === "sm" && "h-7 rounded-full px-2.5 text-[13px]",
          quiet &&
            "border-transparent bg-transparent text-soft shadow-none hover:border-line-strong hover:bg-surface hover:text-ink",
          className,
        )}
      >
        <Base.Value className="truncate data-[placeholder]:text-soft" placeholder={placeholder} />
        <Base.Icon className="shrink-0 text-faint">
          <svg
            aria-hidden
            fill="none"
            height="12"
            stroke="currentColor"
            strokeLinecap="round"
            strokeLinejoin="round"
            strokeWidth="1.6"
            viewBox="0 0 12 12"
            width="12"
          >
            <path d="M3 4.5 6 7.5 9 4.5" />
          </svg>
        </Base.Icon>
      </Base.Trigger>
      <Base.Portal>
        {/* Above a dialog (`dialog.tsx`), whose fields it fills. */}
        <Base.Positioner
          align="start"
          alignItemWithTrigger={false}
          className="z-50 outline-none"
          collisionPadding={12}
          sideOffset={4}
        >
          <Base.Popup className="max-h-[min(var(--available-height),22rem)] min-w-[var(--anchor-width)] overflow-y-auto rounded-xl border border-line bg-surface p-1 [scrollbar-width:thin] text-sm text-ink shadow-[0_12px_32px_-12px_rgb(13_27_30/0.28)] outline-none">
            <Base.List>
              {choices.map((choice) =>
                grouped(choice) ? (
                  <Base.Group
                    className="not-first:mt-1 not-first:border-t not-first:border-line not-first:pt-1"
                    key={choice.group}
                  >
                    <Base.GroupLabel className="px-2 pt-1.5 pb-1 text-xs font-medium text-faint">
                      {choice.group}
                    </Base.GroupLabel>
                    {choice.choices.map(item)}
                  </Base.Group>
                ) : (
                  item(choice)
                ),
              )}
            </Base.List>
          </Base.Popup>
        </Base.Positioner>
      </Base.Portal>
    </Base.Root>
  );
}
