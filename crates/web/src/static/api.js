// Shared browser helpers for the local dashboard.

export const $ = (id) => document.getElementById(id);

const TOKEN_KEY = "harness-web-token";

function storedToken() {
  return sessionStorage.getItem(TOKEN_KEY) || "";
}

export function setStatus(text, isError) {
  const info = $("status");
  const alert = $("status-alert");
  if (isError) {
    info.textContent = "";
    alert.textContent = text || "";
  } else {
    alert.textContent = "";
    info.textContent = text || "";
  }
}

let pendingToken = null;

function askForToken() {
  if (pendingToken) return pendingToken;
  pendingToken = new Promise((resolve) => {
    const dialog = $("token-dialog");
    const form = $("token-form");
    const input = $("token-input");
    const error = $("token-error");
    const cancel = $("token-cancel");
    const opener = document.activeElement;
    let settled = false;

    input.value = "";
    input.removeAttribute("aria-invalid");
    error.textContent = "";
    error.hidden = true;

    const finish = (value) => {
      if (settled) return;
      settled = true;
      form.removeEventListener("submit", onSubmit);
      cancel.removeEventListener("click", onCancel);
      dialog.removeEventListener("cancel", onDialogCancel);
      dialog.removeEventListener("close", onClose);
      if (dialog.open) dialog.close();
      pendingToken = null;
      if (opener && typeof opener.focus === "function" && opener.isConnected) {
        opener.focus();
      }
      resolve(value);
    };
    const onSubmit = (event) => {
      event.preventDefault();
      const value = input.value.trim();
      if (!value) {
        error.textContent = "Error: Enter the access token.";
        error.hidden = false;
        input.setAttribute("aria-invalid", "true");
        input.focus();
        return;
      }
      finish(value);
    };
    const onCancel = () => finish(null);
    const onDialogCancel = (event) => {
      event.preventDefault();
      finish(null);
    };
    const onClose = () => finish(null);

    form.addEventListener("submit", onSubmit);
    cancel.addEventListener("click", onCancel);
    dialog.addEventListener("cancel", onDialogCancel);
    dialog.addEventListener("close", onClose);
    dialog.showModal();
    input.focus();
  });
  return pendingToken;
}

function cancelledResponse() {
  return {
    ok: false,
    status: 401,
    cancelled: true,
    json: async () => ({
      error: "cancelled",
      detail: "The access token was not entered.",
    }),
  };
}

export function isCancelled(response) {
  return Boolean(response && response.cancelled);
}

export async function api(path, options) {
  const opts = Object.assign({ method: "GET" }, options || {});
  const init = Object.assign({}, opts);
  init.headers = Object.assign({}, opts.headers || {});
  const bearer = storedToken();
  if (bearer) init.headers["Authorization"] = "Bearer " + bearer;
  const response = await fetch(path, init);
  if (response.status !== 401) return response;
  const entered = await askForToken();
  if (!entered) return cancelledResponse();
  sessionStorage.setItem(TOKEN_KEY, entered);
  const retryInit = Object.assign({}, init);
  retryInit.headers = Object.assign({}, init.headers, {
    Authorization: "Bearer " + entered,
  });
  const retried = await fetch(path, retryInit);
  if (retried.status === 401) sessionStorage.removeItem(TOKEN_KEY);
  return retried;
}

export async function errorMessage(response) {
  try {
    const body = await response.json();
    return [body.error, body.detail].filter(Boolean).join(": ");
  } catch (_) {
    return "HTTP " + response.status;
  }
}

let confirmState = null;

