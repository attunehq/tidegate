import { Result } from "effect";
import { alertSet } from "../../src/alerts.ts";
import { AlertSet } from "../../src/model.ts";
import { decodeForm, Invalid } from "./form.ts";

// The Change alerts form (`components/budget-alerts.tsx`), read into what the API takes.

/**
 * The alerts the form lists, one per row of a `kind` and a `percent`, in order, as the set the
 * server keeps (`alertSet`): a row that repeats another is dropped rather than refused, since it
 * asks for nothing more. Refused with the form's own words for a percent that isn't a whole
 * number from 1 to 1000.
 */
export function readAlerts(form: FormData): Result.Result<AlertSet, Invalid> {
  const kinds = form.getAll("kind");
  const percents = form
    .getAll("percent")
    .map((value) => (typeof value === "string" ? value.trim() : ""));
  if (percents.some((value) => !/^\d+$/.test(value) || Number(value) < 1 || Number(value) > 1000)) {
    return Result.fail(new Invalid("Enter a whole number between 1 and 1000 for each alert."));
  }
  const alerts = kinds.map((kind, index) => ({ kind, percent: Number(percents[index]) }));
  return Result.map(decodeForm(AlertSet, alerts), alertSet);
}
