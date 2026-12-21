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
  showFormAlert,
  initErrorClearing,
  setButtonBusy,
} from "./api.js";
import {
  detectFormat,
  formatLabel,
  hasOwn,
  planConversion,
} from "./metadata_format.js";

const EFFORTS = [
  { value: "none", label: "None" },
  { value: "minimal", label: "Minimal" },
  { value: "low", label: "Low" },
  { value: "medium", label: "Medium" },
  { value: "high", label: "High" },
  { value: "xhigh", label: "Extra high" },
  { value: "max", label: "Maximum" },
];

let hooks = null;
let metadataValue = {};
let selectedProvider = null;
let selectedModel = null;
let baseline = "";
let loaded = false;
let loadingPromise = null;
let saving = false;
let loadSeq = 0;
let configuredProviders = [];
let fetchedModelIds = [];

function isPlainObject(value) {
  return Boolean(value) && typeof value === "object" && !Array.isArray(value);
}

function docFormat() {
  return detectFormat(metadataValue);
}

function providers() {
  return docFormat() === "wrapped" ? metadataValue.providers : metadataValue;
}

function models(name) {
  const root = providers();
  const provider = root[name];
  if (!isPlainObject(provider) || !isPlainObject(provider.models)) return {};
  return provider.models;
}

function modelsForWrite(name) {
  const root = providers();
  if (!isPlainObject(root[name])) root[name] = { models: {} };
  const provider = root[name];
  if (!isPlainObject(provider.models)) provider.models = {};
  return provider.models;
}

function json() {
  return JSON.stringify(metadataValue, null, 2) + "\n";
}

function hasUnappliedJson() {
  return $("metadata-contents").value !== json();
}

function blockIfUnappliedJson() {
  if (!hasUnappliedJson()) return false;
  const textarea = $("metadata-contents");
  setFieldError(
    textarea,
    "The Advanced JSON text has unapplied changes. Apply JSON to form or restore the text before changing the structured form."
  );
  textarea.focus();
  return true;
}

function parseDocument(contents) {
  const parsed = JSON.parse(contents);
  if (!isPlainObject(parsed)) {
    throw new Error("api.json must contain a JSON object.");
  }
  return parsed;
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
    const text = document.createElement("span");
    text.textContent = effort.label;
    label.append(checkbox, text);
    container.appendChild(label);
  }
}

function selectedEfforts() {
  return Array.from(
    $("metadata-efforts").querySelectorAll("input:checked"),
    (input) => input.value
  );
}

function clearModelForm() {
  $("metadata-model-id").value = "";
  $("metadata-model-docs").value = "";
  renderEfforts([]);
}

function fillModelForm() {
  const model = models(selectedProvider)[selectedModel];
  const entry = isPlainObject(model) ? model : {};
  $("metadata-model-id").value = selectedModel || "";
  $("metadata-model-docs").value = typeof entry.docs === "string" ? entry.docs : "";
  renderEfforts(entry.efforts || []);
}

function updateFormatInfo() {
  const format = docFormat();
  $("metadata-format-label").textContent = formatLabel(format);
  if (format === "wrapped") {
    $("metadata-format-hint").textContent =
      'The root object has a single "providers" object. Use Convert format to change this shape; conversion is previewed and can be cancelled.';
  } else if (hasOwn(metadataValue, "providers") && isPlainObject(metadataValue.providers)) {
    $("metadata-format-hint").textContent =
      'The root has a "providers" entry together with other keys, so it is treated as a direct map. Use the conversion preview to check the result before changing format.';
  } else {
    $("metadata-format-hint").textContent =
      "Provider names are keys at the root. Use Convert format to wrap or unwrap the document; conversion is previewed and can be cancelled.";
  }
}

function renderProviders() {
  const root = providers();
  const names = Object.keys(root).sort();
  const select = $("metadata-provider");
  select.textContent = "";
  for (const name of names) {
    const option = document.createElement("option");
    option.value = name;
    option.textContent = name;
    select.appendChild(option);
  }
  if (selectedProvider && names.includes(selectedProvider)) {
    select.value = selectedProvider;
  } else {
    selectedProvider = null;
    select.selectedIndex = -1;
  }
  const empty = $("metadata-provider-empty");
  empty.hidden = names.length > 0;
  select.disabled = names.length === 0;
  $("metadata-provider-name").value = selectedProvider || "";
}

