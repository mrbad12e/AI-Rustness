import { $, setStatus, api, errorMessage, linkList } from "./api.js";
import { addRuleRow, collectRules, fillRules } from "./permissions.js";

let selectedMcp = null;

export async function loadMcp() {
  const response = await api("/api/mcp");
  if (!response.ok) {
    setStatus(await errorMessage(response), true);
    return;
  }
  linkList("mcp-list", await response.json(), selectMcp);
}

export function clearMcpForm() {
  selectedMcp = null;
  $("mcp-title").textContent = "New MCP server";
  $("mcp-form").reset();
  $("mcp-name").readOnly = false;
  $("mcp-scope").value = "project";
  fillRules("mcp-rules", [], true);
}

async function selectMcp(name) {
  const response = await api("/api/mcp/" + encodeURIComponent(name));
  if (!response.ok) {
    setStatus(await errorMessage(response), true);
    return;
  }
  const server = await response.json();
  selectedMcp = server.name;
  $("mcp-title").textContent = "Edit " + server.name;
  $("mcp-name").value = server.name;
  $("mcp-name").readOnly = true;
  $("mcp-scope").value = server.origin || "project";
  $("mcp-command").value = server.command || "";
  $("mcp-args").value = (server.args || []).join("\n");
  $("mcp-env").value = Object.entries(server.env || {}).map(([key, value]) => key + "=" + value).join("\n");
  fillRules("mcp-rules", server.permissions || [], true);
  setStatus("");
}

function parseEnv(text) {
  const env = {};
  for (const line of text.split("\n")) {
    if (!line.trim()) continue;
    const index = line.indexOf("=");
    if (index <= 0) throw new Error("Env line must be KEY=VALUE: " + line);
    env[line.slice(0, index).trim()] = line.slice(index + 1).trim();
  }
  return env;
}

async function saveMcp(event) {
  event.preventDefault();
  const name = selectedMcp || $("mcp-name").value.trim();
  if (!name) {
    setStatus("Name is required.", true);
    return;
  }
  let env;
  try {
    env = parseEnv($("mcp-env").value);
  } catch (error) {
    setStatus(error.message, true);
    return;
  }
  const response = await api("/api/mcp/" + encodeURIComponent(name), {
    method: "PUT",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({
      command: $("mcp-command").value.trim(),
      args: $("mcp-args").value.split("\n").map((line) => line.trim()).filter(Boolean),
      env,
      permissions: collectRules("mcp-rules"),
      scope: $("mcp-scope").value,
    }),
  });
  if (!response.ok) {
    setStatus(await errorMessage(response), true);
    return;
  }
  const saved = await response.json();
  setStatus("Saved MCP server " + saved.name + ".");
  await loadMcp();
  await selectMcp(saved.name);
}

async function deleteMcp() {
  if (!selectedMcp) {
    setStatus("Select an MCP server to delete.", true);
    return;
  }
  if (!confirm("Delete MCP server '" + selectedMcp + "'?")) return;
  const response = await api("/api/mcp/" + encodeURIComponent(selectedMcp), { method: "DELETE" });
  if (!response.ok) {
    setStatus(await errorMessage(response), true);
    return;
  }
  setStatus("Deleted MCP server " + selectedMcp + ".");
  clearMcpForm();
  await loadMcp();
}

export function initMcp() {
  $("new-mcp").addEventListener("click", () => {
    clearMcpForm();
    $("mcp-name").focus();
    setStatus("");
  });
  $("mcp-form").addEventListener("submit", saveMcp);
  $("delete-mcp").addEventListener("click", deleteMcp);
  $("add-mcp-rule").addEventListener("click", () => addRuleRow("mcp-rules", null, true));
}
