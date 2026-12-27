import { renderToStaticMarkup } from "react-dom/server";
import { expect, it } from "vitest";
import { NewChat } from "./NewChat";
import { SettingsPage } from "./SettingsPage";

it("opens a navigable settings page rather than the old token modal", () => {
  const html = renderToStaticMarkup(
    <SettingsPage
      machines={[
        {
          host: { id: "local", url: "http://localhost", label: "Local" },
          snippets: [],
          dashboard: null,
          connected: false,
          error: null,
        },
      ]}
      initial="local"
      close={() => {}}
      refresh={async () => {}}
      prefs={{ resume: true, showFiles: true, compact: false }}
      change={() => {}}
    />,
  );
  for (const label of [
    "General",
    "Appearance",
    "Machines",
    "Hive roles",
    "Resources",
    "MCP servers",
    "Skills",
    "Security",
    "Show Files &amp; Changes on launch",
  ])
    expect(html).toContain(label);
  expect(html).not.toContain("Client secret");
});

it("offers a composer and inspector before a session exists", () => {
  const html = renderToStaticMarkup(
    <NewChat
      host={{ id: "local", url: "http://localhost", label: "Local" }}
      folders={[{ id: "one", path: "/demo", name: "Demo", created_at: 0, repos: [] }]}
      connected={true}
      open={true}
      toggle={() => {}}
      select={() => {}}
      add={() => {}}
      terminal={() => {}}
      start={() => {}}
      draft=""
      setDraft={() => {}}
      busy={false}
      palette={() => {}}
    />,
  );
  expect(html).toContain("<textarea");
  expect(html).toContain("Start chat");
  expect(html).toContain("Files");
  expect(html).toContain("Changes");
  expect(html).toContain("/demo");
});