function renderModels() {
  const select = $("metadata-model");
  const available = selectedProvider ? models(selectedProvider) : {};
  const names = Object.keys(available).sort();
  select.textContent = "";
  for (const name of names) {
    const option = document.createElement("option");
    option.value = name;
    option.textContent = name;
    select.appendChild(option);
  }
  const empty = $("metadata-model-empty");
  if (!selectedProvider) {
    empty.hidden = false;
    empty.textContent = "Select or create a provider first.";
    select.disabled = true;
    select.selectedIndex = -1;
  } else if (!names.length) {
    empty.hidden = false;
    empty.textContent = "No models yet for this provider. Use New model to add one.";
    select.disabled = true;
    select.selectedIndex = -1;
  } else {
    empty.hidden = true;
    empty.textContent = "";
    select.disabled = false;
  }
  if (selectedModel && names.includes(selectedModel)) {
    select.value = selectedModel;
    fillModelForm();
  } else {
    selectedModel = null;
    if (names.length) select.selectedIndex = -1;
    clearModelForm();
  }
}

function renderConfiguredProviders() {
  const select = $("configured-provider-select");
  const previous = select.value;
  select.textContent = "";
  const placeholder = document.createElement("option");
  placeholder.value = "";
  placeholder.textContent = configuredProviders.length ? "Choose configured provider" : "No configured providers";
  select.appendChild(placeholder);
  for (const provider of configuredProviders) {
    const option = document.createElement("option");
    option.value = provider.name;
    option.textContent = provider.name;
    select.appendChild(option);
  }
  select.value = configuredProviders.some((item) => item.name === previous) ? previous : "";
  $("add-configured-provider").disabled = !select.value;
}

async function loadConfiguredProviders() {
  const select = $("configured-provider-select");
  select.disabled = true;
  select.textContent = "";
  const loading = document.createElement("option");
  loading.value = "";
  loading.textContent = "Loading configured providers…";
  select.appendChild(loading);
  try {
    const response = await api("/api/providers");
    if (!response.ok) throw new Error(await errorMessage(response));
    configuredProviders = await response.json();
    renderConfiguredProviders();
  } catch (error) {
    configuredProviders = [];
    select.textContent = "";
    const failed = document.createElement("option");
    failed.value = "";
    failed.textContent = "Could not load configured providers";
    select.appendChild(failed);
    setStatus("Could not load configured providers: " + (error instanceof Error ? error.message : String(error)), true);
  } finally {
    select.disabled = configuredProviders.length === 0;
  }
}

function addConfiguredProvider() {
  const name = $("configured-provider-select").value;
  if (!name) return;
  if (blockIfUnappliedJson()) return;
  const root = providers();
  if (hasOwn(root, name)) {
    setStatus(`Provider "${name}" already exists in metadata.`, true);
    return;
  }
  root[name] = { models: {} };
  selectedProvider = name;
  selectedModel = null;
  renderAll();
  $("metadata-provider-name").focus();
  setStatus(`Added configured provider "${name}" to the metadata form. Fetch its models or add them manually, then Save metadata.`);
}

async function fetchConfiguredModels() {
  const providerName = selectedProvider;
  if (!providerName) {
    setFieldError($("metadata-provider"), "Select or add a provider first.");
    $("metadata-provider").focus();
    return;
  }
  const provider = configuredProviders.find((item) => item.name === providerName);
  if (!provider) {
    setStatus(`"${providerName}" is not in the configured providers list. Refresh the page or add it from configured providers first.`, true);
    return;
  }
  const button = $("fetch-metadata-models");
  setButtonBusy(button, true, "Fetching model IDs…");
  const field = $("fetched-models-field");
  const select = $("fetched-models");
  field.hidden = false;
  select.textContent = "";
  const loading = document.createElement("option");
  loading.value = "";
  loading.textContent = "Fetching from configured provider…";
  select.appendChild(loading);
  try {
    const response = await api("/api/providers/" + encodeURIComponent(providerName) + "/models");
    if (!response.ok) throw new Error(await errorMessage(response));
    const models = await response.json();
    if (selectedProvider !== providerName) return;
    fetchedModelIds = models.map((model) => model.id);
    select.textContent = "";
    const placeholder = document.createElement("option");
    placeholder.value = "";
    placeholder.textContent = fetchedModelIds.length ? "Choose a discovered model" : "Provider returned no models";
    select.appendChild(placeholder);
    for (const id of fetchedModelIds) {
      const option = document.createElement("option");
      option.value = id;
      option.textContent = id;
      select.appendChild(option);
    }
    select.disabled = fetchedModelIds.length === 0;
    $("use-fetched-model").disabled = fetchedModelIds.length === 0;
    setStatus(`Fetched ${fetchedModelIds.length} model ID${fetchedModelIds.length === 1 ? "" : "s"} from configured provider "${providerName}". Choose one to fill the model ID.`);
  } catch (error) {
    if (selectedProvider !== providerName) return;
    fetchedModelIds = [];
    select.textContent = "";
    const failed = document.createElement("option");
    failed.value = "";
    failed.textContent = "Could not fetch models";
    select.appendChild(failed);
    setStatus(`Could not fetch model IDs from "${providerName}": ${error instanceof Error ? error.message : String(error)}`, true);
  } finally {
    setButtonBusy(button, false);
  }
}

