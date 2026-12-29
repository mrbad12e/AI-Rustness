import {
  $,
  setStatus,
  api,
  errorMessage,
  isCancelled,
  confirmDialog,
  setFieldError,
  clearFieldError,
  clearFormErrors,
  reportFormErrors,
  showFormAlert,
  initErrorClearing,
  setButtonBusy,
} from "./api.js";
import { addRuleRow, collectRules, fillRules, snapshotRules } from "./permissions.js";

let hooks = null;
let selectedAgent = null;
let savedAgent = null;
let seq = 0;
let modelSeq = 0;
let modelAbort = null;
let modelValue = "";
let applying = false;
let baseline = "";
let pendingOpen = 0;
let providers = [];
let providersStatus = "idle"; // idle | loading | ready | error
let providersPromise = null;
let providersMessage = "";

function addModelPlaceholder(text) {
  const select = $("agent-model");
  select.textContent = "";
  const placeholder = document.createElement("option");
  placeholder.value = "";
  placeholder.textContent = text;
  select.appendChild(placeholder);
}

function hideModelRetry() {
  $("agent-retry-models").hidden = true;
}

function resetModelPlaceholder() {
  const select = $("agent-model");
  select.removeAttribute("aria-busy");
  select.disabled = true;
  hideModelRetry();
  if (providersStatus === "loading") addModelPlaceholder("Loading providers…");
  else if (providersStatus === "error") addModelPlaceholder("Load providers first");
  else addModelPlaceholder(providers.length ? "Select a provider first" : "No providers configured");
}

function updateProviderRetry() {
  const button = $("agent-retry-providers");
  button.hidden = providersStatus !== "error";
  button.title = providersStatus === "error" ? providersMessage : "";
}

function renderProviderOptions(preferred) {
  const select = $("agent-provider");
  const want = preferred !== undefined ? preferred : select.value;
  select.textContent = "";
  const placeholder = document.createElement("option");
  placeholder.value = "";
  if (providersStatus === "loading") placeholder.textContent = "Loading providers…";
  else if (providersStatus === "error") placeholder.textContent = "Providers could not be loaded";
  else placeholder.textContent = providers.length ? "Select a provider" : "No providers configured";
  select.appendChild(placeholder);
  for (const provider of providers) {
    const option = document.createElement("option");
    option.value = provider.name;
    option.textContent = provider.name;
    select.appendChild(option);
  }
  if (want && !providers.some((provider) => provider.name === want)) {
    const option = document.createElement("option");
    option.value = want;
    option.textContent =
      want + (providersStatus === "error" ? " (provider list unavailable)" : " (not listed)");
    select.appendChild(option);
  }
  select.value = want || "";
  select.disabled = providersStatus === "loading";
}

function refreshProviders() {
  if (providersStatus === "loading" && providersPromise) return providersPromise;
  providersStatus = "loading";
  providersMessage = "";
  providers = [];
  clearFieldError($("agent-provider"));
  const current = $("agent-provider").value || "";
  renderProviderOptions(current);
  updateProviderRetry();
  providersPromise = (async () => {
    let response = null;
    let failure = "";
    try {
      response = await api("/api/providers");
    } catch (error) {
      failure = error instanceof Error ? error.message : String(error);
    }
    if (!failure) {
      if (isCancelled(response)) {
        failure = "The access token was not entered.";
      } else if (!response.ok) {
        failure = await errorMessage(response);
      } else {
        try {
          providers = await response.json();
        } catch (error) {
          failure = error instanceof Error ? error.message : String(error);
        }
      }
    }
    if (failure) {
      providers = [];
      providersStatus = "error";
      providersMessage = failure;
      setFieldError($("agent-provider"), "Could not load providers: " + failure);
    } else {
      providersStatus = "ready";
      providersMessage = "";
      clearFieldError($("agent-provider"));
    }
    providersPromise = null;
    const desired = $("agent-provider").value || "";
    renderProviderOptions(desired);
    updateProviderRetry();
    if (selectedAgent === null && pendingOpen === 0 && desired === "") {
      resetModelPlaceholder();
    }
    return providersStatus === "ready";
  })();
  return providersPromise;
}