export function confirmDialog(options) {
  const dialog = $("confirm-dialog");
  if (confirmState) confirmState.finish(false);
  return new Promise((resolve) => {
    const title = $("confirm-title");
    const message = $("confirm-message");
    const accept = $("confirm-accept");
    const cancel = $("confirm-cancel");
    const opener = document.activeElement;

    title.textContent = options.title || "Confirm";
    message.textContent = options.message || "";
    accept.textContent = options.confirmLabel || "Confirm";
    cancel.textContent = options.cancelLabel || "Cancel";
    accept.classList.toggle("danger-solid", options.danger !== false);
    accept.classList.toggle("primary", options.danger === false);

    let settled = false;
    const finish = (value) => {
      if (settled) return;
      settled = true;
      accept.removeEventListener("click", onAccept);
      cancel.removeEventListener("click", onCancel);
      dialog.removeEventListener("cancel", onDialogCancel);
      dialog.removeEventListener("close", onClose);
      confirmState = null;
      if (dialog.open) dialog.close();
      if (opener && typeof opener.focus === "function" && opener.isConnected) {
        try {
          opener.focus();
        } catch (_) {
          // The opener may have been removed by the action.
        }
      }
      resolve(value);
    };
    const onAccept = () => finish(true);
    const onCancel = () => finish(false);
    const onDialogCancel = (event) => {
      event.preventDefault();
      finish(false);
    };
    const onClose = () => finish(false);

    confirmState = { finish };
    accept.addEventListener("click", onAccept);
    cancel.addEventListener("click", onCancel);
    dialog.addEventListener("cancel", onDialogCancel);
    dialog.addEventListener("close", onClose);
    dialog.showModal();
    cancel.focus();
  });
}

function setAriaDescribedBy(input, id) {
  const ids = (input.getAttribute("aria-describedby") || "")
    .split(/\s+/)
    .filter(Boolean);
  if (!ids.includes(id)) ids.push(id);
  input.setAttribute("aria-describedby", ids.join(" "));
}

function removeSummaryEntry(fieldId) {
  const summary = document.querySelector(".error-summary");
  if (!summary) return;
  for (const link of summary.querySelectorAll("a[data-field-id]")) {
    if (link.dataset.fieldId !== fieldId) continue;
    const item = link.closest("li");
    if (item) item.remove();
  }
  if (!summary.querySelector("li")) summary.remove();
}

export function clearFieldError(input) {
  if (!input || !input.id) return;
  const errorId = input.id + "-error";
  const existing = document.getElementById(errorId);
  if (existing && existing.classList.contains("field-error")) existing.remove();
  input.removeAttribute("aria-invalid");
  const ids = (input.getAttribute("aria-describedby") || "")
    .split(/\s+/)
    .filter((id) => id && id !== errorId);
  if (ids.length) input.setAttribute("aria-describedby", ids.join(" "));
  else input.removeAttribute("aria-describedby");
  removeSummaryEntry(input.id);
}

export function setFieldError(input, message) {
  if (!input || !input.id) return;
  clearFieldError(input);
  const id = input.id + "-error";
  const error = document.createElement("p");
  error.id = id;
  error.className = "field-error";
  error.textContent = "Error: " + message;
  const host =
    input.closest(".rule-field") ||
    input.closest(".field-inline") ||
    input;
  host.insertAdjacentElement("afterend", error);
  input.setAttribute("aria-invalid", "true");
  setAriaDescribedBy(input, id);
}

export function clearFormErrors(form) {
  for (const el of form.querySelectorAll(".field-error")) el.remove();
  for (const el of form.querySelectorAll(".error-summary")) el.remove();
  for (const input of form.querySelectorAll('[aria-invalid="true"]')) {
    input.removeAttribute("aria-invalid");
    if (!input.id) continue;
    const errorId = input.id + "-error";
    const ids = (input.getAttribute("aria-describedby") || "")
      .split(/\s+/)
      .filter((id) => id && id !== errorId);
    if (ids.length) input.setAttribute("aria-describedby", ids.join(" "));
    else input.removeAttribute("aria-describedby");
  }
}

export function reportFormErrors(form, errors, title) {
  clearFormErrors(form);
  if (!errors.length) return;
  for (const error of errors) {
    if (error.field) setFieldError(error.field, error.message);
  }
  if (errors.length === 1 && errors[0].field && !errors[0].unlinked) {
    errors[0].field.focus();
    return;
  }
  const summary = document.createElement("div");
  summary.className = "error-summary";
  summary.setAttribute("role", "alert");
  summary.tabIndex = -1;
  const heading = document.createElement("p");
  heading.className = "error-summary-title";
  heading.textContent = title || "There is a problem";
  const list = document.createElement("ul");
  for (const error of errors) {
    const item = document.createElement("li");
    if (error.field && error.field.id) {
      const link = document.createElement("a");
      link.href = "#" + error.field.id;
      link.dataset.fieldId = error.field.id;
      link.textContent = error.message;
      link.addEventListener("click", (event) => {
        event.preventDefault();
        error.field.focus();
      });
      item.appendChild(link);
    } else {
      item.textContent = error.message;
    }
    list.appendChild(item);
  }
  summary.append(heading, list);
  form.prepend(summary);
  summary.focus();
}