function useFetchedModel() {
  const id = $("fetched-models").value;
  if (!id || !fetchedModelIds.includes(id)) return;
  $("metadata-model-id").value = id;
  $("metadata-model-id").focus();
  setStatus(`Filled model ID "${id}". Copy capability if needed, then Save model and Save metadata.`);
}

function renderCopySources() {
  const providerSelect = $("metadata-copy-provider");
  const modelSelect = $("metadata-copy-model");
  const previousProvider = providerSelect.value;
  const previousModel = modelSelect.value;
  const root = providers();
  const names = Object.keys(root).filter((name) => isPlainObject(root[name]) && isPlainObject(root[name].models)).sort();
  providerSelect.textContent = "";
  const placeholder = document.createElement("option");
  placeholder.value = "";
  placeholder.textContent = names.length ? "Choose a provider" : "No model metadata available";
  providerSelect.appendChild(placeholder);
  for (const name of names) {
    const option = document.createElement("option");
    option.value = name;
    option.textContent = name;
    providerSelect.appendChild(option);
  }
  providerSelect.value = names.includes(previousProvider) ? previousProvider : "";
  const modelsSelect = modelSelect;
  modelsSelect.textContent = "";
  const sourceModels = providerSelect.value ? Object.keys(models(providerSelect.value)).sort() : [];
  const modelPlaceholder = document.createElement("option");
  modelPlaceholder.value = "";
  modelPlaceholder.textContent = providerSelect.value
    ? sourceModels.length ? "Choose a model" : "No models for this provider"
    : "Choose a source provider first";
  modelsSelect.appendChild(modelPlaceholder);
  for (const name of sourceModels) {
    const option = document.createElement("option");
    option.value = name;
    option.textContent = name;
    modelsSelect.appendChild(option);
  }
  modelsSelect.value = sourceModels.includes(previousModel) ? previousModel : "";
  modelsSelect.disabled = !sourceModels.length;
  $("copy-metadata-model").disabled = !providerSelect.value || !modelsSelect.value;
}

function copyModelCapability() {
  if (blockIfUnappliedJson()) return;
  const sourceProvider = $("metadata-copy-provider").value;
  const sourceModel = $("metadata-copy-model").value;
  if (!sourceProvider || !sourceModel) return;
  if (!selectedProvider) {
    setFieldError($("metadata-provider"), "Select or create a destination provider first.");
    $("metadata-provider").focus();
    return;
  }
  const source = models(sourceProvider)[sourceModel];
  if (!isPlainObject(source)) {
    setStatus("The selected source model has no copyable metadata.", true);
    return;
  }
  renderEfforts(source.efforts || []);
  $("metadata-model-docs").value = typeof source.docs === "string" ? source.docs : "";
  if (!selectedModel) $("metadata-model-id").value = sourceModel;
  setStatus(`Copied effort settings${source.docs ? " and documentation URL" : ""} from ${sourceProvider}/${sourceModel} into ${selectedProvider}/${$("metadata-model-id").value || "new model"}. Save model, then Save metadata to write api.json.`);
}

function renderAll() {
  updateFormatInfo();
  renderProviders();
  renderModels();
  renderConfiguredProviders();
  renderCopySources();
  const fetchedField = $("fetched-models-field");
  fetchedField.hidden = true;
  $("metadata-contents").value = json();
}

