import { $, setStatus, api, errorMessage, showEditor } from "./api.js";

const EFFORTS = [
  { value: "none", label: "None" },
  { value: "minimal", label: "Minimal" },
  { value: "low", label: "Low" },
  { value: "medium", label: "Medium" },
  { value: "high", label: "High" },
  { value: "xhigh", label: "Extra high" },
  { value: "max", label: "Maximum" },
];
let metadataValue = {};
let metadataWrapped = false;
let selectedProvider = null;
let selectedModel = null;

function providers() {
  if (metadataWrapped) {
    if (!metadataValue.providers || typeof metadataValue.providers !== "object" || Array.isArray(metadataValue.providers)) {
      metadataValue.providers = {};
    }
    return metadataValue.providers;
  }
  return metadataValue;
}

function models(name) {
  const provider = providers()[name];
  if (!provider || typeof provider !== "object" || Array.isArray(provider)) {
    providers()[name] = { models: {} };
  } else if (!provider.models || typeof provider.models !== "object" || Array.isArray(provider.models)) {
    provider.models = {};
  }
  return providers()[name].models;
}

function json() {
  return JSON.stringify(metadataValue, null, 2) + "\n";
}

function renderEfforts(values) {
  const selected = new Set(Array.isArray(values) ? values : []);
  const container = $("metadata-efforts");
  container.textContent = "";
  for (const effort of EFFORTS) {
    const label = document.createElement("label");
    label.className = "effort-option";
    const checkbox = document.createElement("input");
    checkbox.type = "checkbox";
    checkbox.value = effort.value;
    checkbox.checked = selected.has(effort.value);
    label.append(checkbox, document.createTextNode(effort.label));
    container.appendChild(label);
  }
}

function selectedEfforts() {
  return Array.from($("metadata-efforts").querySelectorAll("input:checked"), (input) => input.value);
}

function clearModelForm() {
  $("metadata-model-id").value = "";
  $("metadata-model-docs").value = "";
  renderEfforts([]);
}

function fillModelForm() {
  const model = models(selectedProvider)[selectedModel] || {};
  $("metadata-model-id").value = selectedModel || "";
  $("metadata-model-docs").value = model.docs || "";
  renderEfforts(model.efforts || []);
}

function renderProviders() {
  const select = $("metadata-provider");
  select.textContent = "";
  for (const name of Object.keys(providers()).sort()) {
    const option = document.createElement("option");
    option.value = name;
    option.textContent = name;
    select.appendChild(option);
  }
  if (selectedProvider && providers()[selectedProvider]) select.value = selectedProvider;
  else {
    selectedProvider = null;
    select.selectedIndex = -1;
  }
  $("metadata-provider-name").value = selectedProvider || "";
}

function renderModels() {
  const select = $("metadata-model");
  select.textContent = "";
  const available = selectedProvider ? models(selectedProvider) : {};
  for (const name of Object.keys(available).sort()) {
    const option = document.createElement("option");
    option.value = name;
    option.textContent = name;
    select.appendChild(option);
  }
  if (selectedModel && available[selectedModel]) {
    select.value = selectedModel;
    fillModelForm();
  } else {
    selectedModel = null;
    select.selectedIndex = -1;
    clearModelForm();
  }
}

function render() {
  $("metadata-format").value = metadataWrapped ? "wrapped" : "direct";
  renderProviders();
  renderModels();
  $("metadata-contents").value = json();
}

function loadValue(contents) {
  const parsed = JSON.parse(contents);
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
    throw new Error("api.json must contain a JSON object.");
  }
  metadataValue = parsed;
  metadataWrapped = Object.prototype.hasOwnProperty.call(parsed, "providers") &&
    parsed.providers && typeof parsed.providers === "object" && !Array.isArray(parsed.providers);
  selectedProvider = null;
  selectedModel = null;
  render();
}

function selectProvider(name) {
  selectedProvider = name || null;
  selectedModel = null;
  renderProviders();
  renderModels();
}

function selectModel(name) {
  selectedModel = name || null;
  renderModels();
}

function newProvider() {
  selectedProvider = null;
  selectedModel = null;
  renderProviders();
  renderModels();
  $("metadata-provider-name").focus();
}

