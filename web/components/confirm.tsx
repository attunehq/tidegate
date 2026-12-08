import type { ReactNode } from "react";
import { ErrorMessage } from "./page.tsx";
import { Button } from "./ui/button.tsx";
import { AlertDialog, AlertDialogPopup, dialogDescription, dialogTitle } from "./ui/dialog.tsx";

/**
 * A change that can't be undone, which asks once: remove, revoke. It stays open while the change
 * is made, shows why it was refused if it is, and closes once it lands. Whatever shows it, such
 * as a row's menu, opens it (`useFormChange`).
 */
export function Confirm({
  title,
  description,
  confirm,
  onConfirm,
  open,
  onOpenChange,
  pending,
  error,
  tone = "danger",
}: {
  /** The confirm's color: the limit's magenta for one that takes something away, else ink. */
  readonly tone?: "danger" | "primary";
  readonly title: ReactNode;
  readonly description: string;
  readonly confirm: string;
  readonly onConfirm: () => void;
  readonly open: boolean;
  readonly onOpenChange: (open: boolean) => void;
  readonly pending: boolean;
  readonly error: Error | null;
}) {
  return (
    <AlertDialog.Root onOpenChange={onOpenChange} open={open}>
      <AlertDialogPopup>
        <AlertDialog.Title className={dialogTitle}>{title}</AlertDialog.Title>
        <AlertDialog.Description className={dialogDescription}>
          {description}
        </AlertDialog.Description>
        {error === null ? null : (
          <div className="mt-4">
            <ErrorMessage error={error} />
          </div>
        )}
        <div className="mt-5 flex justify-end gap-2">
          <AlertDialog.Close render={<Button />}>Cancel</AlertDialog.Close>
          <Button disabled={pending} onClick={onConfirm} variant={tone}>
            {pending ? "Saving…" : confirm}
          </Button>
        </div>
      </AlertDialogPopup>
    </AlertDialog.Root>
  );
}
