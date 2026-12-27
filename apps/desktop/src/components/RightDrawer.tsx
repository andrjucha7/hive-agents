import { Badge, Box, Button, Callout, Card, Code, Flex, IconButton, ScrollArea, Tabs, Text, TextField } from "@radix-ui/themes";
import { Files } from "./Files";
import { RoundSection } from "./RoundSection";
import type { Subscribe } from "./PermissionsSettings";
import { gitPath } from "./EditorModel";
import { useEffect, useState, type ReactNode } from "react";
import { GitBranch, RefreshCw, ExternalLink, CheckCircle2, Bug, X } from "lucide-react";
import { GitDiffPayload, HivedClient, Session, SliceOverview } from "../api";

interface RightDrawerProps {
  client: HivedClient;
  session: Pick<Session, "id" | "worktree"> & Partial<Pick<Session, "project" | "role">>;
  /** The live events of the session's machine. */
  subscribe?: Subscribe;
  workspacePath?: string;
  sliceInfo?: SliceOverview;
  onClose: () => void;
  onRefresh: () => void;
  /** Open a file in the editor; `diff` opens it against HEAD. */
  onOpen?: (path: string, diff?: boolean) => void;
  /** Set when the folder is not added to Hive: the drawer then shows its names only. */
  addFolder?: () => void;
  /** Set for a shell, whose folder can change: reads it again before a refresh. */
  ask?: () => Promise<void>;
  /** What to know about the folder. */
  note?: string;
}

function DrawerButton({ title, onClick, children }: { title: string; onClick: () => void; children: ReactNode }) {
  return (
    <IconButton size="1" variant="ghost" color="gray" className="m-0" title={title} onClick={onClick}>
      {children}
    </IconButton>
  );
}

/** One tab's content. It scrolls down only: a long name is cut, not the width of the drawer. */
function Pane({ value, children }: { value: string; children: ReactNode }) {
  return (
    <Tabs.Content value={value} className="min-h-0 flex-1">
      <ScrollArea scrollbars="vertical" className="[&>.rt-ScrollAreaViewport>*]:w-full">
        <Box p="3">{children}</Box>
      </ScrollArea>
    </Tabs.Content>
  );
}

function Message({ color, children }: { color: "green" | "red"; children: ReactNode }) {
  return (
    <Callout.Root size="1" color={color}>
      <Callout.Text size="1" className="min-w-0 wrap-anywhere">{children}</Callout.Text>
    </Callout.Root>
  );
}

const lineColor = (line: string) =>
  line.startsWith("+") && !line.startsWith("+++") ? "green"
    : line.startsWith("-") && !line.startsWith("---") ? "red"
      : line.startsWith("@@") ? "amber" : "gray";

const TOLD_NOBODY = "Hive on this machine is older than the app, so the Queen has no message. Update Hive, or tell the Queen in her chat.";

