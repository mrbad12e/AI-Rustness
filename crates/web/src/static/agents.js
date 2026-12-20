import { $, setStatus, api, errorMessage, showEditor } from "./api.js";
import { addRuleRow, collectRules, fillRules } from "./permissions.js";

let selectedAgent = null;
let providers = [];

export async function loadProviders() {
  const response = await api("/api/providers");
  if (!response.ok) {
    setStatus(await errorMessage(response), true);
    return;
  }
  providers = await response.json();
  const select = $("agent-provider");
  select.textContent = "";
  const blank = document.createElement("option");
  blank.value = "";
  blank.textContent = providers.length ? "Select a provider" : "No providers configured";
  select.appendChild(blank);
  for (const provider of providers) {
    const option = document.createElement("option");
    option.value = provider.name;
    option.textContent = provider.name;
    select.appendChild(option);
  }
  updateModelChoices("");
}

async function updateModelChoices(selected) {
  const select = $("agent-model");
  const provider = $("agent-provider").value;
  select.textContent = "";
  const placeholder = document.createElement("option");
  placeholder.value = "";
  placeholder.textContent = provider ? "Loading models…" : "Select a provider first";
  select.appendChild(placeholder);
  select.disabled = !provider;
  if (!provider) return;
  const response = await api("/api/providers/" + encodeURIComponent(provider) + "/models");
  if (!response.ok) {
    select.options[0].textContent = await errorMessage(response);
    return;
  }
  const models = await response.json();
  select.textContent = "";
  const choose = document.createElement("option");
  choose.value = "";
  choose.textContent = models.length ? "Select a model" : "No models available";
  select.appendChild(choose);
  for (const model of models) {
    const option = document.createElement("option");
    option.value = model.id;
    option.textContent = model.id;
    select.appendChild(option);
  }
  if (selected && !models.some((model) => model.id === selected)) {
    const option = document.createElement("option");
    option.value = selected;
    option.textContent = selected + " (not currently listed)";
    select.appendChild(option);
  }
  select.value = selected || "";
  select.disabled = false;
}

export async function loadAgents() {
  const response = await api("/api/agents");
  if (!response.ok) {
    setStatus(await errorMessage(response), true);
    return;
  }
  const list = $("agent-list");
  const agents = await response.json();
  list.textContent = "";
  if (!agents.length) {
    const item = document.createElement("li");
    item.textContent = "(none)";
    item.className = "empty";
    list.appendChild(item);
  }
  for (const agent of agents) {
    const item = document.createElement("li");
    const button = document.createElement("button");
    button.type = "button";
    button.textContent = agent.name;
    button.title = agent.description || "";
    button.addEventListener("click", () => selectAgent(agent.name));
    item.appendChild(button);
    list.appendChild(item);
  }
}

export function clearAgentForm() {
  selectedAgent = null;
  $("agent-title").textContent = "New agent";
  $("agent-form").reset();
  $("agent-name").readOnly = false;
  $("agent-model").value = "";
  updateModelChoices("");
  $("agent-thinking").value = "";
  $("agent-effort").value = "";
  fillRules("agent-rules", [], false);
}

async function selectAgent(name) {
  const response = await api("/api/agents/" + encodeURIComponent(name));
  if (!response.ok) {
    setStatus(await errorMessage(response), true);
    return;
  }
  const agent = await response.json();
  selectedAgent = agent.name;
  $("agent-title").textContent = "Edit " + agent.name;
  $("agent-name").value = agent.name;
  $("agent-name").readOnly = true;
  $("agent-description").value = agent.description || "";
  $("agent-model").value = agent.model || "";
  $("agent-provider").value = agent.provider || "";
  await updateModelChoices(agent.model || "");
  $("agent-system-prompt").value = agent.system_prompt || "";
  $("agent-thinking").value = agent.thinking === true ? "true" : agent.thinking === false ? "false" : "";
  $("agent-effort").value = agent.effort || "";
  fillRules("agent-rules", agent.permissions || [], false);
  setStatus("");
}

function collectAgent() {
  const thinkingRaw = $("agent-thinking").value;
  return {
    name: $("agent-name").value.trim(),
    description: $("agent-description").value,
    model: $("agent-model").value.trim() || null,
    provider: $("agent-provider").value.trim() || null,
    system_prompt: $("agent-system-prompt").value,
    thinking: thinkingRaw === "" ? null : thinkingRaw === "true",
    effort: $("agent-effort").value || null,
    permissions: collectRules("agent-rules"),
  };
}

async function saveAgent(event) {
  event.preventDefault();
  const body = collectAgent();
  const name = selectedAgent || body.name;
  if (!name) {
    setStatus("Name is required.", true);
    return;
  }
  const response = await api("/api/agents/" + encodeURIComponent(name), {
    method: "PUT",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body),
  });
  if (!response.ok) {
    setStatus(await errorMessage(response), true);
    return;
  }
  const saved = await response.json();
  setStatus("Saved agent " + saved.name + ".");
  await loadAgents();
  await selectAgent(saved.name);
}

async function deleteAgent() {
  if (!selectedAgent) {
    setStatus("Select an agent to delete.", true);
    return;
  }
  if (!confirm("Delete agent '" + selectedAgent + "'?")) return;
  const response = await api("/api/agents/" + encodeURIComponent(selectedAgent), { method: "DELETE" });
  if (!response.ok) {
    setStatus(await errorMessage(response), true);
    return;
  }
  setStatus("Deleted agent " + selectedAgent + ".");
  clearAgentForm();
  await loadAgents();
}

export function initAgents() {
  $("new-agent").addEventListener("click", () => {
    clearAgentForm();
    $("agent-name").focus();
    setStatus("");
  });
  $("agent-provider").addEventListener("change", () => updateModelChoices(""));
  $("agent-form").addEventListener("submit", saveAgent);
  $("delete-agent").addEventListener("click", deleteAgent);
  $("add-agent-rule").addEventListener("click", () => addRuleRow("agent-rules", null, false));
}