function showModelError(selectedModel, message) {
  const select = $("agent-model");
  select.removeAttribute("aria-busy");
  select.textContent = "";
  const placeholder = document.createElement("option");
  placeholder.value = "";
  placeholder.textContent = "Models unavailable";
  select.appendChild(placeholder);
  if (selectedModel) {
    const option = document.createElement("option");
    option.value = selectedModel;
    option.textContent = selectedModel + " (not currently listed)";
    select.appendChild(option);
  }
  select.value = selectedModel || "";
  select.disabled = false;
  const retry = $("agent-retry-models");
  retry.hidden = false;
  setFieldError(
    select,
    "Could not load models for this provider: " + message + " Use Retry model list."
  );
}

async function updateModelChoices(selectedModel, mySeq) {
  const requestId = ++modelSeq;
  if (modelAbort) {
    modelAbort.abort();
    modelAbort = null;
  }
  const select = $("agent-model");
  const provider = $("agent-provider").value;
  modelValue = selectedModel || "";
  clearFieldError(select);
  hideModelRetry();
  select.removeAttribute("aria-busy");
  if (!provider) {
    resetModelPlaceholder();
    return;
  }
  addModelPlaceholder("Loading models…");
  select.disabled = true;
  select.setAttribute("aria-busy", "true");
  const controller = new AbortController();
  modelAbort = controller;
  let response;
  try {
    response = await api(
      "/api/providers/" + encodeURIComponent(provider) + "/models",
      { signal: controller.signal }
    );
  } catch (error) {
    if (error && error.name === "AbortError") return;
    if (requestId !== modelSeq) return;
    if (mySeq !== undefined && mySeq !== seq) return;
    modelAbort = null;
    showModelError(selectedModel, error instanceof Error ? error.message : String(error));
    return;
  }
  if (requestId !== modelSeq) return;
  if (mySeq !== undefined && mySeq !== seq) return;
  modelAbort = null;
  select.removeAttribute("aria-busy");
  if (isCancelled(response)) {
    showModelError(selectedModel, "Token entry was cancelled.");
    return;
  }
  if (!response.ok) {
    showModelError(selectedModel, await errorMessage(response));
    return;
  }
  let models;
  try {
    models = await response.json();
  } catch (error) {
    if (requestId !== modelSeq) return;
    showModelError(selectedModel, error instanceof Error ? error.message : String(error));
    return;
  }
  if (requestId !== modelSeq) return;
  if (mySeq !== undefined && mySeq !== seq) return;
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
  if (selectedModel && !models.some((model) => model.id === selectedModel)) {
    const option = document.createElement("option");
    option.value = selectedModel;
    option.textContent = selectedModel + " (not currently listed)";
    select.appendChild(option);
  }
  select.value = selectedModel || "";
  select.disabled = false;
  hideModelRetry();
}

function setAgentMode(name) {
  $("agent-title").textContent = name ? `Edit agent "${name}"` : "New agent";
  $("agent-mode").textContent = name ? "Agents · Editing" : "Agents · Creating";
  $("agent-name").readOnly = Boolean(name);
  $("delete-agent").hidden = !name;
}

function collectFallbacks() {
  if ($("agent-inherit-fallbacks").checked) return null;
  return [...$("agent-fallbacks").children].map((row) => ({
    provider: row.querySelector("select").value.trim(),
    model: row.querySelector("input").value.trim(),
  }));
}

function renderFallbacks(entries = []) {
  const list = $("agent-fallbacks");
  list.textContent = "";
  for (const entry of entries) {
    const row = document.createElement("div");
    row.className = "field-inline";
    const provider = document.createElement("select");
    provider.setAttribute("aria-label", "Fallback provider");
    const current = entry.provider || "";
    for (const name of [current, ...providers.map((item) => item.name)].filter((value, index, all) => value && all.indexOf(value) === index)) {
      const option = document.createElement("option");
      option.value = name;
      option.textContent = name;
      provider.appendChild(option);
    }
    provider.value = current;
    const model = document.createElement("input");
    model.type = "text";
    model.placeholder = "Model ID";
    model.setAttribute("aria-label", "Fallback model");
    model.value = entry.model || "";
    const remove = document.createElement("button");
    remove.type = "button";
    remove.textContent = "Remove";
    remove.addEventListener("click", () => row.remove());
    row.append(provider, model, remove);
    list.appendChild(row);
  }
  list.hidden = $("agent-inherit-fallbacks").checked;
  $("agent-add-fallback").hidden = $("agent-inherit-fallbacks").checked;
}

