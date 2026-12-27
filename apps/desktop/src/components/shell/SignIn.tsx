import { Button, Callout, Card, Code, Flex, IconButton, Separator, Strong, Text } from "@radix-ui/themes";
import { KeyRound, X } from "lucide-react";
import { ACCESS_ENDED, SERVICE_TOKEN_REFUSED, type AuthMe, type HostConfig } from "../../api";

export function NoticeBanner({ notice, dismiss }: { notice: string; dismiss: () => void }) {
  return (
    <Callout.Root size="1" mb="2" className="shrink-0 grid-cols-[1fr_auto] items-center justify-normal">
      <Callout.Text className="col-start-1 min-w-0 wrap-anywhere">{notice}</Callout.Text>
      <IconButton size="1" variant="ghost" onClick={dismiss} title="Dismiss" aria-label="Dismiss" className="col-start-2">
        <X size={14} />
      </IconButton>
    </Callout.Root>
  );
}

/** Tells that the sign-in to a machine that is not on screen has ended. */
export function SignInEndedBanner({ label, signIn, dismiss }: { label: string; signIn: () => void; dismiss: () => void }) {
  return (
    <Callout.Root size="1" mb="2" color="gray" className="shrink-0 grid-cols-[1fr_auto_auto] items-center justify-normal">
      <Callout.Text className="col-start-1 min-w-0 wrap-anywhere">Your sign-in to {label} has ended.</Callout.Text>
      <Button size="1" variant="soft" onClick={signIn} className="col-start-2">Sign in</Button>
      <IconButton size="1" variant="ghost" onClick={dismiss} title="Dismiss" aria-label="Dismiss" className="col-start-3">
        <X size={14} />
      </IconButton>
    </Callout.Root>
  );
}

/** Tells that Cloudflare Access lets the app no longer through to these machines. */
export function AccessBanner({ desktop, labels, reload, openSecurity }: { desktop: boolean; labels: string[]; reload: () => void; openSecurity: () => void }) {
  return (
    <Callout.Root size="1" mb="2" color="gray" className="shrink-0 grid-cols-[1fr_auto] items-center justify-normal">
      <Callout.Text className="col-start-1 min-w-0 wrap-anywhere">
        {desktop ? `${labels.join(", ")}: ${SERVICE_TOKEN_REFUSED}`
          : `${ACCESS_ENDED} Drafts and tabs are kept. To keep unsaved file edits too, sign in in another browser tab instead.`}
      </Callout.Text>
      <Button size="1" variant="soft" onClick={desktop ? openSecurity : reload} className="col-start-2">{desktop ? "Open Settings" : "Reload"}</Button>
    </Callout.Root>
  );
}

/** Asks to let the desktop app in, for the code in its sign-in link. */
export function ApproveBanner({ code, approve }: { code: string; approve: () => void }) {
  return (
    <Callout.Root size="1" mb="2" color="green" className="shrink-0 grid-cols-[1fr_auto] items-center justify-normal">
      <Callout.Text className="col-start-1 min-w-0">
        Approve desktop app sign-in for code <Strong>{code}</Strong>?
      </Callout.Text>
      <Button size="1" onClick={approve} className="col-start-2">Approve Desktop App</Button>
    </Callout.Root>
  );
}

export function SignInCard({ host, auth, ended, deviceCode, desktop, viaBrowser, withPasskey, registerPasskey }: {
  host: HostConfig;
  auth: AuthMe | null;
  /** The app was signed in to it until now. */
  ended?: boolean;
  /** The browser sign-in of this machine that waits for its approval. */
  deviceCode: { code: string; verify_url: string } | null;
  /** The desktop app has no passkeys of its own: it signs in through the browser only. */
  desktop: boolean;
  viaBrowser: () => void;
  withPasskey: () => void;
  registerPasskey: () => void;
}) {
  return (
    <Flex flexGrow="1" align="center" justify="center" p="5">
      <Card size="3" className="w-full max-w-md">
        <Flex direction="column" gap="4">
          <Flex align="center" gap="2">
            <Text color="amber" asChild><KeyRound size={16} /></Text>
            <Text size="3" weight="bold">Sign in — {host.label}</Text>
          </Flex>
          {ended && <Text as="p" size="2">Your sign-in to {host.label} has ended. Your drafts and tabs are kept.</Text>}
          <Text as="p" size="1" color="gray">
            Relying Party: <Code>{auth?.rp_id}</Code> · <Code>{host.url}</Code>
          </Text>
          <Flex wrap="wrap" gap="2">
            {desktop ? (
              <Button onClick={viaBrowser}>Sign in via Browser (Touch ID)</Button>
            ) : (
              <>
                {(auth?.passkey_count ?? 0) > 0 && <Button onClick={withPasskey}>Sign in with Passkey</Button>}
                <Button variant="surface" color="gray" onClick={registerPasskey}>Register New Passkey</Button>
                <Button variant="surface" onClick={viaBrowser}>Sign in via Browser (Touch ID)</Button>
              </>
            )}
          </Flex>
          {deviceCode && (
            <>
              <Separator size="4" />
              <Text as="p" size="1">Open in Safari/Chrome and approve with Touch ID:</Text>
              <Code size="1" color="gray" className="block overflow-x-auto whitespace-pre p-2" asChild>
                <pre>{deviceCode.verify_url}</pre>
              </Code>
              <Text as="p" size="1" color="gray">
                Code: <Strong>{deviceCode.code}</Strong> — waiting…
              </Text>
            </>
          )}
        </Flex>
      </Card>
    </Flex>
  );
}
