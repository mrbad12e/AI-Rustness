import {
  $,
  setStatus,
  confirmDialog,
  showListLoading,
  showListMessage,
  renderResourceList,
  setListSelection,
  showEditor,
  focusEditorHeading,
} from "./api.js";
import * as agents from "./agents.js";
import * as workflows from "./workflows.js";
import * as mcp from "./mcp.js";
import * as metadata from "./metadata.js";

const SECTIONS = {
  agents: {
    heading: "Agents",
    newLabel: "New agent",
    loading: "Loading agents…",
    empty: "No agents yet. Use New agent to create the first one.",
    formId: "agent-form",
    controller: agents,
    hasList: true,
  },
  workflows: {
    heading: "Workflows",
    newLabel: "New workflow",
    loading: "Loading workflows…",
    empty: "No workflows yet. Use New workflow to create the first one.",
    formId: "workflow-form",
    controller: workflows,
    hasList: true,
  },
  mcp: {
    heading: "MCP servers",
    newLabel: "New MCP server",
    loading: "Loading MCP servers…",
    empty: "No MCP servers yet. Use New MCP server to create the first one.",
    formId: "mcp-form",
    controller: mcp,
    hasList: true,
  },
  metadata: {
    heading: "API metadata",
    formId: "metadata-form",
    controller: metadata,
    hasList: false,
  },
};

let current = "agents";
let navSeq = 0;
let sectionSeq = 0;
let listItems = { agents: [], workflows: [], mcp: [] };
let selected = { agents: null, workflows: null, mcp: null };
let creating = { agents: false, workflows: false, mcp: false };

function isNarrow() {
  return window.matchMedia("(max-width: 820px)").matches;
}

function setEditorView(show) {
  $("main").classList.toggle("show-editor", Boolean(show));
}

function updateNav(section) {
  for (const button of document.querySelectorAll(".nav-item")) {
    if (button.dataset.section === section) {
      button.setAttribute("aria-current", "true");
    } else {
      button.removeAttribute("aria-current");
    }
  }
}

function setSectionChrome(section) {
  const config = SECTIONS[section];
  const main = $("main");
  main.classList.toggle("section-metadata", !config.hasList);
  showEditor(config.formId);
  if (config.hasList) {
    $("list-heading").textContent = config.heading;
    $("new-item").textContent = config.newLabel;
    $("new-item").hidden = false;
    $("resource-list").setAttribute("aria-label", config.heading);
  } else {
    $("new-item").hidden = true;
  }
}

async function confirmDiscard() {
  const controller = SECTIONS[current].controller;
  if (!controller || !controller.isDirty || !controller.isDirty()) return true;
  const discard = await confirmDialog({
    title: "Discard unsaved changes?",
    message: `You have unsaved changes to ${controller.describeDirty()}. If you continue, those changes will be lost.`,
    confirmLabel: "Discard changes",
    cancelLabel: "Keep editing",
    danger: true,
  });
  if (!discard) return false;
  if (controller.discard) await controller.discard();
  return true;
}

function renderListFor(section) {
  const config = SECTIONS[section];
  renderResourceList(listItems[section], {
    selectedName: selected[section],
    onOpen: (name) => selectResource(section, name),
    describe: config.controller.describe,
    label: config.heading,
  });
}

function focusSelectedResource() {
  const button = $("resource-list").querySelector('.resource-button[aria-current="true"]');
  if (button) {
    button.focus();
    return true;
  }
  return false;
}

function retryList(section) {
  return loadAndShowList(section, { autoSelect: true }).then((items) => {
    if (current !== section) return;
    if (items && !items.length) {
      $("new-item").focus();
    } else if (!focusSelectedResource()) {
      $("new-item").focus();
    }
  });
}

async function loadAndShowList(section, options) {
  const config = SECTIONS[section];
  const controller = config.controller;
  const opts = options || {};
  const mySeq = ++sectionSeq;
  showListLoading(config.loading);
  const result = await controller.loadList();
  if (mySeq !== sectionSeq || current !== section) return null;
  if (!result.ok) {
    showListMessage(result.message, {
      error: true,
      retry: () => retryList(section),
      retryLabel: "Retry",
    });
    return null;
  }
  listItems[section] = result.items;
  let currentSelection = selected[section];
  if (
    currentSelection &&
    !result.items.some((item) => item.name === currentSelection)
  ) {
    currentSelection = null;
    selected[section] = null;
  }
  if (!result.items.length) {
    selected[section] = null;
    creating[section] = true;
    showListMessage(config.empty, {});
    controller.startNew();
    if (isNarrow()) setEditorView(false);
    return result.items;
  }
  renderListFor(section);
  if (!currentSelection && opts.autoSelect && !creating[section]) {
    await openResource(section, result.items[0].name, {
      focus: false,
      openEditor: false,
    });
  }
  return result.items;
}

