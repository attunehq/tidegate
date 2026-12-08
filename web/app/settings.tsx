import { Link, Outlet } from "@tanstack/react-router";
import { extensions } from "#extensions";

/** The settings, each a page of its own under `/settings`: the organization's, then the person's. */
export const SETTINGS = [
  { to: "/settings/meters", label: "Meters" },
  { to: "/settings/apps", label: "Apps" },
  { to: "/settings/keys", label: "Keys" },
  { to: "/settings/github", label: "GitHub" },
  { to: "/settings/people", label: "People" },
  { to: "/settings/alerts", label: "Alerts" },
  { to: "/settings/history", label: "History" },
  { to: "/settings/account", label: "Your account" },
] as const;

/**
 * The settings: what the organization meters, its apps, keys, GitHub connections, and people, where
 * its alerts go, the history of their changes, and the person's own account (how they sign in),
 * then any the build adds
 * (`lib/extensions.ts`), beside the list that moves between them.
 */
export default function SettingsLayout() {
  const added = extensions.useSettings() ?? [];
  return (
    <div className="grid gap-x-10 gap-y-6 md:grid-cols-[10rem_minmax(0,1fr)]">
      {/* Bare links, as the sidebar's are, so a page's own lists are the only ones in it. */}
      <nav
        aria-label="Settings"
        className="flex flex-col gap-0.5 md:sticky md:top-10 md:self-start"
      >
        {[...SETTINGS, ...added].map(({ to, label }) => (
          <Link
            activeProps={{
              "aria-current": "page",
              className: "bg-panel font-medium text-ink",
            }}
            className="block rounded-lg px-3 py-1.5 no-underline transition-colors"
            inactiveProps={{ className: "text-soft hover:text-ink" }}
            key={to}
            to={to}
          >
            {label}
          </Link>
        ))}
      </nav>
      <div className="min-w-0">
        <Outlet />
      </div>
    </div>
  );
}