function saveProvider() {
  const name = $("metadata-provider-name").value.trim();
  if (!name) return setStatus("Provider name is required.", true);
  const oldName = selectedProvider;
  if (oldName && oldName !== name) {
    if (providers()[name]) return setStatus("A provider with that name already exists.", true);
    providers()[name] = providers()[oldName];
    delete providers()[oldName];
  } else if (!providers()[name]) providers()[name] = { models: {} };
  selectedProvider = name;
  selectedModel = null;
  render();
  setStatus("Provider ready. Add a model capability.");
}

function deleteProvider() {
  if (!selectedProvider) return setStatus("Select a provider to delete.", true);
  if (!confirm("Delete provider '" + selectedProvider + "' and all its model metadata?")) return;
  delete providers()[selectedProvider];
  selectedProvider = null;
  selectedModel = null;
  render();
  setStatus("Deleted provider metadata.");
}

function newModel() {
  if (!selectedProvider) return setStatus("Select or create a provider first.", true);
  selectedModel = null;
  $("metadata-model").selectedIndex = -1;
  clearModelForm();
  $("metadata-model-id").focus();
}

function saveModel() {
  if (!selectedProvider) return setStatus("Select or create a provider first.", true);
  const name = $("metadata-model-id").value.trim();
  if (!name) return setStatus("Model ID is required.", true);
  const available = models(selectedProvider);
  const oldName = selectedModel;
  if (oldName && oldName !== name) {
    if (available[name]) return setStatus("A model with that ID already exists.", true);
    available[name] = available[oldName];
    delete available[oldName];
  }
  const model = Object.assign({}, available[name] || {}, { efforts: selectedEfforts() });
  const docs = $("metadata-model-docs").value.trim();
  if (docs) model.docs = docs;
  else delete model.docs;
  available[name] = model;
  selectedModel = name;
  render();
  setStatus("Saved model capability.");
}

function deleteModel() {
  if (!selectedProvider || !selectedModel) return setStatus("Select a model to delete.", true);
  if (!confirm("Delete metadata for '" + selectedModel + "'?")) return;
  delete models(selectedProvider)[selectedModel];
  selectedModel = null;
  render();
  setStatus("Deleted model metadata.");
}

async function loadMetadata() {
  const response = await api("/api/metadata");
  if (!response.ok) return setStatus(await errorMessage(response), true);
  const document = await response.json();
  try {
    loadValue(document.contents);
  } catch (error) {
    return setStatus("Invalid metadata from disk: " + error.message, true);
  }
  $("metadata-path").textContent = document.path;
}

function editMetadata() {
  showEditor("metadata-form");
  loadMetadata().then(() => $("metadata-provider").focus());
  setStatus("");
}

async function saveMetadata(event) {
  event.preventDefault();
  const response = await api("/api/metadata", {
    method: "PUT",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ contents: json() }),
  });
  if (!response.ok) return setStatus(await errorMessage(response), true);
  const document = await response.json();
  $("metadata-contents").value = document.contents;
  $("metadata-path").textContent = document.path;
  setStatus("Saved API metadata.");
}

function applyJson() {
  try {
    loadValue($("metadata-contents").value);
    setStatus("Applied JSON to the form. Save metadata to write it to disk.");
  } catch (error) {
    setStatus("Invalid JSON: " + error.message, true);
  }
}

export function initMetadata() {
  $("edit-metadata").addEventListener("click", editMetadata);
  $("metadata-form").addEventListener("submit", saveMetadata);
  $("reload-metadata").addEventListener("click", loadMetadata);
  $("metadata-provider").addEventListener("change", (event) => selectProvider(event.target.value));
  $("metadata-model").addEventListener("change", (event) => selectModel(event.target.value));
  $("new-metadata-provider").addEventListener("click", newProvider);
  $("save-metadata-provider").addEventListener("click", saveProvider);
  $("delete-metadata-provider").addEventListener("click", deleteProvider);
  $("new-metadata-model").addEventListener("click", newModel);
  $("save-metadata-model").addEventListener("click", saveModel);
  $("delete-metadata-model").addEventListener("click", deleteModel);
  $("apply-metadata-json").addEventListener("click", applyJson);
  $("metadata-format").addEventListener("change", (event) => {
    metadataWrapped = event.target.value === "wrapped";
    metadataValue = metadataWrapped ? { providers: metadataValue } : metadataValue.providers || {};
    selectedProvider = null;
    selectedModel = null;
    render();
  });
}
