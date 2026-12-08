import { cn } from "../lib/cn.ts";
import { cents, compact, dollars, paceWords, quantity } from "../lib/format.ts";
import { fill, type Level, level, type Pace, percent } from "../lib/spend.ts";

/** A gauge's fill, by how much the spend in it concerns its reader, its pace aside. */
const FILL: Readonly<Record<Level, string>> = {
  fine: "bg-gauge",
  look: "bg-look",
  fix: "bg-fix",
};

/** A share of a limit as text, by how much it concerns its reader, its pace included. */
export const LEVEL_TEXT: Readonly<Record<Level, string>> = {
  fine: "text-soft",
  look: "font-semibold text-look-text",
  fix: "font-semibold text-fix-text",
};

/**
 * A bar that fills toward its limit at its end: in the gauge's quiet color, yellow from 80% of the
 * limit, and amber at it or past it. Where the spend has a pace, stripes past the fill run out to
 * where that pace leaves it at the reset: quiet where it stays within the limit, and amber, with a mark past the end, where it would reach it first. The fill is the
 * bar's first child, which the sign-in page animates. The pace in words is its title.
 */
export function Gauge({
  spent,
  limit,
  pace = null,
  now = 0,
  slim = false,
  className,
}: {
  readonly spent: number;
  readonly limit: number;
  /** Where the spend is headed by the reset, or null for none. */
  readonly pace?: Pace | null;
  /** When "now" is, for the pace's title. */
  readonly now?: number;
  readonly slim?: boolean;
  readonly className?: string;
}) {
  const filled = fill(spent, limit);
  const runsOut = pace !== null && pace.runsOutAt !== null;
  const headed = pace === null || limit === 0 ? filled : Math.min(pace.projected / limit, 1);
  return (
    <div
      aria-hidden
      className={cn("relative rounded-[3px] bg-track", slim ? "h-1.5" : "h-2", className)}
      title={pace === null ? undefined : paceWords(pace, limit, now)}
    >
      <div
        className={cn("h-full rounded-[3px]", FILL[level(spent, limit, null)])}
        style={{ width: `${filled * 100}%` }}
      />
      {headed > filled ? (
        <div
          className={cn(
            "absolute inset-0 rounded-[3px] bg-stripes",
            runsOut ? "text-fix" : "text-pace",
          )}
          style={{ clipPath: `inset(0 ${(1 - headed) * 100}% 0 ${filled * 100}%)` }}
        />
      ) : null}
      {runsOut ? (
        <div className="absolute -inset-y-[3px] -right-[6px] w-[3px] rounded-full bg-fix" />
      ) : null}
    </div>
  );
}

/**
 * Spend against a limit, as three cells of a `spend-row` (`web/globals.css`): a `Gauge`, the share
 * spent, and the amounts, to the cent, exact in their title. For a budget in units, the amounts
 * are in dollars where the meter has a price, with the units under them, and in units alone
 * where it doesn't; units past a million are cut short, and their exact count is the
 * cell's title. For a budget in micro-dollars, they are dollars alone. The gauge says only what
 * the numbers and its pace do, which the amounts end with in words for screen readers, so it is
 * hidden from them.
 */
export function Spend({
  spent,
  limit,
  cost,
  inDollars = false,
  pace = null,
  now = 0,
  slim = false,
}: {
  readonly spent: number;
  readonly limit: number;
  /**
   * What the spend cost, and the limit would at today's price, in micro-dollars. Null for a
   * meter without a price; its limit null for one without a price now.
   */
  readonly cost: { readonly spent: number; readonly limit: number | null } | null;
  /** Whether `spent` and `limit` are micro-dollars, for a budget in micro-dollars. */
  readonly inDollars?: boolean;
  /** Where the spend is headed by the reset (`Gauge`). */
  readonly pace?: Pace | null;
  /** When "now" is, for the pace in words. */
  readonly now?: number;
  /** One line, for a split's row under its budget's: the dollars, or else the units. */
  readonly slim?: boolean;
}) {
  const share = percent(spent, limit);
  const over = spent > limit;
  const units = `${quantity(spent)} of ${quantity(limit)}`;
  const exact = inDollars
    ? `${dollars(spent)} of ${dollars(limit)}`
    : cost === null
      ? units
      : `${dollars(cost.spent)}${cost.limit === null ? "" : ` of ${dollars(cost.limit)}`} (${units})`;
  const strong = cn("font-semibold", over && "text-fix-text");
  return (
    <>
      <Gauge
        className={cn("[grid-area:gauge]", slim && "max-md:hidden")}
        limit={limit}
        now={now}
        pace={pace}
        slim={slim}
        spent={spent}
      />
      <div
        className={cn(
          "text-right tabular-nums [grid-area:percent]",
          LEVEL_TEXT[level(spent, limit, pace)],
        )}
      >
        {share === null ? null : `${share}%`}
        {over ? <span className="sr-only">, over the limit</span> : null}
      </div>
      <div className="text-right whitespace-nowrap tabular-nums [grid-area:amount]" title={exact}>
        {inDollars ? (
          <>
            <span className={strong}>{cents(spent)}</span>
            <span className="text-soft"> of {cents(limit)}</span>
          </>
        ) : cost === null ? (
          <>
            <span className={strong}>{compact(spent)}</span>
            <span className="text-soft"> of {compact(limit)}</span>
          </>
        ) : (
          <>
            <span className={strong}>{cents(cost.spent)}</span>
            {cost.limit === null ? null : (
              <span className="text-soft"> of {cents(cost.limit)}</span>
            )}
            {slim ? null : (
              <span className="block text-xs text-faint">
                {compact(spent)} of {compact(limit)}
              </span>
            )}
          </>
        )}
      </div>
      {/* After the amounts, which it says where they are headed; outside their titled cell. */}
      {pace === null ? null : <span className="sr-only">. {paceWords(pace, limit, now)}</span>}
    </>
  );
}
