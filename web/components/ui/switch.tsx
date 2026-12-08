import { Switch as Base } from "@base-ui/react/switch";
import { cn } from "../../lib/cn.ts";

/**
 * An on-or-off setting that takes effect as it is switched, such as a person's own alerts: the
 * mark's light when on, the gauge's empty track when off. Its label is whatever names it, by
 * `aria-labelledby` or a wrapping label.
 */
export function Switch({
  checked,
  onCheckedChange,
  disabled,
  className,
  "aria-labelledby": labelledBy,
  "aria-describedby": describedBy,
}: {
  readonly checked: boolean;
  readonly onCheckedChange: (checked: boolean) => void;
  readonly disabled?: boolean;
  readonly className?: string;
  readonly "aria-labelledby"?: string;
  readonly "aria-describedby"?: string;
}) {
  return (
    <Base.Root
      aria-describedby={describedBy}
      aria-labelledby={labelledBy}
      checked={checked}
      className={cn(
        "relative inline-flex h-5 w-9 shrink-0 cursor-pointer items-center rounded-full bg-track p-0.5 transition-colors data-[checked]:bg-light data-[disabled]:cursor-default data-[disabled]:opacity-50",
        className,
      )}
      disabled={disabled}
      onCheckedChange={(next) => onCheckedChange(next)}
    >
      <Base.Thumb className="size-4 rounded-full bg-surface shadow-[0_1px_2px_rgb(13_27_30/0.2)] transition-transform data-[checked]:translate-x-4" />
    </Base.Root>
  );
}
