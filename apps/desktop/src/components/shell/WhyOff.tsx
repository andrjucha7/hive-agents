import { DropdownMenu, Popover, Text } from "@radix-ui/themes";
import type { LucideIcon } from "lucide-react";
import type { ReactElement } from "react";

/** A control that is off for a moment: a click or tap on it says why. The Mac app shows no tooltip there. */
export function WhyOff({ why, children }: { why?: string; children: ReactElement }) {
  if (!why) return children;
  return (
    <Popover.Root>
      <Popover.Trigger>{children}</Popover.Trigger>
      <Popover.Content size="1" maxWidth="280px" onOpenAutoFocus={(e) => e.preventDefault()}>
        <Text as="p" size="1" role="status">{why}</Text>
      </Popover.Content>
    </Popover.Root>
  );
}

/** What makes a button look off and still take the click that says why. */
export const off = (why?: string) => (why ? { "aria-disabled": true, "data-disabled": true } : {});

/** An item of a menu. When it is off, the reason is below its label. */
export function MenuItem({ icon: Icon, label, why, keys, onSelect }: {
  icon: LucideIcon; label: string; why?: string; keys?: string; onSelect: () => void;
}) {
  return (
    <DropdownMenu.Item shortcut={keys} disabled={!!why} aria-label={why && label} aria-description={why} className={why && "h-auto py-1"} onSelect={onSelect}>
      <Icon size={14} />
      {why ? <span className="flex max-w-60 flex-col whitespace-normal"><span>{label}</span><span className="text-(--gray-11)">{why}</span></span> : label}
    </DropdownMenu.Item>
  );
}
