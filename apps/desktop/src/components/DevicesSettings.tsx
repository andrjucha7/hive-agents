import { AlertDialog, Button as ThemesButton, Flex } from "@radix-ui/themes";
import { useCallback, useEffect, useMemo, useState } from "react";
import { type AuthMe, type Device, HivedClient, type HostConfig } from "../api";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { ago } from "./MachinePage";
import { Group, Rows, type Machine } from "./SettingsPage";

type Refresh = (h: HostConfig) => Promise<void>;

/** The devices that are signed in to each machine. */
export function DevicesSettings({ machines, refresh }: { machines: Machine[]; refresh: Refresh }) {
  return machines.map((m) => <Devices key={m.host.id} host={m.host} auth={m.auth} refresh={refresh} />);
}

/** hived notes a use about once an hour. */
const lastUse = (at: number) => (Date.now() / 1000 - at < 3600 ? "in the last hour" : ago(at));

function Devices({ host, auth, refresh }: { host: HostConfig; auth?: AuthMe | null; refresh: Refresh }) {
  const client = useMemo(() => new HivedClient(host.url), [host.url]);
  const [devices, setDevices] = useState<Device[]>();
  const [note, setNote] = useState("");
  const [busy, setBusy] = useState(false);
  const [asks, setAsks] = useState(false);
  const signedIn = !!auth?.auth_required && auth.authenticated;
  const load = useCallback(() => client.devices.list().then(setDevices, (e: Error) => setNote(e.message)), [client]);
  useEffect(() => {
    if (signedIn) void load();
    else setDevices(undefined);
  }, [signedIn, load]);
  const run = async (signOut: () => Promise<void>, mine: boolean) => {
    setNote("");
    setBusy(true);
    try {
      await signOut();
      await (mine ? refresh(host) : load());
    } catch (e) {
      setNote(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };
  const why = !auth ? "This machine is not connected." : !auth.auth_required ? "This machine asks for no sign-in."
    : !auth.authenticated ? "Sign in to this machine to see its devices." : devices ? "" : note ? "" : "Loading…";
  return (
    <Group title={`Signed-in devices · ${host.label}`} label={`Signed-in devices · ${host.label}`}>
      {why && <p className="text-sm text-orbit-muted-foreground">{why}</p>}
      {signedIn && devices && (
        <>
          <Rows>
            {devices.map((d) => {
              const name = d.label ?? "Unnamed device";
              return (
                <div key={d.id} role="group" aria-label={name} className="flex min-w-0 flex-1 items-center gap-3">
                  <div className="min-w-0 flex-1 wrap-anywhere">
                    <strong className="font-medium">{name}</strong>
                    <p className="text-orbit-muted-foreground">
                      {`Began ${ago(d.began)}${d.last_used ? ` · Last used ${lastUse(d.last_used)}` : ""}`}
                    </p>
                  </div>
                  {d.current && <Badge variant="secondary">This device</Badge>}
                  <Button variant="secondary" size="sm" disabled={busy}
                    onClick={() => void run(() => (d.current ? client.logout() : client.devices.signOut(d.id)), d.current)}>
                    Sign out
                  </Button>
                </div>
              );
            })}
          </Rows>
          <Button variant="secondary" size="sm" className="self-start" disabled={busy} onClick={() => setAsks(true)}>Sign out all devices</Button>
        </>
      )}
      {note && <p role="status" className="text-sm text-orbit-muted-foreground">{note}</p>}
      {signedIn && !devices && note && (
        <Button variant="secondary" size="sm" className="self-start" disabled={busy}
          onClick={() => void run(() => client.logout(), true)}>
          Sign out
        </Button>
      )}
      <AlertDialog.Root open={asks} onOpenChange={setAsks}>
        {/* Escape closes the dialog only, not Settings. */}
        <AlertDialog.Content maxWidth="450px" onEscapeKeyDown={(e) => e.stopPropagation()}>
          <AlertDialog.Title size="4">Sign out all devices of {host.label}?</AlertDialog.Title>
          <AlertDialog.Description size="2">
            Every browser and app must sign in again, this one too. Their open terminals close; the work in them goes on.
          </AlertDialog.Description>
          <Flex justify="end" gap="2" mt="4">
            <AlertDialog.Cancel><ThemesButton variant="soft" color="gray">Cancel</ThemesButton></AlertDialog.Cancel>
            <AlertDialog.Action><ThemesButton color="red" onClick={() => void run(() => client.logoutAll(), true)}>Sign out all</ThemesButton></AlertDialog.Action>
          </Flex>
        </AlertDialog.Content>
      </AlertDialog.Root>
    </Group>
  );
}
