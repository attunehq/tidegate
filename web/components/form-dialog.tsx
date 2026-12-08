import type { FormEvent, ReactNode } from "react";
import { cn } from "../lib/cn.ts";
import { ErrorMessage } from "./page.tsx";
import { Button } from "./ui/button.tsx";
import { Dialog, dialogDescription, DialogPopup, dialogTitle } from "./ui/dialog.tsx";

/** A dialog wide enough for fields side by side. */
export const wideDialog = "w-[min(36rem,calc(100%-2rem))]";

/**
 * An admin's form in a dialog. `onSubmit` reads the form; the dialog shows why the form or the
 * call was refused, and stays open until the page closes it. With a `trigger`, it opens from the
 * page's primary button; without, whatever shows it, such as a row's menu, opens it
 * (`useFormChange`).
 */
export function FormDialog({
  trigger,
  wide = false,
  open,
  onOpenChange,
  ...form
}: Omit<Parameters<typeof DialogForm>[0], "back"> & {
  readonly trigger?: string | undefined;
  /** Room for fields side by side. */
  readonly wide?: boolean;
  readonly open: boolean;
  readonly onOpenChange: (open: boolean) => void;
}) {
  return (
    <Dialog.Root onOpenChange={onOpenChange} open={open}>
      {trigger === undefined ? null : (
        <Dialog.Trigger render={<Button variant="primary" />}>{trigger}</Dialog.Trigger>
      )}
      <DialogPopup className={cn(wide && wideDialog)}>
        <DialogForm {...form} />
      </DialogPopup>
    </Dialog.Root>
  );
}

/**
 * A form's title, description, fields, and buttons, inside a dialog that something else opens:
 * `FormDialog`'s, or one that shows the form as one of its steps, with a way `back`.
 */
export function DialogForm({
  title,
  description,
  submit,
  onSubmit,
  pending,
  error,
  back,
  children,
}: {
  readonly title: ReactNode;
  readonly description?: ReactNode;
  readonly submit: string;
  readonly onSubmit: (form: FormData) => void;
  readonly pending: boolean;
  readonly error: Error | null;
  /** Returns to the dialog's step before the form. */
  readonly back?: (() => void) | undefined;
  readonly children: ReactNode;
}) {
  const send = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    onSubmit(new FormData(event.currentTarget));
  };
  return (
    <>
      <Dialog.Title className={dialogTitle}>{title}</Dialog.Title>
      {description === undefined ? null : (
        <Dialog.Description className={dialogDescription}>{description}</Dialog.Description>
      )}
      <form className="mt-5 flex flex-col gap-4" onSubmit={send}>
        {children}
        {error === null ? null : <ErrorMessage error={error} />}
        <div className="mt-1 flex items-center justify-end gap-2">
          {back === undefined ? null : (
            <Button className="mr-auto" onClick={back} variant="quiet">
              ← Back
            </Button>
          )}
          <Dialog.Close render={<Button />}>Cancel</Dialog.Close>
          <Button disabled={pending} type="submit" variant="primary">
            {pending ? "Saving…" : submit}
          </Button>
        </div>
      </form>
    </>
  );
}
