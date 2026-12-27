import { Card } from "@radix-ui/themes";
import { ChevronDown } from "lucide-react";
import { Accordion } from "radix-ui";
import { useEffect, useId, useState, type ReactNode } from "react";

/** A card that folds by its header. Folded content is hidden, not removed, so unsaved text stays. */
export function Fold({ name, storage, closed = false, error, onOpen, children }: {
  name: string;
  /** Prefix of the localStorage key that keeps the user's choice. */
  storage: string;
  /** Folded until the user chooses. */
  closed?: boolean;
  /** Each new error opens the section, without changing the stored choice. */
  error?: unknown;
  onOpen?: () => void;
  children: ReactNode;
}) {
  const id = useId();
  const key = storage + name;
  const [open, setOpen] = useState(() => (localStorage.getItem(key) ?? (closed ? "closed" : "open")) === "open");
  useEffect(() => {
    if (error) setOpen(true);
  }, [error]);
  useEffect(() => {
    if (open) onOpen?.();
    // Only when it opens, not when the callback changes.
  }, [open]);
  function toggle(value: string) {
    localStorage.setItem(key, value ? "open" : "closed");
    setOpen(!!value);
  }
  return (
    <Card className="p-0!">
      <Accordion.Root type="single" collapsible value={open ? name : ""} onValueChange={toggle}>
        <Accordion.Item value={name}>
          <Accordion.Header className="m-0">
            {/* Radix drops aria-controls while folded; the "!" classes win over the legacy rules of the Settings page. */}
            <Accordion.Trigger aria-controls={id}
              className="group flex w-full items-center justify-between rounded-(--radius-4)! px-4! py-3! text-sm font-bold text-(--gray-12)! hover:bg-(--gray-a3)!">
              {name}
              <ChevronDown size={14} className="transition-transform group-data-[state=closed]:-rotate-90" />
            </Accordion.Trigger>
          </Accordion.Header>
          <Accordion.Content forceMount id={id} hidden={!open} className="px-4 pt-1 pb-4">
            <div className="flex flex-col gap-3">{children}</div>
          </Accordion.Content>
        </Accordion.Item>
      </Accordion.Root>
    </Card>
  );
}
