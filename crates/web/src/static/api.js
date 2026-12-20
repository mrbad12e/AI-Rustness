// Shared browser helpers for the local dashboard.

export const $ = (id) => document.getElementById(id);

function token() {
  return sessionStorage.getItem("harness-web-token") || "";
}

export function setStatus(text, isError) {
  const el = $("status");
  el.textContent = text || "";
  el.className = isError ? "error" : "";
}

export async function api(path, options) {
  const opts = Object.assign({ method: "GET" }, options || {});
  opts.headers = Object.assign({}, opts.headers || {});
  const bearer = token();
  if (bearer) opts.headers["Authorization"] = "Bearer " + bearer;
  const response = await fetch(path, opts);
  if (response.status === 401) {
    const entered = prompt("This dashboard needs HARNESS_WEB_TOKEN. Enter the token:");
    if (entered) {
      sessionStorage.setItem("harness-web-token", entered);
      return api(path, options);
    }
  }
  return response;
}

export async function errorMessage(response) {
  try {
    const body = await response.json();
    return [body.error, body.detail].filter(Boolean).join(": ");
  } catch (_) {
    return "HTTP " + response.status;
  }
}

export function showEditor(which) {
  for (const id of ["agent-form", "workflow-form", "mcp-form", "metadata-form"]) {
    $(id).hidden = id !== which;
  }
}

export function linkList(id, items, onOpen) {
  const list = $(id);
  list.textContent = "";
  if (!items.length) {
    const item = document.createElement("li");
    item.textContent = "(none)";
    item.className = "empty";
    list.appendChild(item);
    return;
  }
  for (const entry of items) {
    const item = document.createElement("li");
    const link = document.createElement("a");
    link.href = "#";
    link.textContent = entry.name;
    link.title = entry.description || entry.command_line || "";
    link.addEventListener("click", (event) => {
      event.preventDefault();
      onOpen(entry.name);
    });
    item.appendChild(link);
    list.appendChild(item);
  }
}
