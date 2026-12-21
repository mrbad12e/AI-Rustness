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

let hooks = null;
let selectedWorkflow = null;
let savedWorkflow = null;
let seq = 0;
let applying = false;
let baseline = "";

function setWorkflowMode(name) {
  $("workflow-title").textContent = name ? `Edit workflow "${name}"` : "New workflow";
  $("workflow-mode").textContent = name ? "Workflows · Editing" : "Workflows · Creating";
  $("workflow-name").readOnly = Boolean(name);
  $("delete-workflow").hidden = !name;
}

function parseSteps(text) {
  return text
    .split(/\r?\n/)
    .filter((line) => line.trim() !== "");
}

function collectWorkflow() {
  return {
    name: $("workflow-name").value.trim(),
    description: $("workflow-description").value,
    steps: parseSteps($("workflow-steps").value),
  };
}

function snapshot() {
  return JSON.stringify(collectWorkflow());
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

function fillWorkflow(workflow) {
  $("workflow-form").reset();
  $("workflow-name").value = workflow.name;
  $("workflow-description").value = workflow.description || "";
  $("workflow-steps").value = (workflow.steps || [])
    .map((step) => step.command)
    .join("\n");
}

function startNew() {
  seq++;
  selectedWorkflow = null;
  savedWorkflow = null;
  applying = false;
  const form = $("workflow-form");
  form.reset();
  setWorkflowMode(null);
  clearFormErrors(form);
  baseline = snapshot();
}

async function open(name) {
  const mySeq = ++seq;
  const response = await api("/api/workflows/" + encodeURIComponent(name));
  if (mySeq !== seq) return false;
  if (isCancelled(response)) {
    setStatus("Request cancelled.");
    return false;
  }
  if (!response.ok) {
    setStatus(await errorMessage(response), true);
    return false;
  }
  const workflow = await response.json();
  if (mySeq !== seq) return false;
  applying = true;
  fillWorkflow(workflow);
  selectedWorkflow = workflow.name;
  savedWorkflow = workflow;
  setWorkflowMode(workflow.name);
  clearFormErrors($("workflow-form"));
  baseline = snapshot();
  applying = false;
  return true;
}

async function saveWorkflow(event) {
  event.preventDefault();
  const form = $("workflow-form");
  clearFormErrors(form);
  const nameInput = $("workflow-name");
  const stepsInput = $("workflow-steps");
  const editingName = selectedWorkflow;
  const name = editingName || nameInput.value.trim();
  const steps = parseSteps(stepsInput.value);
  const errors = [];
  if (!name) errors.push({ field: nameInput, message: "Enter a workflow name." });
  else {
    const problem = nameProblem(name);
    if (problem && !editingName) errors.push({ field: nameInput, message: problem });
  }
  if (!steps.length) {
    errors.push({
      field: stepsInput,
      message: "Enter at least one command, with one command per line.",
    });
  }
  if (errors.length) {
    reportFormErrors(form, errors, "Check the form to save this workflow.");
    return;
  }
  const body = collectWorkflow();
  body.name = name;
  const saveButton = $("save-workflow");
  const deleteButton = $("delete-workflow");
  setButtonBusy(saveButton, true, "Saving…");
  deleteButton.disabled = true;
  let response;
  try {
    response = await api("/api/workflows/" + encodeURIComponent(name), {
      method: "PUT",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body),
    });
  } catch (error) {
    setButtonBusy(saveButton, false);
    deleteButton.disabled = false;
    const box = showFormAlert(
      form,
      "Could not save workflow.",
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
      editingName ? `Could not save workflow "${name}".` : "Could not create workflow.",
      await errorMessage(response)
    );
    box.focus();
    return;
  }
  const saved = await response.json();
  applying = true;
  fillWorkflow(saved);
  selectedWorkflow = saved.name;
  savedWorkflow = saved;
  setWorkflowMode(saved.name);
  clearFormErrors(form);
  baseline = snapshot();
  applying = false;
  setStatus(`Saved workflow "${saved.name}".`);
  if (hooks && hooks.onSaved) await hooks.onSaved(saved.name);
}

async function deleteWorkflow() {
  const name = selectedWorkflow;
  if (!name) {
    setFieldError($("workflow-name"), "Select a workflow to delete.");
    return;
  }
  const ok = await confirmDialog({
    title: `Delete workflow "${name}"?`,
    message: "This removes the workflow file from disk. This action cannot be undone.",
    confirmLabel: "Delete workflow",
    cancelLabel: "Cancel",
    danger: true,
  });
  if (!ok) return;
  const form = $("workflow-form");
  const deleteButton = $("delete-workflow");
  const saveButton = $("save-workflow");
  setButtonBusy(deleteButton, true, "Deleting…");
  saveButton.disabled = true;
  let response;
  try {
    response = await api("/api/workflows/" + encodeURIComponent(name), {
      method: "DELETE",
    });
  } catch (error) {
    setButtonBusy(deleteButton, false);
    saveButton.disabled = false;
    const box = showFormAlert(
      form,
      `Could not delete workflow "${name}".`,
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
      `Could not delete workflow "${name}".`,
      await errorMessage(response)
    );
    box.focus();
    return;
  }
  setStatus(`Deleted workflow "${name}".`);
  if (hooks && hooks.onDeleted) await hooks.onDeleted(name);
}

function discard() {
  if (!savedWorkflow) {
    startNew();
    return;
  }
  applying = true;
  fillWorkflow(savedWorkflow);
  selectedWorkflow = savedWorkflow.name;
  setWorkflowMode(savedWorkflow.name);
  clearFormErrors($("workflow-form"));
  baseline = snapshot();
  applying = false;
}

function isDirty() {
  if (applying) return false;
  return snapshot() !== baseline;
}

function describeDirty() {
  return selectedWorkflow ? `workflow "${selectedWorkflow}"` : "the new workflow form";
}

function describe(item) {
  return item.description || "No description";
}

function focusFirstField() {
  $("workflow-name").focus();
}

async function loadList() {
  let response;
  try {
    response = await api("/api/workflows");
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
  const form = $("workflow-form");
  initErrorClearing(form);
  form.addEventListener("submit", saveWorkflow);
  $("delete-workflow").addEventListener("click", deleteWorkflow);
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