function applyDocument(parsed) {
  metadataValue = parsed;
  selectedProvider = null;
  selectedModel = null;
  renderAll();
}

function selectProvider(name) {
  selectedProvider = name || null;
  selectedModel = null;
  const providerSelect = $("metadata-provider");
  const modelSelect = $("metadata-model");
  clearFieldError(providerSelect);
  clearFieldError(modelSelect);
  clearFieldError($("metadata-model-id"));
  clearFieldError($("metadata-model-docs"));
  renderProviders();
  renderModels();
}

function selectModel(name) {
  selectedModel = name || null;
  const modelSelect = $("metadata-model");
  clearFieldError(modelSelect);
  clearFieldError($("metadata-model-id"));
  clearFieldError($("metadata-model-docs"));
  renderModels();
}

function newProvider() {
  selectedProvider = null;
  selectedModel = null;
  clearFieldError($("metadata-provider"));
  clearFieldError($("metadata-provider-name"));
  renderProviders();
  renderModels();
  $("metadata-provider").selectedIndex = -1;
  $("metadata-provider-name").value = "";
  $("metadata-provider-name").focus();
}

function saveProvider() {
  const input = $("metadata-provider-name");
  const providerSelect = $("metadata-provider");
  clearFieldError(input);
  clearFieldError(providerSelect);
  if (blockIfUnappliedJson()) return;
  const name = input.value.trim();
  if (!name) {
    setFieldError(input, "Enter a provider name.");
    input.focus();
    return;
  }
  const root = providers();
  const oldName = selectedProvider;
  if (oldName && oldName !== name) {
    if (hasOwn(root, name)) {
      setFieldError(input, "A provider with that name already exists.");
      input.focus();
      return;
    }
    root[name] = root[oldName];
    delete root[oldName];
    selectedProvider = name;
    selectedModel = null;
    renderAll();
    setStatus(
      `Renamed provider "${oldName}" to "${name}" in the form. Save metadata to write api.json.`
    );
  } else if (!hasOwn(root, name)) {
    root[name] = { models: {} };
    selectedProvider = name;
    selectedModel = null;
    renderAll();
    setStatus(
      `Added provider "${name}" in the form. Save metadata to write api.json.`
    );
  } else {
    selectedProvider = name;
    renderAll();
    setStatus(
      `Provider "${name}" is ready in the form. Save metadata to write api.json.`
    );
  }
}

async function deleteProvider() {
  const providerSelect = $("metadata-provider");
  const nameInput = $("metadata-provider-name");
  clearFieldError(providerSelect);
  clearFieldError(nameInput);
  if (blockIfUnappliedJson()) return;
  if (!selectedProvider) {
    setFieldError(providerSelect, "Select a provider to delete.");
    providerSelect.focus();
    return;
  }
  const name = selectedProvider;
  const ok = await confirmDialog({
    title: `Delete provider "${name}" from metadata?`,
    message:
      "This removes the provider and all its model metadata from the form. It is not removed from disk until you save metadata.",
    confirmLabel: "Remove provider",
    cancelLabel: "Cancel",
    danger: true,
  });
  if (!ok) return;
  delete providers()[name];
  selectedProvider = null;
  selectedModel = null;
  renderAll();
  setStatus(
    `Removed provider "${name}" from the form. Save metadata to write api.json.`
  );
}

function newModel() {
  const providerSelect = $("metadata-provider");
  const modelSelect = $("metadata-model");
  clearFieldError(providerSelect);
  clearFieldError(modelSelect);
  clearFieldError($("metadata-model-id"));
  clearFieldError($("metadata-model-docs"));
  if (!selectedProvider) {
    setFieldError(providerSelect, "Select or create a provider first.");
    providerSelect.focus();
    return;
  }
  selectedModel = null;
  modelSelect.selectedIndex = -1;
  renderModels();
  $("metadata-model-id").focus();
}

