import { createContext, type InputHTMLAttributes, type ReactNode, use, useId } from "react";
import { cn } from "../../lib/cn.ts";
import { Help } from "./help.tsx";

/** The control a `Field` labels and describes, which `Input` and `Select` read their ids from. */
const FieldContext = createContext<{
  readonly id: string;
  readonly describedBy: string | undefined;
} | null>(null);

/** The id and description of the `Field` a control sits in, if any. */
export function useFieldControl() {
  return use(FieldContext);
}

/**
 * A labeled form control, with an optional explanation of what the value means. The explanation
 * sits behind a question mark beside the label (`Help`), so a form shows its fields rather than
 * its prose; a screen reader still hears it as the control's description.
 */
export function Field({
  label,
  description,
  className,
  children,
}: {
  readonly label: string;
  readonly description?: ReactNode;
  readonly className?: string;
  readonly children: ReactNode;
}) {
  const id = useId();
  const descriptionId = useId();
  return (
    <div className={cn("flex flex-col gap-1.5", className)}>
      <FieldLabel help={description}>
        <label className={fieldLabel} htmlFor={id}>
          {label}
        </label>
      </FieldLabel>
      <FieldContext
        value={{ id, describedBy: description === undefined ? undefined : descriptionId }}
      >
        {children}
      </FieldContext>
      {description === undefined ? null : (
        <span className="sr-only" id={descriptionId}>
          {description}
        </span>
      )}
    </div>
  );
}

/** A control's label, or a group's legend, with its explanation behind a question mark. */
export function FieldLabel({
  help,
  children,
}: {
  readonly help?: ReactNode;
  readonly children: ReactNode;
}) {
  return (
    <div className="flex min-h-[1.125rem] items-center gap-1">
      {children}
      {help === undefined ? null : <Help>{help}</Help>}
    </div>
  );
}

/** A control's label, for a group of controls that shares one. */
export const fieldLabel = "text-[13px] font-medium text-ink";

/** A form control's box: an input's, or a dropdown's trigger (`select.tsx`). */
export const control =
  "h-9 w-full rounded-lg border border-line-strong/80 bg-surface px-3 text-sm text-ink shadow-[0_1px_0_rgb(13_27_30/0.03)] outline-none transition-colors placeholder:text-faint hover:border-line-strong focus:border-accent focus:ring-3 focus:ring-accent/15 disabled:cursor-not-allowed disabled:bg-sunken disabled:text-soft";

export function Input({ className, ...props }: InputHTMLAttributes<HTMLInputElement>) {
  const field = use(FieldContext);
  return (
    <input
      aria-describedby={field?.describedBy}
      className={cn(control, className)}
      id={field?.id}
      {...props}
    />
  );
}
