import { Box, Button, Callout, Flex, IconButton, Text, TextField } from "@radix-ui/themes";
import { useEffect, useState } from "react";
import { FileCode, Folder, ChevronRight, ChevronDown, FilePlus, FolderPlus, Pencil, Trash2 } from "lucide-react";
import { HivedClient } from "../api";

/** An open name field: a new file or folder in `dir`, or a rename of `target`. */
type Edit = { kind: "file" | "dir"; dir: string } | { kind: "rename"; target: string };

export function Files({
  url,
  id,
  path = "",
  workspace = false,
  onOpen,
  nested = false,
  root,
}: {
  url: string;
  id: string;
  path?: string;
  workspace?: boolean;
  onOpen?: (path: string) => void;
  nested?: boolean;
  /** The path of a folder that is not added: it shows names only, and nothing opens or changes. */
  root?: string;
}) {
  const [result, setResult] = useState<{ entries: { name: string; directory: boolean; link?: boolean }[]; truncated?: boolean }>();
  const [open, setOpen] = useState<Record<string, boolean>>({});
  const [error, setError] = useState("");
  const [rev, setRev] = useState(0);
  const [edit, setEdit] = useState<Edit>();
  const [confirm, setConfirm] = useState<{ path: string; directory: boolean }>();
  const [opError, setOpError] = useState("");
  useEffect(() => {
    let live = true;
    const client = new HivedClient(url);
    (root === undefined ? client.listFiles(id, path, workspace)
      : client.browseFolder(path ? `${root.replace(/\/$/, "")}/${path}` : root, { files: true, hidden: true }))
      .then((data) => {
        if (live) setResult(data);
      })
      .catch((e) => {
        if (live) setError(String(e));
      });
    return () => {
      live = false;
    };
  }, [url, id, path, workspace, root, rev]);

  const run = async (op: "create" | "rename" | "delete", body: object) => {
    setEdit(undefined);
    setConfirm(undefined);
    try {
      await new HivedClient(url).fsOp(id, workspace, op, body);
      setOpError("");
    } catch (e) {
      setOpError(e instanceof Error ? e.message : String(e));
    }
    setRev((v) => v + 1);
  };
  const submit = (name: string) => {
    if (!edit || !name.trim()) return setEdit(undefined);
    if (edit.kind === "rename") {
      const parent = edit.target.includes("/") ? edit.target.slice(0, edit.target.lastIndexOf("/") + 1) : "";
      return run("rename", { from: edit.target, to: parent + name });
    }
    if (edit.dir) setOpen((prev) => ({ ...prev, [edit.dir]: true }));
    return run("create", { path: edit.dir ? `${edit.dir}/${name}` : name, kind: edit.kind });
  };
  const nameField = (initial = "") => (
    <TextField.Root
      size="1"
      autoFocus
      aria-label="Name"
      defaultValue={initial}
      onKeyDown={(e) => {
        if (e.key === "Enter") submit(e.currentTarget.value);
        if (e.key === "Escape") setEdit(undefined);
      }}
      onBlur={() => setEdit(undefined)}
    />
  );
  const action = (label: string, icon: React.ReactNode, onClick: () => void) => (
    <IconButton size="1" variant="ghost" color="gray" className="m-0" aria-label={label} title={label} onClick={onClick}>
      {icon}
    </IconButton>
  );
  const createIn = (dir: string, suffix = "") => (
    <>
      {action(`New file${suffix}`, <FilePlus size={13} />, () => setEdit({ kind: "file", dir }))}
      {action(`New folder${suffix}`, <FolderPlus size={13} />, () => setEdit({ kind: "dir", dir }))}
    </>
  );

  const messages = (
    <>
      {opError && (
        <Callout.Root role="alert" size="1" color="red" my="1">
          <Callout.Text size="1" className="min-w-0 wrap-anywhere">{opError}</Callout.Text>
        </Callout.Root>
      )}
      {confirm && (
        <Flex role="alertdialog" align="center" gap="2" my="1" px="2" py="1" className="rounded-(--radius-3) bg-(--gray-a3)">
          <Text size="1" truncate className="flex-1">Delete {confirm.path}?</Text>
          <Button size="1" variant="ghost" color="red" className="m-0" onClick={() => run("delete", { path: confirm.path, recursive: confirm.directory })}>
            Delete
          </Button>
          <Button size="1" variant="ghost" color="gray" className="m-0" onClick={() => setConfirm(undefined)}>
            Cancel
          </Button>
        </Flex>
      )}
    </>
  );
  const creating = (dir: string) => edit && edit.kind !== "rename" && edit.dir === dir && <Box py="1" pl="5">{nameField()}</Box>;

  if (error) return <Text as="p" size="1" color="red" className="wrap-anywhere">{error}</Text>;
  if (!result) return <Text as="p" size="1" color="gray">Loading folder…</Text>;
  return (
    <div>
      {!nested && root === undefined && <Flex justify="end" gap="1" mb="1">{createIn(path)}</Flex>}
      {messages}
      {!nested && creating(path)}
      {!result.entries.length && <Text as="p" size="1" color="gray">Empty folder</Text>}
      <ul className={nested ? "ml-3 border-l border-(--gray-a5) pl-1" : ""}>
        {result.entries.map(({ name, directory, link }) => {
          const child = path ? `${path}/${name}` : name;
          const expanded = open[child] === true;
          const row = { size: "2", variant: "ghost", color: "gray", highContrast: true, title: child, className: "m-0 min-w-0 flex-1 justify-start px-1 py-1.5 [&>svg]:shrink-0" } as const;
          const tools = root === undefined && (
            <span className="hidden shrink-0 gap-0.5 group-hover:flex group-focus-within:flex">
              {directory && createIn(child, ` in ${name}`)}
              {action(`Rename ${name}`, <Pencil size={13} />, () => setEdit({ kind: "rename", target: child }))}
              {action(`Delete ${name}`, <Trash2 size={13} />, () => setConfirm({ path: child, directory }))}
            </span>
          );
          if (edit?.kind === "rename" && edit.target === child) return <Box key={name} asChild py="1" pl="5"><li>{nameField(name)}</li></Box>;
          return (
            <li key={name}>
              <Flex align="center" className="group">
                {directory && !link ? (
                  <Button {...row} aria-expanded={expanded} onClick={() => setOpen((prev) => ({ ...prev, [child]: !expanded }))}>
                    {expanded ? <ChevronDown size={13} /> : <ChevronRight size={13} />}
                    <Folder size={15} />
                    <Text size="1" truncate>{name}</Text>
                  </Button>
                ) : (
                  <Button {...row} disabled={root !== undefined} onClick={() => onOpen?.(child)}>
                    {directory ? <Folder size={15} /> : <FileCode size={15} />}
                    <Text size="1" truncate>{name}</Text>
                  </Button>
                )}
                {tools}
              </Flex>
              {directory && creating(child)}
              {directory && expanded && <Files key={rev} url={url} id={id} path={child} workspace={workspace} onOpen={onOpen} root={root} nested />}
            </li>
          );
        })}
      </ul>
      {result.truncated && <Text as="p" size="1" color="gray">Only the first {result.entries.length} names show.</Text>}
    </div>
  );
}