function saveModel() {
  const providerSelect = $("metadata-provider");
  const modelSelect = $("metadata-model");
  const idInput = $("metadata-model-id");
  const docsInput = $("metadata-model-docs");
  clearFieldError(providerSelect);
  clearFieldError(modelSelect);
  clearFieldError(idInput);
  clearFieldError(docsInput);
  if (blockIfUnappliedJson()) return;
  if (!selectedProvider) {
    setFieldError(providerSelect, "Select or create a provider first.");
    providerSelect.focus();
    return;
  }
  const root = providers();
  if (hasOwn(root, selectedProvider) && !isPlainObject(root[selectedProvider])) {
    setFieldError(
      providerSelect,
      "This provider entry is not an object. Edit it in Advanced JSON."
    );
    providerSelect.focus();
    return;
  }
  const name = idInput.value.trim();
  if (!name) {
    setFieldError(idInput, "Enter a model ID.");
    idInput.focus();
    return;
  }
  const docs = docsInput.value.trim();
  if (docs) {
    let valid = false;
    try {
      const url = new URL(docs);
      valid = url.protocol === "http:" || url.protocol === "https:";
    } catch (_) {
      valid = false;
    }
    if (!valid) {
      setFieldError(
        docsInput,
        "Enter a valid http:// or https:// URL, or leave this field empty."
      );
      docsInput.focus();
      return;
    }
  }
  const available = modelsForWrite(selectedProvider);
  const oldName = selectedModel;
  if (oldName && oldName !== name && hasOwn(available, name)) {
    setFieldError(idInput, "A model with that ID already exists for this provider.");
    idInput.focus();
    return;
  }
  if (!oldName && hasOwn(available, name)) {
    setFieldError(
      idInput,
      "A model with that ID already exists. Select it in the list to edit it."
    );
    idInput.focus();
    return;
  }
  let model;
  if (oldName && oldName !== name) {
    model = isPlainObject(available[oldName]) ? available[oldName] : {};
    delete available[oldName];
    available[name] = model;
  } else {
    model = isPlainObject(available[name]) ? available[name] : {};
    available[name] = model;
  }
  model.efforts = selectedEfforts();
  if (docs) model.docs = docs;
  else delete model.docs;
  selectedModel = name;
  renderAll();
  setStatus(
    `Updated model "${name}" in the form for provider "${selectedProvider}". Save metadata to write api.json.`
  );
}

async function deleteModel() {
  const providerSelect = $("metadata-provider");
  const modelSelect = $("metadata-model");
  clearFieldError(providerSelect);
  clearFieldError(modelSelect);
  if (blockIfUnappliedJson()) return;
  if (!selectedProvider) {
    setFieldError(providerSelect, "Select or create a provider first.");
    providerSelect.focus();
    return;
  }
  if (!selectedModel) {
    setFieldError(modelSelect, "Select a model to delete.");
    modelSelect.focus();
    return;
  }
  const name = selectedModel;
  const provider = selectedProvider;
  const ok = await confirmDialog({
    title: `Delete model "${name}" from provider "${provider}"?`,
    message:
      "This removes the model capability entry from the form. It is not removed from disk until you save metadata.",
    confirmLabel: "Remove model",
    cancelLabel: "Cancel",
    danger: true,
  });
  if (!ok) return;
  delete models(provider)[name];
  selectedModel = null;
  renderAll();
  setStatus(
    `Removed model "${name}" from the form. Save metadata to write api.json.`
  );
}

let convertFinish = null;

function updateConvertPreview() {
  const target = $("convert-target").value;
  const plan = planConversion(metadataValue, target);
  const preview = $("convert-preview");
  const apply = $("convert-apply");
  const message = $("convert-message");
  const fromLabel = formatLabel(detectFormat(metadataValue));
  const toLabel = formatLabel(target);
  if (plan.ok) {
    apply.disabled = false;
    const parts = ["From " + fromLabel + " to " + toLabel + ". " + plan.message];
    if (plan.warnings && plan.warnings.length) {
      parts.push("Warning: " + plan.warnings.join(" "));
    }
    message.textContent = parts.join(" ");
    preview.textContent = JSON.stringify(plan.result, null, 2) + "\n";
  } else {
    apply.disabled = true;
    message.textContent = "From " + fromLabel + " to " + toLabel + ". " + plan.message;
    preview.textContent = "No conversion preview is available.";
  }
}

