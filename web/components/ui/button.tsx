import { cva, type VariantProps } from "class-variance-authority";
import type { ButtonHTMLAttributes } from "react";
import { cn } from "../../lib/cn.ts";

/**
 * Ink for a page's or a dialog's one primary action, a lined button for the secondary, the
 * limit's magenta for a confirm that can't be undone, and a bare button for an action inside a
 * row. Pills, as attune.inc rounds what it sets apart.
 */
export const buttonVariants = cva(
  "inline-flex cursor-pointer select-none items-center justify-center gap-2 rounded-full font-medium whitespace-nowrap transition-colors disabled:cursor-default disabled:opacity-50",
  {
    defaultVariants: { size: "md", variant: "secondary" },
    variants: {
      size: {
        sm: "h-7 px-2.5 text-[13px]",
        md: "h-9 px-4 text-sm",
      },
      variant: {
        primary: "bg-ink text-page hover:bg-ink/85 disabled:hover:bg-ink",
        secondary:
          "border border-line-strong bg-surface text-ink hover:border-ink/40 hover:bg-sunken",
        danger: "bg-limit text-surface hover:bg-limit/85 disabled:hover:bg-limit",
        quiet: "text-soft hover:bg-panel hover:text-ink",
      },
    },
  },
);

type ButtonProps = ButtonHTMLAttributes<HTMLButtonElement> & VariantProps<typeof buttonVariants>;

export function Button({ className, variant, size, type = "button", ...props }: ButtonProps) {
  return (
    <button className={cn(buttonVariants({ size, variant }), className)} type={type} {...props} />
  );
}