function collectAgent() {
  const thinkingRaw = $("agent-thinking").value;
  const { rules } = collectRules("agent-rules");
  return {
    name: $("agent-name").value.trim(),
    description: $("agent-description").value,
    model: (modelValue || "").trim() || null,
    provider: $("agent-provider").value.trim() || null,
    fallbacks: collectFallbacks(),
    system_prompt: $("agent-system-prompt").value,
    thinking: thinkingRaw === "" ? null : thinkingRaw === "true",
    effort: $("agent-effort").value || null,
    permissions: rules,
  };
}

function snapshot() {
  return JSON.stringify({
    fields: collectAgent(),
    ruleRows: snapshotRules("agent-rules"),
  });
}

function nameProblem(name) {
  if (name.length > 64) return "Use at most 64 characters.";
  if (name === "." || name === "..") return "This name is reserved.";
  if (/[\\/\0]/.test(name)) return "Names cannot contain '/', '\\', or NUL.";
  if (!/^[A-Za-z0-9_-]+$/.test(name)) {
    return "Use only ASCII letters, digits, '-', and '_'.";
  }
  return null;
}

async function applyAgent(agent, mySeq) {
  applying = true;
  const form = $("agent-form");
  form.reset();
  fillRules("agent-rules", agent.permissions || [], false);
  $("agent-inherit-fallbacks").checked = agent.fallbacks == null;
  renderFallbacks(agent.fallbacks || []);
  $("agent-name").value = agent.name;
  $("agent-description").value = agent.description || "";
  renderProviderOptions(agent.provider || "");
  $("agent-system-prompt").value = agent.system_prompt || "";
  $("agent-thinking").value =
    agent.thinking === true ? "true" : agent.thinking === false ? "false" : "";
  $("agent-effort").value = agent.effort || "";
  await updateModelChoices(agent.model || "", mySeq);
  if (mySeq !== undefined && mySeq !== seq) {
    applying = false;
    return false;
  }
  applying = false;
  return true;
}

function startNew() {
  seq++;
  selectedAgent = null;
  savedAgent = null;
  applying = false;
  const form = $("agent-form");
  form.reset();
  fillRules("agent-rules", [], false);
  $("agent-name").readOnly = false;
  $("agent-provider").disabled = false;
  renderProviderOptions("");
  updateProviderRetry();
  if (providersStatus === "idle") refreshProviders();
  else if (providersStatus === "ready" || providersStatus === "error") {
    renderProviderOptions("");
    resetModelPlaceholder();
  }
  modelSeq++;
  if (modelAbort) {
    modelAbort.abort();
    modelAbort = null;
  }
  modelValue = "";
  resetModelPlaceholder();
  setAgentMode(null);
  clearFormErrors(form);
  baseline = snapshot();
}

async function open(name) {
  const mySeq = ++seq;
  pendingOpen++;
  try {
    const response = await api("/api/agents/" + encodeURIComponent(name));
    if (mySeq !== seq) return false;
    if (isCancelled(response)) {
      setStatus("Request cancelled.");
      return false;
    }
    if (!response.ok) {
      setStatus(await errorMessage(response), true);
      return false;
    }
    const agent = await response.json();
    if (mySeq !== seq) return false;
    if (providersStatus === "idle") await refreshProviders();
    else if (providersStatus === "loading" && providersPromise) await providersPromise;
    if (mySeq !== seq) return false;
    const applied = await applyAgent(agent, mySeq);
    if (!applied || mySeq !== seq) return false;
    selectedAgent = agent.name;
    savedAgent = agent;
    setAgentMode(agent.name);
    clearFormErrors($("agent-form"));
    baseline = snapshot();
    return true;
  } finally {
    pendingOpen--;
  }
}

