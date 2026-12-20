import {
  $,
  setStatus,
  api,
  errorMessage,
  isCancelled,
  confirmDialog,
  setFieldError,
  clearFormErrors,
  reportFormErrors,
  showFormAlert,
  initErrorClearing,
  setButtonBusy,
} from "./api.js";
import { addRuleRow, collectRules, fillRules, snapshotRules } from "./permissions.js";

const SCOPE_NEW_HINT =
  "Project saves under the project's .agents/mcp directory. Global saves under ~/.agents/mcp.";

let hooks = null;
let selectedMcp = null;
let savedMcp = null;
let seq = 0;
let applying = false;
let baseline = "";

function setMcpMode(name, origin) {
  $("mcp-title").textContent = name ? `Edit MCP server "${name}"` : "New MCP server";
  $("mcp-mode").textContent = name ? "MCP servers · Editing" : "MCP servers · Creating";
  $("mcp-name").readOnly = Boolean(name);
  $("delete-mcp").hidden = !name;
  const scope = $("mcp-scope");
  if (name) {
    const resolved = origin === "global" ? "global" : "project";
    scope.value = resolved;
    scope.disabled = true;
    scope.setAttribute("aria-describedby", "mcp-scope-hint");
    $("mcp-scope-hint").textContent =
      "Scope is fixed for an existing server (" +
      (resolved === "global" ? "Global: ~/.agents/mcp" : "Project: .agents/mcp in this project") +
      "). To use the other scope, create a new server with a different name.";
  } else {
    scope.disabled = false;
    scope.value = "project";
    $("mcp-scope-hint").textContent = SCOPE_NEW_HINT;
  }
}

function parseEnv(text) {
  const env = {};
  const errors = [];
  const lines = text.split(/\r?\n/);
  lines.forEach((line, index) => {
    if (line.trim() === "") return;
    const eq = line.indexOf("=");
    if (eq <= 0) {
      errors.push("Line " + (index + 1) + ": expected KEY=VALUE.");
      return;
    }
    const key = line.slice(0, eq).trim();
    if (!key) {
      errors.push("Line " + (index + 1) + ": key must not be empty.");
      return;
    }
    env[key] = line.slice(eq + 1);
  });
  return { env, errors };
}

function parseArgs(text) {
  return text
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter(Boolean);
}

function collectMcp() {
  const { env } = parseEnv($("mcp-env").value);
  const { rules } = collectRules("mcp-rules");
  return {
    command: $("mcp-command").value.trim(),
    args: parseArgs($("mcp-args").value),
    env,
    permissions: rules,
    scope: $("mcp-scope").value,
  };
}

function snapshot() {
  return JSON.stringify({
    fields: collectMcp(),
    scope: $("mcp-scope").value,
    ruleRows: snapshotRules("mcp-rules"),
  });
}

function nameProblem(name) {
  if (name.length > 64) return "Use at most 64 characters.";
  if (name === "." || name === "..") return "This name is reserved.";
  if (!/^[A-Za-z0-9_.-]+$/.test(name)) {
    return "Use only ASCII letters, digits, '-', '_', and '.'.";
  }
  return null;
}

function fillMcp(server) {
  const form = $("mcp-form");
  form.reset();
  $("mcp-name").value = server.name;
  setMcpMode(server.name, server.origin);
  $("mcp-command").value = server.command || "";
  $("mcp-args").value = (server.args || []).join("\n");
  $("mcp-env").value = Object.entries(server.env || {})
    .map(([key, value]) => key + "=" + value)
    .join("\n");
  fillRules("mcp-rules", server.permissions || [], true);
}

function startNew() {
  seq++;
  selectedMcp = null;
  savedMcp = null;
  applying = false;
  const form = $("mcp-form");
  form.reset();
  fillRules("mcp-rules", [], true);
  setMcpMode(null, "project");
  clearFormErrors(form);
  baseline = snapshot();
}

async function open(name) {
  const mySeq = ++seq;
  const response = await api("/api/mcp/" + encodeURIComponent(name));
  if (mySeq !== seq) return false;
  if (isCancelled(response)) {
    setStatus("Request cancelled.");
    return false;
  }
  if (!response.ok) {
    setStatus(await errorMessage(response), true);
    return false;
  }
  const server = await response.json();
  if (mySeq !== seq) return false;
  applying = true;
  fillMcp(server);
  selectedMcp = server.name;
  savedMcp = server;
  clearFormErrors($("mcp-form"));
  baseline = snapshot();
  applying = false;
  return true;
}