function openConvertDialog() {
  if (blockIfUnappliedJson()) return;
  const dialog = $("convert-dialog");
  if (convertFinish) convertFinish(false);
  const opener = document.activeElement;
  const targetSelect = $("convert-target");
  const applyButton = $("convert-apply");
  const cancelButton = $("convert-cancel");
  targetSelect.value = docFormat() === "wrapped" ? "direct" : "wrapped";
  let settled = false;
  const finish = (apply) => {
    if (settled) return;
    settled = true;
    targetSelect.removeEventListener("change", onTargetChange);
    applyButton.removeEventListener("click", onApply);
    cancelButton.removeEventListener("click", onCancel);
    dialog.removeEventListener("cancel", onDialogCancel);
    dialog.removeEventListener("close", onClose);
    const plan = apply ? planConversion(metadataValue, targetSelect.value) : null;
    if (dialog.open) dialog.close();
    convertFinish = null;
    if (opener && typeof opener.focus === "function" && opener.isConnected) {
      try {
        opener.focus();
      } catch (_) {
        // The opener may be gone after rerendering.
      }
    }
    if (plan && plan.ok) {
      applyDocument(plan.result);
      clearFormErrors($("metadata-form"));
      setStatus(
        "Converted metadata format in the form. Save metadata writes it to disk."
      );
    }
  };
  const onTargetChange = () => updateConvertPreview();
  const onApply = () => {
    const plan = planConversion(metadataValue, targetSelect.value);
    if (!plan.ok) return;
    finish(true);
  };
  const onCancel = () => finish(false);
  const onDialogCancel = (event) => {
    event.preventDefault();
    finish(false);
  };
  const onClose = () => finish(false);
  convertFinish = finish;
  targetSelect.addEventListener("change", onTargetChange);
  applyButton.addEventListener("click", onApply);
  cancelButton.addEventListener("click", onCancel);
  dialog.addEventListener("cancel", onDialogCancel);
  dialog.addEventListener("close", onClose);
  updateConvertPreview();
  dialog.showModal();
  targetSelect.focus();
}

function applyJson() {
  const textarea = $("metadata-contents");
  clearFieldError(textarea);
  let parsed;
  try {
    parsed = parseDocument(textarea.value);
  } catch (error) {
    const message =
      error instanceof SyntaxError
        ? "Invalid JSON: " + error.message
        : error instanceof Error
          ? error.message
          : String(error);
    setFieldError(textarea, message);
    textarea.focus();
    return;
  }
  applyDocument(parsed);
  clearFormErrors($("metadata-form"));
  setStatus("Applied JSON to the form. Save metadata writes it to disk.");
}

async function saveMetadata(event) {
  event.preventDefault();
  const form = $("metadata-form");
  clearFormErrors(form);
  const textarea = $("metadata-contents");
  const rendered = json();
  if (textarea.value !== rendered) {
    setFieldError(
      textarea,
      "The Advanced JSON text has unapplied changes. Apply JSON to form before saving, or restore the text."
    );
    textarea.focus();
    return;
  }
  const saveButton = $("save-metadata");
  setButtonBusy(saveButton, true, "Saving…");
  saving = true;
  let response;
  try {
    response = await api("/api/metadata", {
      method: "PUT",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ contents: rendered }),
    });
  } catch (error) {
    setButtonBusy(saveButton, false);
    saving = false;
    const box = showFormAlert(
      form,
      "Could not save API metadata.",
      error instanceof Error ? error.message : String(error)
    );
    box.focus();
    return;
  }
  setButtonBusy(saveButton, false);
  saving = false;
  if (isCancelled(response)) {
    setStatus("Save cancelled; no changes were written.");
    return;
  }
  if (!response.ok) {
    const box = showFormAlert(
      form,
      "Could not save API metadata.",
      await errorMessage(response)
    );
    box.focus();
    return;
  }
  let document;
  try {
    document = await response.json();
  } catch (error) {
    const box = showFormAlert(
      form,
      "Could not read the save response.",
      error instanceof Error ? error.message : String(error)
    );
    box.focus();
    return;
  }
  baseline = rendered;
  loaded = true;
  $("metadata-path").textContent = document.path || "";
  $("metadata-contents").value = rendered;
  clearFormErrors(form);
  setStatus("Saved API metadata.");
  updateFormatInfo();
  if (hooks && hooks.onSaved) await hooks.onSaved("metadata");
}