async function saveAgent(event) {
  event.preventDefault();
  const form = $("agent-form");
  clearFormErrors(form);
  const nameInput = $("agent-name");
  const editingName = selectedAgent;
  const name = editingName || nameInput.value.trim();
  const errors = [];
  if (!name) errors.push({ field: nameInput, message: "Enter an agent name." });
  else {
    const problem = nameProblem(name);
    if (problem && !editingName) errors.push({ field: nameInput, message: problem });
  }
  const { blanks } = collectRules("agent-rules");
  for (const blank of blanks) errors.push(blank);
  const fallbackEntries = collectFallbacks();
  if (fallbackEntries && fallbackEntries.some((entry) => !entry.provider || !entry.model)) {
    errors.push({ field: $("agent-fallbacks"), message: "Choose a provider and enter a model for each fallback." });
  }
  if (errors.length) {
    reportFormErrors(form, errors, "Check the form to save this agent.");
    return;
  }
  const body = collectAgent();
  body.name = name;
  const saveButton = $("save-agent");
  const deleteButton = $("delete-agent");
  setButtonBusy(saveButton, true, "Saving…");
  deleteButton.disabled = true;
  let response;
  try {
    response = await api("/api/agents/" + encodeURIComponent(name), {
      method: "PUT",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body),
    });
  } catch (error) {
    setButtonBusy(saveButton, false);
    deleteButton.disabled = false;
    const box = showFormAlert(
      form,
      "Could not save agent.",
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
      editingName ? `Could not save agent "${name}".` : "Could not create agent.",
      await errorMessage(response)
    );
    box.focus();
    return;
  }
  const saved = await response.json();
  const mySeq = ++seq;
  const applied = await applyAgent(saved, mySeq);
  if (!applied) return;
  selectedAgent = saved.name;
  savedAgent = saved;
  setAgentMode(saved.name);
  clearFormErrors(form);
  baseline = snapshot();
  setStatus(`Saved agent "${saved.name}".`);
  if (hooks && hooks.onSaved) await hooks.onSaved(saved.name);
}

async function deleteAgent() {
  const name = selectedAgent;
  if (!name) {
    setFieldError($("agent-name"), "Select an agent to delete.");
    return;
  }
  const ok = await confirmDialog({
    title: `Delete agent "${name}"?`,
    message: "This removes the agent file from disk. This action cannot be undone.",
    confirmLabel: "Delete agent",
    cancelLabel: "Cancel",
    danger: true,
  });
  if (!ok) return;
  const form = $("agent-form");
  const deleteButton = $("delete-agent");
  const saveButton = $("save-agent");
  setButtonBusy(deleteButton, true, "Deleting…");
  saveButton.disabled = true;
  let response;
  try {
    response = await api("/api/agents/" + encodeURIComponent(name), {
      method: "DELETE",
    });
  } catch (error) {
    setButtonBusy(deleteButton, false);
    saveButton.disabled = false;
    const box = showFormAlert(
      form,
      `Could not delete agent "${name}".`,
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
      `Could not delete agent "${name}".`,
      await errorMessage(response)
    );
    box.focus();
    return;
  }
  setStatus(`Deleted agent "${name}".`);
  if (hooks && hooks.onDeleted) await hooks.onDeleted(name);
}

async function discard() {
  if (!savedAgent) {
    startNew();
    return;
  }
  const agent = savedAgent;
  const mySeq = ++seq;
  const applied = await applyAgent(agent, mySeq);
  if (!applied || mySeq !== seq) return;
  selectedAgent = agent.name;
  setAgentMode(agent.name);
  clearFormErrors($("agent-form"));
  baseline = snapshot();
}

function isDirty() {
  if (applying) return false;
  return snapshot() !== baseline;
}

function describeDirty() {
  return selectedAgent ? `agent "${selectedAgent}"` : "the new agent form";
}

function describe(item) {
  return item.description || "No description";
}

function focusFirstField() {
  $("agent-name").focus();
}

async function loadList() {
  let response;
  try {
    response = await api("/api/agents");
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
  const form = $("agent-form");
  initErrorClearing(form);
  form.addEventListener("submit", saveAgent);
  $("delete-agent").addEventListener("click", deleteAgent);
  $("agent-inherit-fallbacks").addEventListener("change", () => renderFallbacks([...$("agent-fallbacks").children].map((row) => ({provider: row.querySelector("select").value, model: row.querySelector("input").value}))));
  $("agent-add-fallback").addEventListener("click", () => {
    const entries = [...$("agent-fallbacks").children].map((row) => ({provider: row.querySelector("select").value, model: row.querySelector("input").value}));
    entries.push({provider: providers[0]?.name || "", model: ""});
    renderFallbacks(entries);
    $("agent-fallbacks").lastElementChild?.querySelector("input").focus();
  });
  $("agent-provider").addEventListener("change", () => {
    updateModelChoices("", undefined);
  });
  $("agent-model").addEventListener("change", (event) => {
    modelValue = event.target.value;
  });
  $("agent-retry-providers").addEventListener("click", () => {
    refreshProviders();
  });
  $("agent-retry-models").addEventListener("click", () => {
    updateModelChoices(modelValue || "", undefined);
  });
  $("add-agent-rule").addEventListener("click", () => {
    const row = addRuleRow("agent-rules", null, false);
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
