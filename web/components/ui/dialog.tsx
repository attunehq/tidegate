import { AlertDialog as BaseAlertDialog } from "@base-ui/react/alert-dialog";
import { Dialog as BaseDialog } from "@base-ui/react/dialog";
import type { ComponentProps, ReactNode } from "react";
import { cn } from "../../lib/cn.ts";

export const Dialog = BaseDialog;
export const AlertDialog = BaseAlertDialog;

// The same dark scrim in both color schemes, attune.inc's night, where the ink would be a light one.
const backdrop = "fixed inset-0 z-30 bg-[#0b1417]/40 backdrop-blur-[2px]";
const popup =
  "fixed top-1/2 left-1/2 z-30 max-h-[calc(100svh-2rem)] w-[min(30rem,calc(100%-2rem))] -translate-x-1/2 -translate-y-1/2 overflow-y-auto rounded-[20px] border border-line bg-surface p-6 text-ink shadow-[0_24px_64px_-24px_rgb(11_20_23/0.45)]";

/** A dialog's card, over a dimmed page. */
export function DialogPopup({
  className,
  children,
  ...props
}: ComponentProps<typeof BaseDialog.Popup> & { readonly children: ReactNode }) {
  return (
    <BaseDialog.Portal>
      <BaseDialog.Backdrop className={backdrop} />
      <BaseDialog.Popup className={cn(popup, className)} {...props}>
        {children}
      </BaseDialog.Popup>
    </BaseDialog.Portal>
  );
}

/** A question that must be answered before the page goes on, such as a confirm. */
export function AlertDialogPopup({
  className,
  children,
  ...props
}: ComponentProps<typeof BaseAlertDialog.Popup> & { readonly children: ReactNode }) {
  return (
    <BaseAlertDialog.Portal>
      <BaseAlertDialog.Backdrop className={backdrop} />
      <BaseAlertDialog.Popup
        className={cn(popup, "w-[min(26rem,calc(100%-2rem))]", className)}
        {...props}
      >
        {children}
      </BaseAlertDialog.Popup>
    </BaseAlertDialog.Portal>
  );
}

export const dialogTitle = "font-display text-xl font-semibold tracking-[-0.02em]";
export const dialogDescription = "mt-1.5 text-soft";