async function fetchMetadata(announce) {
  const mySeq = ++loadSeq;
  const form = $("metadata-form");
  let response;
  try {
    response = await api("/api/metadata");
  } catch (error) {
    if (mySeq !== loadSeq) return false;
    if (!loaded) $("metadata-path").textContent = "unavailable";
    showFormAlert(
      form,
      "Could not load API metadata.",
      error instanceof Error ? error.message : String(error)
    );
    return false;
  }
  if (mySeq !== loadSeq) return false;
  if (isCancelled(response)) {
    if (!loaded) $("metadata-path").textContent = "loading stopped";
    setStatus("Request cancelled.");
    return false;
  }
  if (!response.ok) {
    if (!loaded) $("metadata-path").textContent = "unavailable";
    showFormAlert(form, "Could not load API metadata.", await errorMessage(response));
    return false;
  }
  let document;
  try {
    document = await response.json();
  } catch (error) {
    if (mySeq !== loadSeq) return false;
    if (!loaded) $("metadata-path").textContent = "unavailable";
    showFormAlert(
      form,
      "Could not load API metadata.",
      error instanceof Error ? error.message : String(error)
    );
    return false;
  }
  if (mySeq !== loadSeq) return false;
  let parsed;
  try {
    parsed = parseDocument(document.contents);
  } catch (error) {
    metadataValue = {};
    selectedProvider = null;
    selectedModel = null;
    renderAll();
    baseline = json();
    loaded = true;
    $("metadata-path").textContent = document.path || "";
    showFormAlert(
      form,
      "Invalid metadata from disk.",
      error instanceof Error ? error.message : String(error)
    );
    return false;
  }
  applyDocument(parsed);
  baseline = json();
  loaded = true;
  $("metadata-path").textContent = document.path || "";
  clearFormErrors(form);
  if (announce) setStatus("Loaded API metadata from disk.");
  return true;
}

async function enter() {
  if (loaded) return;
  if (loadingPromise) return loadingPromise;
  loadingPromise = (async () => {
    $("metadata-path").textContent = "loading…";
    await fetchMetadata(false);
    loadingPromise = null;
  })();
  return loadingPromise;
}

async function reloadMetadata() {
  if (isDirty()) {
    const ok = await confirmDialog({
      title: "Reload API metadata from disk?",
      message: "Your unsaved changes to API metadata will be discarded.",
      confirmLabel: "Discard and reload",
      cancelLabel: "Keep editing",
      danger: true,
    });
    if (!ok) return;
  }
  await fetchMetadata(true);
}

function discard() {
  try {
    metadataValue = parseDocument(baseline);
  } catch (_) {
    metadataValue = {};
  }
  selectedProvider = null;
  selectedModel = null;
  renderAll();
  clearFormErrors($("metadata-form"));
  baseline = json();
}

function isDirty() {
  if (saving) return false;
  const rendered = json();
  return rendered !== baseline || $("metadata-contents").value !== rendered;
}

function describeDirty() {
  return "API metadata";
}

export function init(handlers) {
  hooks = handlers;
  const form = $("metadata-form");
  initErrorClearing(form);
  form.addEventListener("submit", saveMetadata);
  $("reload-metadata").addEventListener("click", reloadMetadata);
  $("metadata-provider").addEventListener("change", (event) => {
    $("fetched-models-field").hidden = true;
    fetchedModelIds = [];
    selectProvider(event.target.value);
  });
  $("metadata-copy-provider").addEventListener("change", () => {
    $("metadata-copy-model").value = "";
    renderCopySources();
  });
  $("metadata-copy-model").addEventListener("change", renderCopySources);
  $("copy-metadata-model").addEventListener("click", copyModelCapability);
  $("add-configured-provider").addEventListener("click", addConfiguredProvider);
  $("fetch-metadata-models").addEventListener("click", fetchConfiguredModels);
  $("use-fetched-model").addEventListener("click", useFetchedModel);
  $("fetched-models").addEventListener("change", () => {
    $("use-fetched-model").disabled = !$("fetched-models").value;
  });
  $("metadata-model").addEventListener("change", (event) =>
    selectModel(event.target.value)
  );
  $("new-metadata-provider").addEventListener("click", newProvider);
  $("save-metadata-provider").addEventListener("click", saveProvider);
  $("delete-metadata-provider").addEventListener("click", deleteProvider);
  $("new-metadata-model").addEventListener("click", newModel);
  $("save-metadata-model").addEventListener("click", saveModel);
  $("delete-metadata-model").addEventListener("click", deleteModel);
  $("apply-metadata-json").addEventListener("click", applyJson);
  $("convert-metadata").addEventListener("click", openConvertDialog);
  renderAll();
  baseline = json();
  loadConfiguredProviders();
}

export { enter, discard, isDirty, describeDirty };
