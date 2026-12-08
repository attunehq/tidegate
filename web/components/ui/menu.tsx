import { Menu } from "@base-ui/react/menu";
import { cn } from "../../lib/cn.ts";

/**
 * A menu's item, as the sidebar's menus draw them (`app/layout.tsx`), and a build's items in them
 * (`lib/extensions.ts`). It is here, not in the layout, so a build's module can draw with it
 * without importing the layout, which imports the build's.
 */
export const menuItem =
  "flex cursor-pointer items-center gap-2 rounded-lg px-2.5 py-1.5 text-ink no-underline outline-none select-none data-[highlighted]:bg-panel";

export interface MenuAction {
  readonly label: string;
  readonly onSelect: () => void;
  /** Can't be undone, so it is set apart in the limit's magenta. */
  readonly destructive?: boolean;
}

/**
 * A row's actions, behind one button at its end, so a page of rows isn't a page of buttons.
 * `label` says whose actions they are, for a screen reader.
 */
export function RowMenu({
  label,
  actions,
}: {
  readonly label: string;
  readonly actions: readonly MenuAction[];
}) {
  return (
    <Menu.Root>
      <Menu.Trigger
        aria-label={label}
        className="grid size-7 cursor-pointer place-items-center rounded-full text-faint transition-colors hover:bg-panel hover:text-ink data-[popup-open]:bg-panel data-[popup-open]:text-ink"
      >
        <svg aria-hidden fill="currentColor" height="16" viewBox="0 0 16 16" width="16">
          <circle cx="8" cy="3" r="1.4" />
          <circle cx="8" cy="8" r="1.4" />
          <circle cx="8" cy="13" r="1.4" />
        </svg>
      </Menu.Trigger>
      <Menu.Portal>
        <Menu.Positioner align="end" className="z-20" sideOffset={4}>
          <Menu.Popup className="min-w-44 rounded-xl border border-line bg-surface p-1 text-sm text-ink shadow-[0_12px_32px_-12px_rgb(13_27_30/0.28)] outline-none">
            {actions.map((action) => (
              <Menu.Item
                className={cn(
                  "cursor-pointer rounded-lg px-2.5 py-1.5 outline-none select-none data-[highlighted]:bg-panel",
                  action.destructive === true && "text-limit",
                )}
                key={action.label}
                onClick={action.onSelect}
              >
                {action.label}
              </Menu.Item>
            ))}
          </Menu.Popup>
        </Menu.Positioner>
      </Menu.Portal>
    </Menu.Root>
  );
}