export function RightDrawer({
  client,
  session,
  subscribe,
  workspacePath,
  sliceInfo,
  onClose,
  onRefresh,
  onOpen,
  addFolder,
  ask,
  note,
}: RightDrawerProps) {
  const [revision, setRevision] = useState(0);
  const reload = () => (ask ? ask() : Promise.resolve()).then(() => setRevision((v) => v + 1));
  const [pane, setPane] = useState("files");
  const [diff, setDiff] = useState<GitDiffPayload | null>(null);
  const [loading, setLoading] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const [bugText, setBugText] = useState("");
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);

  // Not the changes of the folder before.
  useEffect(() => setDiff(null), [session.id, session.worktree]);
  useEffect(() => {
    if (pane !== "changes") return;
    let live = true;
    setLoading(true);
    setErr(null);
    (workspacePath ? client.getGitDiff(session.worktree) : client.getSessionDiff(session.id))
      .then((res) => { if (live) setDiff(res); }, (e) => { if (live) setErr(e instanceof Error ? e.message : String(e)); })
      .finally(() => { if (live) setLoading(false); });
    return () => { live = false; };
  }, [client.baseUrl, session.id, pane, workspacePath, session.worktree, revision]);

  /** Runs a command of the founder and shows what hive says about it. Whether it worked. */
  const run = async (command: (project: string, slice: string) => Promise<{ output?: string }>, silent = TOLD_NOBODY) => {
    if (!sliceInfo || busy) return false;
    setBusy(true);
    setNotice(null);
    setErr(null);
    try {
      const { output } = await command(sliceInfo.project, sliceInfo.slice);
      if (!output && silent === TOLD_NOBODY) throw new Error(silent);
      setNotice(output || silent);
      return true;
    } catch (e) {
      setErr(e instanceof Error ? e.message : String(e));
      return false;
    } finally {
      setBusy(false);
      onRefresh(); // an error can come after a change: a bug is saved without a live Queen
    }
  };
  const handleSignoff = () => run((p, s) => client.signoff(p, s));
  const handleBug = async () => {
    const text = bugText.trim();
    if (text && await run((p, s) => client.submitBug(p, s, text))) setBugText("");
  };
  const handlePreview = (action: "start" | "stop") =>
    run((p, s) => client.previewAction(p, s, action), action === "start" ? "Preview started." : "Preview stopped.");

  const messages = (
    <>
      {notice && <Message color="green">{notice}</Message>}
      {err && <Message color="red">{err}</Message>}
    </>
  );

  return (
    <Tabs.Root
      value={pane}
      onValueChange={setPane}
      className="flex w-[clamp(242px,22vw,330px)] flex-none flex-col overflow-hidden rounded-2xl border border-(--gray-a5) bg-(--color-panel-solid) max-[900px]:fixed max-[900px]:inset-y-2 max-[900px]:right-2 max-[900px]:z-10 max-[900px]:shadow-2xl"
    >
      <Flex align="center" justify="between" px="2" minHeight="49px" flexShrink="0" className="border-b border-(--gray-a5)">
        <Tabs.List size="1" aria-label="Inspector" className="shadow-none">
          <Tabs.Trigger value="files">Files</Tabs.Trigger>
          <Tabs.Trigger value="changes">Changes {diff?.files.length || ""}</Tabs.Trigger>
          {sliceInfo && <Tabs.Trigger value="review">Review</Tabs.Trigger>}
        </Tabs.List>
        <DrawerButton title="Close drawer" onClick={onClose}><X size={15} /></DrawerButton>
      </Flex>
      <Pane value="files">
        <Flex align="center" justify="between" gap="2" mb="3">
          <Text size="1" color="gray" truncate title={session.worktree}>{session.worktree}</Text>
          <DrawerButton title="Refresh files" onClick={() => void reload()}><RefreshCw size={14} /></DrawerButton>
        </Flex>
        {note && <Text as="p" size="1" color="amber" mb="3" className="wrap-anywhere">{note}</Text>}
        {addFolder && (
          <Flex direction="column" align="start" gap="2" mb="3">
            <Text size="1" color="gray">This folder is not in Hive yet. You can open and change files after you add this folder.</Text>
            <Button size="1" variant="soft" onClick={addFolder}>Add folder</Button>
          </Flex>
        )}
        <Files
          key={`${revision} ${session.id} ${session.worktree}`}
          root={addFolder && session.worktree}
          url={client.baseUrl}
          id={session.id}
          workspace={!!workspacePath}
          path={workspacePath ? session.worktree.slice(workspacePath.length).replace(/^\/+/, "") : ""}
          onOpen={onOpen}
        />
      </Pane>
      <Pane value="changes">
        <Flex direction="column" gap="3">
          <Flex align="center" gap="2">
            <GitBranch size={14} className="shrink-0 text-(--accent-11)" />
            <Text size="1" weight="medium" truncate>{diff?.branch ?? "workspace"}</Text>
            {diff?.head && <Code size="1" color="gray" variant="ghost">{diff.head}</Code>}
            <Box flexGrow="1" />
            <DrawerButton title="Refresh diff" onClick={() => void reload()}>
              <RefreshCw size={14} className={loading ? "animate-spin" : ""} />
            </DrawerButton>
          </Flex>
          {note && <Text as="p" size="1" color="amber" className="wrap-anywhere">{note}</Text>}
          {messages}
          <Flex direction="column" gap="1">
            <Text size="1" weight="medium" color="gray">Changed files ({diff?.files.length ?? 0})</Text>
            {!diff ? (
              <Text size="1">{loading ? "Loading changes…" : "Diff unavailable"}</Text>
            ) : diff.files.length === 0 ? (
              <Text size="1" color="gray">Working tree clean.</Text>
            ) : (
              diff.files.map((f) => (
                <Flex key={f.path} align="center" gap="2">
                  <Button
                    size="1"
                    variant="ghost"
                    color="gray"
                    highContrast
                    className="m-0 min-w-0 flex-1 justify-start"
                    title={onOpen ? `Open ${f.path} as a diff` : f.path}
                    disabled={!onOpen || !!workspacePath || f.status.includes("D") || f.path.endsWith("/")}
                    onClick={() => onOpen?.(gitPath(f.path), true)}
                  >
                    <Text truncate>{f.path}</Text>
                  </Button>
                  <Code size="1" variant="ghost" color="green">+{f.added}</Code>
                  <Code size="1" variant="ghost" color="red">-{f.deleted}</Code>
                </Flex>
              ))
            )}
          </Flex>
          {diff?.diff && (
            <Flex direction="column" gap="1">
              <Text size="1" weight="medium" color="gray">Diff {diff.truncated ? "(truncated)" : ""}</Text>
              <ScrollArea scrollbars="horizontal" className="rounded-(--radius-3) bg-(--gray-a2)">
                <Box asChild p="2">
                  <pre>
                    {diff.diff.split("\n").map((line, i) => (
                      <Text key={i} as="div" size="1" color={lineColor(line)}>{line}</Text>
                    ))}
                  </pre>
                </Box>
              </ScrollArea>
            </Flex>
          )}
        </Flex>
      </Pane>
      <Pane value="review">
        <Flex direction="column" gap="3">
          {messages}
          {sliceInfo && (
            <Card size="1">
              <Flex direction="column" gap="3">
                <Flex align="center" justify="between" gap="2">
                  <Text size="1" weight="medium" truncate>Slice: {sliceInfo.slice}</Text>
                  <Badge color="gray">{sliceInfo.status}</Badge>
                </Flex>
                <Flex wrap="wrap" gap="2">
                  {sliceInfo.preview_url && (
                    <Button asChild size="1" variant="soft">
                      <a href={sliceInfo.preview_url} target="_blank" rel="noreferrer">
                        <ExternalLink size={12} /> Open Preview
                      </a>
                    </Button>
                  )}
                  <Button size="1" variant="soft" color="gray" disabled={busy} onClick={() => void handlePreview("start")}>Start Preview</Button>
                  <Button size="1" variant="soft" color="gray" disabled={busy} onClick={() => void handlePreview("stop")}>Stop Preview</Button>
                </Flex>
                <Button size="2" variant="soft" color="green" disabled={busy} onClick={() => void handleSignoff()}>
                  <CheckCircle2 size={14} />
                  {sliceInfo.founder_signed_off ? "Signed off ✓" : "Approve / Sign-off"}
                </Button>
                {sliceInfo.founder_signed_off_old && <Text size="1" color="gray">Signed off for an older version</Text>}
                <Flex gap="2">
                  <TextField.Root
                    size="1"
                    value={bugText}
                    onChange={(e) => setBugText(e.target.value)}
                    maxLength={8000}
                    placeholder="Report bug on preview..."
                    className="min-w-0 flex-1"
                  />
                  <Button size="1" variant="soft" color="red" disabled={busy} onClick={() => void handleBug()}>
                    <Bug size={12} /> Bug
                  </Button>
                </Flex>
              </Flex>
            </Card>
          )}
        </Flex>
      </Pane>
      {session.project && session.role !== "chat" && (
        <Box p="2" flexShrink="0" maxHeight="45%" overflowY="auto" className="border-t border-(--gray-a5)">
          <RoundSection client={client} project={session.project} subscribe={subscribe} />
        </Box>
      )}
    </Tabs.Root>
  );
}
