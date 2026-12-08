import { Result, Schema } from "effect";

/** A form value the API's own schema refused, with the schema's reason. */
export class Invalid extends Error {}

/** A form's values as `schema` decodes them, as the API would, or why it refuses them. */
export function decodeForm<S extends Schema.ConstraintDecoder<unknown>>(
  schema: S,
  value: unknown,
): Result.Result<S["Type"], Invalid> {
  return Result.mapError(
    Schema.decodeUnknownResult(schema)(value),
    (error) => new Invalid(error.message),
  );
}

/** A text field's value, trimmed. */
export function text(form: FormData, name: string): string {
  const value = form.get(name);
  return typeof value === "string" ? value.trim() : "";
}

/** The time a `datetime-local` field names, read in UTC, or undefined if it is empty. */
export function utc(form: FormData, name: string): number | undefined {
  const value = text(form, name);
  return value === "" ? undefined : Date.parse(`${value}Z`);
}

/** A number field's value, or undefined if it is empty, so the schema says it is missing. */
export function number(form: FormData, name: string): number | undefined {
  const value = text(form, name);
  return value === "" ? undefined : Number(value);
}

/**
 * Dollars as a person writes them, such as `2.50`, `$1,250`, or `$0.000015`, in whole
 * micro-dollars, read from the digits into a BigInt so no rounding creeps in, however many there
 * are. Commas must group thousands, so a mistyped `2,50` is refused rather than read as $250.
 * Undefined if empty, so the schema says it is missing. `what` names the amount in the refusal,
 * and `finer` says why one finer than a micro-dollar is refused.
 */
export function microdollars(
  value: string,
  what: string,
  finer: string,
): Result.Result<bigint | undefined, Invalid> {
  if (value === "") return Result.succeed(undefined);
  const match = /^\$?(\d{1,3}(?:,\d{3})+|\d*)(?:\.(\d*))?$/.exec(value);
  const whole = (match?.[1] ?? "").replaceAll(",", "");
  const fraction = match?.[2] ?? "";
  if (match === null || whole + fraction === "") {
    return Result.fail(new Invalid(`Enter ${what} in dollars, such as 2.50, not "${value}".`));
  }
  if (fraction.length > 6) return Result.fail(new Invalid(finer));
  return Result.succeed(BigInt(whole || "0") * 1_000_000n + BigInt(fraction.padEnd(6, "0")));
}
