# Web dashboard

The dashboard is a local web page for the files the harness keeps on disk:
agent JSON files, workflow TOML files, and MCP manifests. It is a tool for the
human user. It is not a model tool and it does not change permissions.

## Start and stop

```sh
my-rust-harness --web
my-rust-harness --web --web-port 9000
```

The default port is `8787`. On start the program prints one line:

```
web dashboard: http://127.0.0.1:8787
```

Then it opens the system browser at that URL. It does not open a chat session
and does not read or write the database. Press Ctrl-C to stop the server.

The server binds to `127.0.0.1` only. To bind to `0.0.0.0`, add
`--web-allow-remote`. Remote access sends local files over the network.

## Token

If `HARNESS_WEB_TOKEN` is set, every `/api` request must send it in the
`Authorization` header, as the bare token or as `Bearer <token>`. The page asks
for the token when a request returns 401. If the variable is not set, no token
is checked. A token is recommended on shared machines.

If you are changing the dashboard, keep browser code in the feature modules under
`crates/web/src/static/`: shared HTTP helpers in `api.js`, editors in `agents.js`,
`workflows.js`, `mcp.js`, and `metadata.js`, shared permission rows in
`permissions.js`, and focused CSS files under `styles/`. `app.js` only initializes
modules. The Rust server embeds each file, so the binary remains self-contained.

All endpoints use JSON. Errors have the shape `{ "error": "...", "detail": "..." }`.

- Agents
  - `GET /api/agents` returns names and descriptions.
  - `GET /api/agents/{name}` returns one agent.
  - `PUT /api/agents/{name}` validates and saves an agent.
  - `DELETE /api/agents/{name}` deletes an agent (returns 204).
  - Agent JSON has optional `thinking` (`true`, `false`, or omitted to
    inherit) and `effort` (`none`, `minimal`, `low`, `medium`, `high`, `xhigh`,
    `max`, or omitted to inherit). Provider/model support varies; those strings
    are the harness's common vocabulary, not a promise that every model accepts
    every level. Sub-agents run as the agent use these values; an `effort`
    argument on the subagent call wins.
- Workflows
  - `GET /api/workflows` returns names and descriptions.
  - `GET /api/workflows/{name}` returns JSON; add `?format=toml` for TOML text.
  - `PUT /api/workflows/{name}` creates or updates one (body: `description`
    and `steps`, a list of command strings).
  - `DELETE /api/workflows/{name}` deletes one (returns 204).
- Providers and models
  - `GET /api/providers` lists configured provider names and base URLs (never keys).
  - `GET /api/providers/{name}/models` fetches available models from that provider.
  - `GET /api/metadata` reads `$HOME/.agents/api.json` (returns `{}` if absent).
  - `PUT /api/metadata` saves a JSON object as `$HOME/.agents/api.json`; invalid JSON and non-object roots are rejected. The editor contains capability metadata, not provider credentials. The dashboard presents provider/model forms with effort checkboxes and an advanced JSON escape hatch; both the direct provider map and older wrapped `{"providers": ...}` format are supported.
    The agent editor uses these endpoints to populate its provider and model selections.
- MCP manifests
  - `GET /api/mcp` lists servers from the project and global trees.
  - `GET /api/mcp/{name}` returns the manifest. Env values with secret-like
    key names are masked as `***`.
  - `PUT /api/mcp/{name}` creates or updates one in `project` or `global`
    scope. An env value of `***` keeps the stored value. Only `deny` and `ask`
    rules are accepted.
  - `DELETE /api/mcp/{name}` deletes one (returns 204).

Status codes: 400 for invalid input, 401 for a missing or wrong token, 404 for
a missing item, 500 for unexpected errors.

## The page

The page has three panels: agent list, editor, and a side list of workflows
and MCP servers. The editor switches between the selected item type. The
permission sections show one row per rule with kind, pattern and decision
selections. Clicking a workflow or MCP server opens it in the editor.

## Scope limits

The dashboard does not run model turns, edit provider keys, change live
permissions, allow remote access without the flag, or run shell commands.
