import type { ComponentProps } from "react";
import type { Session } from "../../api";
import { ProviderLogo } from "../Canvas";
import { PaneBar, type SessionActions } from "./PaneBar";
import type { ViewSwitch } from "./ViewSwitch";

/** The bar above a session: what it is, and the buttons that act on it. */
export function SessionHeader({ session, cli, hostLabel, terminalOpen, toggleTerminal, view, stop, drawerOpen, toggleDrawer, turnRuns, ...actions }: Omit<SessionActions, "sleeping" | "turnEnds"> & {
  session: Session;
  /** The CLI of the running turn, else of the session. */
  cli: string;
  hostLabel: string;
  terminalOpen: boolean;
  toggleTerminal: () => void;
  stop: () => void;
  drawerOpen: boolean;
  toggleDrawer: () => void;
  view: ComponentProps<typeof ViewSwitch>;
  turnRuns?: boolean;
}) {
  const name = session.project + (session.slice ? ` / ${session.slice}` : "");
  return (
    <PaneBar logo={<ProviderLogo cli={cli} />} name={name} title={`${name} · ${hostLabel}`} machine={hostLabel} view={view}
      terminal={{ title: "Toggle terminal (⌘J)", pressed: terminalOpen, run: toggleTerminal }}
      stop={{ title: "Stop session", run: stop }} drawer={{ open: drawerOpen, toggle: toggleDrawer }}
      session={{ ...actions, sleeping: session.status === "sleeping", turnEnds: turnRuns && session.role === "chat" && view.shown === "chat" }} />
  );
}
