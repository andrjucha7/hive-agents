# MCP config formats of codex, pi and agy

Captured on kvm8 on 2026-12-22 with `codex mcp add`, `pi mcp add` and `agy mcp add` in empty
config directories. The values are made up. The comments and the `projects` table in
`codex.toml` were added by hand, to show that Hive keeps them.

| | codex 0.179.0 | pi 1.9.0 | agy 1.5.30 |
|---|---|---|---|
| File | `~/.codex/config.toml` | `~/.pi/agent/mcp.json` | `.gemini/config/mcp_config.json` in `~/snap/antigravity-cli/common` (snap) or `~` |
| Value from env, stdio | `env_vars = ["KEY"]`, same name only | `"env": {"KEY": "${VAR}"}` | no `${VAR}`; a server inherits agy's own env |
| Value from env, HTTP | `env_http_headers = { Header = "VAR" }` | `"headers": {"Header": "${VAR}"}` | none: the value must be in the file |
| Tool deny | `disabled_tools` | `toolExposure: hidden` (a second `--exclude-tools` replaces the first) | `disabledTools`, `permissions.deny` |
| Tool allow | `tools.<tool>.approval_mode = "approve"` | always allowed | `permissions.allow` with `mcp(server/tool)` |
| Tool ask | `codex exec` cancels the call | none | none in print mode |
| SSE | no | no | no |

`agy --settings` rejects `mcpServers`. It takes `permissions`, but a list there replaces the
same list of the user's own settings, so Hive passes both together. agy and pi keep fields
they do not know, such as the `_hive` marker, when they rewrite their file.
