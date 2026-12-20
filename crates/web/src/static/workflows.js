import { $, setStatus, api, errorMessage, linkList } from "./api.js";

let selectedWorkflow = null;

export async function loadWorkflows() {
  const response = await api("/api/workflows");
  if (!response.ok) {
    setStatus(await errorMessage(response), true);
    return;
  }
  linkList("workflow-list", await response.json(), selectWorkflow);
}

export function clearWorkflowForm() {
  selectedWorkflow = null;
  $("workflow-title").textContent = "New workflow";
  $("workflow-form").reset();
  $("workflow-name").readOnly = false;
}

async function selectWorkflow(name) {
  const response = await api("/api/workflows/" + encodeURIComponent(name));
  if (!response.ok) {
    setStatus(await errorMessage(response), true);
    return;
  }
  const workflow = await response.json();
  selectedWorkflow = workflow.name;
  $("workflow-title").textContent = "Edit " + workflow.name;
  $("workflow-name").value = workflow.name;
  $("workflow-name").readOnly = true;
  $("workflow-description").value = workflow.description || "";
  $("workflow-steps").value = (workflow.steps || []).map((step) => step.command).join("\n");
  setStatus("");
}

async function saveWorkflow(event) {
  event.preventDefault();
  const name = selectedWorkflow || $("workflow-name").value.trim();
  if (!name) {
    setStatus("Name is required.", true);
    return;
  }
  const steps = $("workflow-steps").value.split("\n").map((line) => line.trim()).filter(Boolean);
  const response = await api("/api/workflows/" + encodeURIComponent(name), {
    method: "PUT",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ name, description: $("workflow-description").value, steps }),
  });
  if (!response.ok) {
    setStatus(await errorMessage(response), true);
    return;
  }
  const saved = await response.json();
  setStatus("Saved workflow " + saved.name + ".");
  await loadWorkflows();
  await selectWorkflow(saved.name);
}

async function deleteWorkflow() {
  if (!selectedWorkflow) {
    setStatus("Select a workflow to delete.", true);
    return;
  }
  if (!confirm("Delete workflow '" + selectedWorkflow + "'?")) return;
  const response = await api("/api/workflows/" + encodeURIComponent(selectedWorkflow), { method: "DELETE" });
  if (!response.ok) {
    setStatus(await errorMessage(response), true);
    return;
  }
  setStatus("Deleted workflow " + selectedWorkflow + ".");
  clearWorkflowForm();
  await loadWorkflows();
}

export function initWorkflows() {
  $("new-workflow").addEventListener("click", () => {
    clearWorkflowForm();
    $("workflow-name").focus();
    setStatus("");
  });
  $("workflow-form").addEventListener("submit", saveWorkflow);
  $("delete-workflow").addEventListener("click", deleteWorkflow);
}