async function openResource(section, name, options) {
  const opts = options || {};
  if (current !== section) return false;
  const controller = SECTIONS[section].controller;
  const mySeq = ++navSeq;
  setStatus("");
  const ok = await controller.open(name);
  if (!ok || mySeq !== navSeq || current !== section) return false;
  selected[section] = name;
  creating[section] = false;
  setListSelection(name);
  if (opts.openEditor !== false) setEditorView(true);
  if (isNarrow() && opts.focus !== false && opts.openEditor !== false) {
    focusEditorHeading(SECTIONS[section].formId);
  }
  return true;
}

async function selectResource(section, name) {
  if (current !== section) return;
  if (selected[section] === name) {
    setEditorView(true);
    if (isNarrow()) focusEditorHeading(SECTIONS[section].formId);
    return;
  }
  if (!(await confirmDiscard())) return;
  await openResource(section, name, { focus: true });
}

async function requestNew() {
  const section = current;
  const config = SECTIONS[section];
  if (!config.hasList) return;
  if (!(await confirmDiscard())) return;
  setStatus("");
  navSeq++;
  config.controller.startNew();
  selected[section] = null;
  creating[section] = true;
  setListSelection(null);
  setEditorView(true);
  config.controller.focusFirstField();
}

async function enterSection(section) {
  setStatus("");
  navSeq++;
  sectionSeq++;
  current = section;
  updateNav(section);
  setSectionChrome(section);
  if (section === "metadata") {
    setEditorView(true);
    await metadata.enter();
    return;
  }
  creating[section] = false;
  setEditorView(false);
  await loadAndShowList(section, { autoSelect: true });
}

async function requestSection(section) {
  if (section === current) return;
  if (!(await confirmDiscard())) return;
  await enterSection(section);
}

async function handleSaved(section, name) {
  if (section === "metadata") return;
  selected[section] = name;
  creating[section] = false;
  if (current !== section) return;
  await loadAndShowList(section, { autoSelect: false });
}

async function handleDeleted(section, name) {
  if (section === "metadata") return;
  selected[section] = null;
  creating[section] = false;
  if (current !== section) return;
  const items = await loadAndShowList(section, { autoSelect: false });
  if (current !== section) return;
  if (items === null) {
    SECTIONS[section].controller.startNew();
    creating[section] = true;
    if (isNarrow()) setEditorView(false);
    const retry = $("list-state").querySelector("button");
    if (retry) retry.focus();
    return;
  }
  if (!items.length) {
    if (isNarrow()) setEditorView(false);
    $("new-item").focus();
    return;
  }
  const next = items[0].name;
  const ok = await openResource(section, next, { focus: false });
  if (!ok) return;
  if (isNarrow()) {
    focusEditorHeading(SECTIONS[section].formId);
  } else {
    focusSelectedResource();
  }
}

function init() {
  agents.init({
    onSaved: (name) => handleSaved("agents", name),
    onDeleted: (name) => handleDeleted("agents", name),
  });
  workflows.init({
    onSaved: (name) => handleSaved("workflows", name),
    onDeleted: (name) => handleDeleted("workflows", name),
  });
  mcp.init({
    onSaved: (name) => handleSaved("mcp", name),
    onDeleted: (name) => handleDeleted("mcp", name),
  });
  metadata.init({
    onSaved: async () => {},
  });

  for (const button of document.querySelectorAll(".nav-item")) {
    button.addEventListener("click", () => requestSection(button.dataset.section));
  }
  $("new-item").addEventListener("click", requestNew);
  $("back-to-list").addEventListener("click", () => {
    setEditorView(false);
    if (!focusSelectedResource()) $("new-item").focus();
  });

  window.addEventListener("beforeunload", (event) => {
    const controller = SECTIONS[current].controller;
    if (controller && controller.isDirty && controller.isDirty()) {
      event.preventDefault();
      event.returnValue = "";
    }
  });

  enterSection("agents").catch((error) => {
    setStatus(error instanceof Error ? error.message : String(error), true);
  });
}

init();