async function saveMcp(event) {
  event.preventDefault();
  const form = $("mcp-form");
  clearFormErrors(form);
  const nameInput = $("mcp-name");
  const commandInput = $("mcp-command");
  const envInput = $("mcp-env");
  const editingName = selectedMcp;
  const name = editingName || nameInput.value.trim();
  const errors = [];
  if (!name) errors.push({ field: nameInput, message: "Enter an MCP server name." });
  else {
    const problem = nameProblem(name);
    if (problem && !editingName) errors.push({ field: nameInput, message: problem });
  }
  if (!$("mcp-command").value.trim()) {
    errors.push({ field: commandInput, message: "Enter the server command." });
  }
  const { blanks } = collectRules("mcp-rules");
  for (const blank of blanks) errors.push(blank);
  const { errors: envErrors } = parseEnv(envInput.value);
  if (envErrors.length) {
    errors.push({ field: envInput, message: envErrors.join(" ") });
  }
  if (errors.length) {
    reportFormErrors(form, errors, "Check the form to save this MCP server.");
    return;
  }
  const body = collectMcp();
  const saveButton = $("save-mcp");
  const deleteButton = $("delete-mcp");
  setButtonBusy(saveButton, true, "Saving…");
  deleteButton.disabled = true;
  let response;
  try {
    response = await api("/api/mcp/" + encodeURIComponent(name), {
      method: "PUT",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body),
    });
  } catch (error) {
    setButtonBusy(saveButton, false);
    deleteButton.disabled = false;
    const box = showFormAlert(
      form,
      "Could not save MCP server.",
      error instanceof Error ? error.message : String(error)
    );
    box.focus();
    return;
  }
  setButtonBusy(saveButton, false);
  deleteButton.disabled = false;
  if (isCancelled(response)) {
    setStatus("Save cancelled; no changes were written.");
    return;
  }
  if (!response.ok) {
    const box = showFormAlert(
      form,
      editingName ? `Could not save MCP server "${name}".` : "Could not create MCP server.",
      await errorMessage(response)
    );
    box.focus();
    return;
  }
  const saved = await response.json();
  applying = true;
  fillMcp(saved);
  selectedMcp = saved.name;
  savedMcp = saved;
  clearFormErrors(form);
  baseline = snapshot();
  applying = false;
  setStatus(`Saved MCP server "${saved.name}".`);
  if (hooks && hooks.onSaved) await hooks.onSaved(saved.name);
}

async function deleteMcp() {
  const name = selectedMcp;
  if (!name) {
    setFieldError($("mcp-name"), "Select an MCP server to delete.");
    return;
  }
  const scope = $("mcp-scope").value === "global" ? "global" : "project";
  const ok = await confirmDialog({
    title: `Delete MCP server "${name}"?`,
    message: `This removes the ${scope} manifest for "${name}" from disk. It does not stop a running server. This action cannot be undone.`,
    confirmLabel: "Delete MCP server",
    cancelLabel: "Cancel",
    danger: true,
  });
  if (!ok) return;
  const form = $("mcp-form");
  const deleteButton = $("delete-mcp");
  const saveButton = $("save-mcp");
  setButtonBusy(deleteButton, true, "Deleting…");
  saveButton.disabled = true;
  let response;
  try {
    response = await api("/api/mcp/" + encodeURIComponent(name), {
      method: "DELETE",
    });
  } catch (error) {
    setButtonBusy(deleteButton, false);
    saveButton.disabled = false;
    const box = showFormAlert(
      form,
      `Could not delete MCP server "${name}".`,
      error instanceof Error ? error.message : String(error)
    );
    box.focus();
    return;
  }
  setButtonBusy(deleteButton, false);
  saveButton.disabled = false;
  if (isCancelled(response)) {
    setStatus("Delete cancelled.");
    return;
  }
  if (!response.ok) {
    const box = showFormAlert(
      form,
      `Could not delete MCP server "${name}".`,
      await errorMessage(response)
    );
    box.focus();
    return;
  }
  setStatus(`Deleted MCP server "${name}".`);
  if (hooks && hooks.onDeleted) await hooks.onDeleted(name);
}

function discard() {
  if (!savedMcp) {
    startNew();
    return;
  }
  applying = true;
  fillMcp(savedMcp);
  selectedMcp = savedMcp.name;
  clearFormErrors($("mcp-form"));
  baseline = snapshot();
  applying = false;
}

function isDirty() {
  if (applying) return false;
  return snapshot() !== baseline;
}

function describeDirty() {
  return selectedMcp ? `MCP server "${selectedMcp}"` : "the new MCP server form";
}

function describe(item) {
  return item.origin === "global" ? "Global scope" : "Project scope";
}

function focusFirstField() {
  $("mcp-name").focus();
}

async function loadList() {
  let response;
  try {
    response = await api("/api/mcp");
  } catch (error) {
    return { ok: false, message: error instanceof Error ? error.message : String(error) };
  }
  if (isCancelled(response)) {
    return {
      ok: false,
      cancelled: true,
      message: "Loading stopped because no access token was entered.",
    };
  }
  if (!response.ok) return { ok: false, message: await errorMessage(response) };
  return { ok: true, items: await response.json() };
}

export function init(handlers) {
  hooks = handlers;
  const form = $("mcp-form");
  initErrorClearing(form);
  form.addEventListener("submit", saveMcp);
  $("delete-mcp").addEventListener("click", deleteMcp);
  $("add-mcp-rule").addEventListener("click", () => {
    const row = addRuleRow("mcp-rules", null, true);
    const first = row.querySelector(".rule-kind");
    if (first) first.focus();
  });
  startNew();
}

export {
  loadList,
  startNew,
  open,
  discard,
  isDirty,
  describeDirty,
  describe,
  focusFirstField,
};
