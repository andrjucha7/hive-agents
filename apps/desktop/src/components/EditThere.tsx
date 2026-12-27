import { Callout, IconButton, Link } from "@radix-ui/themes";
import { useEffect, useState } from "react";
import { X } from "lucide-react";
import { onMemberRefusal, type Coordinator } from "../api";

/** Points to the coordinator after a member refused to save a global setting, on any page. */
export function EditThere() {
  const [at, setAt] = useState<Coordinator | null>(null);
  useEffect(() => onMemberRefusal(setAt), []);
  if (!at) return null;
  return (
    <Callout.Root role="alert" size="1" color="amber" variant="surface"
      className="fixed top-4 left-1/2 z-50 w-96 max-w-[90vw] -translate-x-1/2 grid-cols-[1fr_auto] items-center bg-(--color-panel-solid) shadow-2xl">
      <Callout.Text className="col-start-1 min-w-0 wrap-anywhere">
        {at.text}{" "}
        {at.url && <Link href={at.url} target="_blank" rel="noopener noreferrer">Open {at.label}</Link>}
      </Callout.Text>
      <IconButton size="1" variant="ghost" onClick={() => setAt(null)} title="Dismiss" aria-label="Dismiss" className="col-start-2"><X size={14} /></IconButton>
    </Callout.Root>
  );
}