export function showFormAlert(form, title, detail) {
  clearFormErrors(form);
  const box = document.createElement("div");
  box.className = "error-summary";
  box.setAttribute("role", "alert");
  box.tabIndex = -1;
  const heading = document.createElement("p");
  heading.className = "error-summary-title";
  heading.textContent = title;
  box.appendChild(heading);
  if (detail) {
    const body = document.createElement("p");
    body.className = "error-detail";
    body.textContent = detail;
    box.appendChild(body);
  }
  form.prepend(box);
  return box;
}

export function initErrorClearing(form) {
  const clear = (event) => {
    const input = event.target;
    if (
      input &&
      typeof input.getAttribute === "function" &&
      input.getAttribute("aria-invalid") === "true"
    ) {
      clearFieldError(input);
    }
  };
  form.addEventListener("input", clear);
  form.addEventListener("change", clear);
}

export function setButtonBusy(button, busy, busyLabel) {
  if (!button) return;
  if (busy) {
    if (!button.dataset.idleLabel) {
      button.dataset.idleLabel = button.textContent;
    }
    button.textContent = busyLabel || "Working…";
    button.disabled = true;
    button.setAttribute("aria-busy", "true");
  } else {
    if (button.dataset.idleLabel) {
      button.textContent = button.dataset.idleLabel;
      delete button.dataset.idleLabel;
    }
    button.disabled = false;
    button.removeAttribute("aria-busy");
  }
}

export function showListLoading(message) {
  const state = $("list-state");
  const list = $("resource-list");
  state.hidden = false;
  state.className = "list-state";
  state.setAttribute("role", "status");
  state.textContent = message;
  list.textContent = "";
  list.hidden = true;
}

export function showListMessage(message, options) {
  const opts = options || {};
  const state = $("list-state");
  const list = $("resource-list");
  list.textContent = "";
  list.hidden = true;
  state.hidden = false;
  state.className = "list-state" + (opts.error ? " is-error" : "");
  state.setAttribute("role", opts.error ? "alert" : "status");
  state.textContent = "";
  const text = document.createElement("p");
  text.textContent = message;
  state.appendChild(text);
  if (opts.retry) {
    const button = document.createElement("button");
    button.type = "button";
    button.textContent = opts.retryLabel || "Retry";
    button.addEventListener("click", opts.retry);
    state.appendChild(button);
  }
}

export function renderResourceList(items, options) {
  const { selectedName, onOpen, describe, label } = options;
  const state = $("list-state");
  const list = $("resource-list");
  state.hidden = true;
  state.textContent = "";
  list.hidden = false;
  if (label) list.setAttribute("aria-label", label);
  list.textContent = "";
  for (const entry of items) {
    const item = document.createElement("li");
    const button = document.createElement("button");
    button.type = "button";
    button.className = "resource-button";
    button.dataset.name = entry.name;
    if (entry.name === selectedName) button.setAttribute("aria-current", "true");
    const name = document.createElement("span");
    name.className = "resource-name";
    name.textContent = entry.name;
    const secondary = document.createElement("span");
    secondary.className = "resource-secondary";
    secondary.textContent = describe(entry) || "";
    button.append(name, secondary);
    button.addEventListener("click", () => onOpen(entry.name));
    item.appendChild(button);
    list.appendChild(item);
  }
}

export function setListSelection(selectedName) {
  for (const button of $("resource-list").querySelectorAll(".resource-button")) {
    if (button.dataset.name === selectedName) {
      button.setAttribute("aria-current", "true");
    } else {
      button.removeAttribute("aria-current");
    }
  }
}

export function showEditor(which) {
  for (const id of ["agent-form", "workflow-form", "mcp-form", "metadata-form"]) {
    $(id).hidden = id !== which;
  }
}

export function focusEditorHeading(formId) {
  const form = $(formId);
  if (!form) return;
  const heading = form.querySelector("h2");
  if (heading) heading.focus();
}
