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
`Authorization` header, as the bare token or as `Bearer <token>`. When a request
returns 401, the page opens an in-page token dialog. Cancel stops that request
and leaves the page usable. A submitted token is kept in this tab's
`sessionStorage` only, sent in the `Authorization` header, and the original
request is retried at most once. A rejected token is removed so the dialog does
not open in a loop. If the variable is not set, no token is checked. A token is
recommended on shared machines.

If you are changing the dashboard, keep browser code in the feature modules under
`crates/web/src/static/`: shared HTTP helpers, status, dialogs and form errors in
`api.js`, navigation state in `app.js`, editors in `agents.js`, `workflows.js`,
`mcp.js`, and `metadata.js`, shared permission rows in `permissions.js`, and pure
metadata format detection/conversion in `metadata_format.js`. Focused CSS files
live under `styles/`. The Rust server embeds each file, so the binary remains
self-contained.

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
  - API metadata lists configured provider names separately from saved metadata. Use “Add configured provider” to add a provider from `config.json` to `api.json` without copying credentials. “Fetch model IDs” calls the existing model-discovery endpoint for the selected configured provider; choosing a result fills the metadata model ID, then “Save model” and “Save metadata” are still required to persist it. To copy effort levels from another metadata entry, use “Copy capability from another model.”
  - `PUT /api/metadata` saves a JSON object as `$HOME/.agents/api.json`; invalid JSON and non-object roots are rejected. The editor contains capability metadata, not provider credentials. The dashboard presents provider/model forms with effort checkboxes and an advanced JSON escape hatch; both the direct provider map and older wrapped `{"providers": ...}` format are supported. Format changes use an explicit conversion dialog with a result preview, warnings and cancel; converting updates the form only until Save metadata, preserves unknown fields, and stores the file unchanged until saved.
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

The page has a compact header with a polite status region and an error alert
region, a primary navigation bar with four sections (Agents, Workflows, MCP
servers, API metadata), a resource list for the current section, and one editor
workspace. The selected section and selected resource use `aria-current` and a
visible marker. The editor heading and eyebrow state whether the user is
creating a new item or editing an existing one. An empty list shows a distinct
empty state; loading and request errors are shown in the list region with a
Retry button.

On narrow screens one region is shown at a time. A Back to list button in the
editor returns to the list and restores focus to the selected item or the New
button. API metadata is a singleton section with no resource list.

Every editor form has visible labels, hints, inline validation errors, and an
error summary with links to invalid fields when more than one field fails.
Local checks give fast feedback, while the Rust API remains authoritative.
Failed saves keep the entered values. Save buttons show a busy state and
disable duplicate submissions. Delete actions use an in-page confirmation
dialog whose default focus is Cancel; Escape cancels, focus is contained, and
focus returns to the opener. After deletion the page selects the first remaining
item or shows the empty state with the create form.

If the current form has unsaved edits, switching section, selecting another
item, starting a new item or reloading metadata opens a discard dialog that
names the item. Confirming discards the edits back to the saved state (or empty
create form); Cancel keeps them. Closing or reloading the browser tab also
warns when the current form is dirty. There is no autosave.

### Agents

The agent editor covers name, description, provider, model, system prompt,
thinking, thinking effort and permissions. Blank thinking/effort values inherit
from the parent; the hint notes that provider and model support varies. Model
lists load from the selected provider and show loading, error with Retry, empty,
and saved-model-not-listed states. Late model responses for an old provider
cannot replace the current provider's choices. Permission rows have per-row
Kind, Pattern and Decision labels, numbered Remove buttons, first-match order
explanation, and a note that no rules means no restriction, not deny-all. A
blank pattern blocks save with an inline error on that row. Removing a row keeps
the order of the remaining rules and renumbers their labels.

### Workflows

The workflow editor stores name, description and steps. It explains that steps
are stored as configuration and are not executed by the dashboard. Steps are
one command per line; blank lines are ignored, and other lines are stored
exactly as written (leading and trailing whitespace is preserved). An empty
step list shows an inline error and keeps the entered text. Workflow names
cannot be changed after creation.

### MCP servers

The MCP editor covers name, project/global scope, command, arguments,
environment and deny/ask-only permissions. For a new server, Project saves
under the project's `.agents/mcp` directory and Global saves under
`~/.agents/mcp`. For an existing server the scope control is fixed and
explains that it cannot be changed. Environment lines use `KEY=VALUE`; text
after the first `=` is preserved, and errors identify the line number without
echoing values. A value of `***` is a masked stored secret: saving keeps the
stored value rather than writing literal stars. The dashboard never launches
the command.

### API metadata

The metadata editor edits capability metadata only and never shows provider
credentials. It lists providers and models with labeled controls and empty
states, a model ID field, an optional documentation URL validated as an
`http://` or `https://` URL, and visible effort checkboxes. Configured provider
names are loaded from the harness credential config without returning keys;
“Add configured provider” adds the selected name to the metadata form only.
“Fetch model IDs from configured provider” uses the configured provider's model
endpoint and offers returned IDs to fill the model ID field. Fetching does not
create metadata by itself; use Save model and Save metadata. “Copy capability
from another model” copies the selected source model's effort levels and
optional documentation URL into the destination form. Provider/model changes
update the form until Save metadata writes `api.json`. The current document
format is detected: a document whose root has only the key
"providers" with an object value is treated as wrapped; otherwise it is a
direct provider map. Convert format opens a dialog that shows the source and
target format, a JSON result preview, and warnings; Cancel leaves the document
unchanged, and Convert updates the form only. Reload from disk warns before it
discards dirty edits. Advanced JSON is visually secondary; Apply JSON updates
the form only and invalid JSON leaves the last valid structured form intact,
while Save metadata writes the file and requires Advanced JSON edits to be
applied first.

Permission sections in these editors configure stored definitions and
manifests. They are not a view of current live session permissions.

## Scope limits

The dashboard does not run model turns, edit provider keys, change live
permissions, allow remote access without the flag, or run shell commands.
