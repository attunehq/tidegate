import { type QueryKey, useMutation, useQueryClient } from "@tanstack/react-query";
import { type Effect, Result } from "effect";
import { useState } from "react";
import { type CallError, run } from "./api.ts";
import type { Invalid } from "./form.ts";
import { queryKeys, useTenant } from "./tenant.ts";

interface ChangeOptions<T, A> {
  readonly call: (value: T) => Effect.Effect<A, CallError>;
  readonly touches: readonly QueryKey[];
  /**
   * What the result itself is for, such as showing a key's secret: called once the change lands,
   * whatever the dialog that sent it has done since.
   */
  readonly onSuccess?: (result: A) => void;
  /**
   * How long TanStack Query keeps the call's result once nothing shows it, in milliseconds
   * (its `gcTime`; five minutes unless set).
   */
  readonly gcTime?: number;
}

/**
 * A change to the tenant. Once it lands, the reads it touched and the history refresh, since
 * every change appends to the history.
 *
 * What a dialog does next belongs in `mutate`'s own `onSuccess`, not the options': that runs
 * once those reads have refreshed, so what it shows next has the change in it, and only for the
 * call this hook still follows, so a change sent before `reset` (the dialog closing) can't move
 * a dialog opened since.
 */
export function useChange<T, A>({ call, touches, onSuccess, ...cache }: ChangeOptions<T, A>) {
  const queries = useQueryClient();
  const tenant = useTenant();
  return useMutation({
    ...cache,
    mutationFn: (value: T) => run(call(value)),
    onSuccess: async (result) => {
      onSuccess?.(result);
      await Promise.all(
        [...touches, queryKeys.history(tenant.id)].map((queryKey) =>
          queries.invalidateQueries({ queryKey }),
        ),
      );
    },
  });
}

/**
 * A change made from a dialog, a `FormDialog` or a `Confirm`: the dialog's open state, and the
 * form's or the call's refusal, both cleared when the dialog closes. A change that lands closes
 * the dialog.
 *
 * A dialog with its own trigger stays on the page, closed. One shown from elsewhere, such as a
 * row's menu, is drawn only while it is open: it gives `onClose`, starts open, and says when it
 * closes, so whatever shows it can stop.
 */
export function useFormChange<T, A>(options: ChangeOptions<T, A>, onClose?: () => void) {
  const [open, setOpen] = useState(onClose !== undefined);
  const [invalid, setInvalid] = useState<Invalid | null>(null);
  const change = useChange(options);
  return {
    open,
    onOpenChange: (next: boolean) => {
      setOpen(next);
      if (!next) {
        setInvalid(null);
        change.reset();
        onClose?.();
      }
    },
    /** Sends the form's request, or shows why the schema refused it. */
    submit: (request: Result.Result<T, Invalid>) => {
      if (Result.isFailure(request)) {
        setInvalid(request.failure);
      } else {
        setInvalid(null);
        change.mutate(request.success, {
          onSuccess: () => {
            setOpen(false);
            onClose?.();
          },
        });
      }
    },
    pending: change.isPending,
    error: invalid ?? change.error,
  };
}
