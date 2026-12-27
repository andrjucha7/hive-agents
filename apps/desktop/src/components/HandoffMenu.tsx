import { DropdownMenu } from "@radix-ui/themes";
import { useEffect, useRef, useState, type ReactNode } from "react";
import type { ProviderEntry } from "../api";
import { ProviderLogo, providerName } from "./Canvas";
import type { ProviderListClient } from "./ModelPicker";

type Props = {
  client?: ProviderListClient;
  /** A CLI that cannot take the work, as its usage is low. */
  exclude?: string;
  pick: (cli: string) => void;
};

/** Picks the CLI that takes over a chat; `children` is the button that opens the menu. */
export function HandoffMenu({ children, ...props }: Props & { children: ReactNode }) {
  // Themes' content reads the Theme context, and the CLIs are read each time the menu opens.
  const [open, setOpen] = useState(false);
  return (
    <DropdownMenu.Root open={open} onOpenChange={setOpen}>
      <DropdownMenu.Trigger>{children}</DropdownMenu.Trigger>
      {open && <DropdownMenu.Content size="1"><HandoffItems {...props} /></DropdownMenu.Content>}
    </DropdownMenu.Root>
  );
}

/** The CLIs to pick from, for the content of a menu. */
export function HandoffItems({ client, exclude, pick }: Props) {
  const [state, setState] = useState<"loading" | "error" | ProviderEntry[]>(client ? "loading" : []);
  const latest = useRef(client);
  latest.current = client;
  const hasClient = !!client;
  useEffect(() => {
    if (!hasClient) return setState([]);
    let live = true;
    setState("loading");
    void latest.current?.listProviders().then(
      (r) => live && setState(r.providers ?? []),
      () => live && setState("error"),
    );
    return () => {
      live = false;
    };
  }, [hasClient]);
  const ready = Array.isArray(state)
    ? state.filter((p) => p.installed && p.login.state === "logged_in" && p.cli !== exclude)
    : [];
  const empty = state === "loading" ? "Reading the CLIs…"
    : state === "error" ? "Could not read the CLIs"
    : "No other CLI is installed and signed in";
  return (
    <>
      <DropdownMenu.Label>Hand off to</DropdownMenu.Label>
      {ready.map(({ cli }) => (
        <DropdownMenu.Item key={cli} onSelect={() => pick(cli)}>
          <ProviderLogo cli={cli} />
          {providerName(cli)}
        </DropdownMenu.Item>
      ))}
      {!ready.length && <DropdownMenu.Item disabled>{empty}</DropdownMenu.Item>}
    </>
  );
}
