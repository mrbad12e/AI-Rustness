// Plain browser code for the local dashboard. No build step.
(function () {
  "use strict";

  const $ = (id) => document.getElementById(id);
  let selectedAgent = null;
  let selectedWorkflow = null;
  let selectedMcp = null;
  let providers = [];

  const KINDS = [
    { value: "ReadFile", label: "Read file" },
    { value: "WriteFile", label: "Write file" },
    { value: "RunCommand", label: "Run command" },
    { value: "Network", label: "Network" },
    { value: "Tool", label: "Tool" },
  ];

  function token() {
    return sessionStorage.getItem("harness-web-token") || "";
  }

  function setStatus(text, isError) {
    const el = $("status");
    el.textContent = text || "";
    el.className = isError ? "error" : "";
  }

  async function api(path, options) {
    const opts = Object.assign({ method: "GET" }, options || {});
    opts.headers = Object.assign({}, opts.headers || {});
    const bearer = token();
    if (bearer) opts.headers["Authorization"] = "Bearer " + bearer;
    let response = await fetch(path, opts);
    if (response.status === 401) {
      const entered = prompt("This dashboard needs HARNESS_WEB_TOKEN. Enter the token:");
      if (entered) {
        sessionStorage.setItem("harness-web-token", entered);
        return api(path, options);
      }
    }
    return response;
  }

  async function errorMessage(response) {
    try {
      const body = await response.json();
      return [body.error, body.detail].filter(Boolean).join(": ");
    } catch (_) {
      return "HTTP " + response.status;
    }
  }

  async function loadProviders() {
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

  // ---------------------------------------------------------------- editors

  function showEditor(which) {
    for (const id of ["agent-form", "workflow-form", "mcp-form", "metadata-form"]) {
      $(id).hidden = id !== which;
    }
  }

  // A rule is stored as { kind, pattern, allow } where allow is true, false,
  // or "ask". The rows below edit that shape directly.
  function decisionOf(rule) {
    if (rule.allow === true) return "allow";
    if (rule.allow === "ask") return "ask";
    return "deny";
  }

  function addRuleRow(containerId, rule, allowAskOnly) {
    const ruleValue = rule && rule.kind ? rule.kind : "ReadFile";
    const pattern = rule && rule.pattern ? rule.pattern : "";
    const decision = rule ? decisionOf(rule) : allowAskOnly ? "deny" : "allow";

    const row = document.createElement("div");
    row.className = "rule-row";

    const kind = document.createElement("select");
    kind.className = "rule-kind";
    for (const item of KINDS) {
      const option = document.createElement("option");
      option.value = item.value;
      option.textContent = item.label;
      kind.appendChild(option);
    }
    kind.value = ruleValue;

    const patternInput = document.createElement("input");
    patternInput.className = "rule-pattern";
    patternInput.type = "text";
    patternInput.placeholder = "glob pattern, e.g. /** or cargo *";
    patternInput.value = pattern;

    const decisionSelect = document.createElement("select");
    decisionSelect.className = "rule-decision";
    const choices = allowAskOnly
      ? [
          { value: "deny", label: "Deny" },
          { value: "ask", label: "Ask" },
        ]
      : [
          { value: "allow", label: "Allow" },
          { value: "ask", label: "Ask" },
          { value: "deny", label: "Deny" },
        ];
    for (const choice of choices) {
      const option = document.createElement("option");
      option.value = choice.value;
      option.textContent = choice.label;
      decisionSelect.appendChild(option);
    }
    decisionSelect.value = allowAskOnly && decision === "allow" ? "deny" : decision;

    const remove = document.createElement("button");
    remove.type = "button";
    remove.className = "remove";
    remove.textContent = "Remove";
    remove.addEventListener("click", () => row.remove());

    row.appendChild(kind);
    row.appendChild(patternInput);
    row.appendChild(decisionSelect);
    row.appendChild(remove);
    $(containerId).appendChild(row);
  }

  function fillRules(containerId, rules, allowAskOnly) {
    $(containerId).textContent = "";
    for (const rule of rules || []) addRuleRow(containerId, rule, allowAskOnly);
  }

  function collectRules(containerId) {
    const rules = [];
    for (const row of $(containerId).children) {
      const pattern = row.querySelector(".rule-pattern").value.trim();
      if (!pattern) continue;
      const decision = row.querySelector(".rule-decision").value;
      const allow = decision === "allow" ? true : decision === "ask" ? "ask" : false;
      rules.push({
        kind: row.querySelector(".rule-kind").value,
        pattern: pattern,
        allow: allow,
      });
    }
    return rules;
  }

  // ----------------------------------------------------------------- agents

  async function loadAgents() {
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

  function clearAgentForm() {
    selectedAgent = null;
    $("agent-title").textContent = "New agent";
    $("agent-form").reset();
    $("agent-name").readOnly = false;
    $("agent-model").value = "";
    updateModelChoices("");
    $("agent-thinking").value = "";
    $("agent-effort").value = "";
    fillRules("agent-rules", [], false);
    showEditor("agent-form");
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
    $("agent-thinking").value =
      agent.thinking === true ? "true" : agent.thinking === false ? "false" : "";
    $("agent-effort").value = agent.effort || "";
    fillRules("agent-rules", agent.permissions || [], false);
    showEditor("agent-form");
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
    const response = await api("/api/agents/" + encodeURIComponent(selectedAgent), {
      method: "DELETE",
    });
    if (!response.ok) {
      setStatus(await errorMessage(response), true);
      return;
    }
    setStatus("Deleted agent " + selectedAgent + ".");
    clearAgentForm();
    await loadAgents();
  }

  // -------------------------------------------------------------- workflows

  function linkList(id, items, onOpen) {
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

  async function loadWorkflows() {
    const response = await api("/api/workflows");
    if (!response.ok) {
      setStatus(await errorMessage(response), true);
      return;
    }
    linkList("workflow-list", await response.json(), (name) => selectWorkflow(name));
  }

  function clearWorkflowForm() {
    selectedWorkflow = null;
    $("workflow-title").textContent = "New workflow";
    $("workflow-form").reset();
    $("workflow-name").readOnly = false;
    showEditor("workflow-form");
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
    $("workflow-steps").value = (workflow.steps || [])
      .map((step) => step.command)
      .join("\n");
    showEditor("workflow-form");
    setStatus("");
  }

  async function saveWorkflow(event) {
    event.preventDefault();
    const name = selectedWorkflow || $("workflow-name").value.trim();
    if (!name) {
      setStatus("Name is required.", true);
      return;
    }
    const steps = $("workflow-steps")
      .value.split("\n")
      .map((line) => line.trim())
      .filter((line) => line.length > 0);
    const response = await api("/api/workflows/" + encodeURIComponent(name), {
      method: "PUT",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        name: name,
        description: $("workflow-description").value,
        steps: steps,
      }),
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
    const response = await api("/api/workflows/" + encodeURIComponent(selectedWorkflow), {
      method: "DELETE",
    });
    if (!response.ok) {
      setStatus(await errorMessage(response), true);
      return;
    }
    setStatus("Deleted workflow " + selectedWorkflow + ".");
    clearWorkflowForm();
    await loadWorkflows();
  }

  // -------------------------------------------------------------------- MCP

  async function loadMcp() {
    const response = await api("/api/mcp");
    if (!response.ok) {
      setStatus(await errorMessage(response), true);
      return;
    }
    linkList("mcp-list", await response.json(), (name) => selectMcp(name));
  }

  function clearMcpForm() {
    selectedMcp = null;
    $("mcp-title").textContent = "New MCP server";
    $("mcp-form").reset();
    $("mcp-name").readOnly = false;
    $("mcp-scope").value = "project";
    fillRules("mcp-rules", [], true);
    showEditor("mcp-form");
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
    $("mcp-env").value = Object.entries(server.env || {})
      .map(([key, value]) => key + "=" + value)
      .join("\n");
    fillRules("mcp-rules", server.permissions || [], true);
    showEditor("mcp-form");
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
        args: $("mcp-args")
          .value.split("\n")
          .map((line) => line.trim())
          .filter((line) => line.length > 0),
        env: env,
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
    const response = await api("/api/mcp/" + encodeURIComponent(selectedMcp), {
      method: "DELETE",
    });
    if (!response.ok) {
      setStatus(await errorMessage(response), true);
      return;
    }
    setStatus("Deleted MCP server " + selectedMcp + ".");
    clearMcpForm();
    await loadMcp();
  }

  // ---------------------------------------------------------- API metadata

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
  let selectedMetadataProvider = null;
  let selectedMetadataModel = null;

  function metadataProviders() {
    if (metadataWrapped) {
      if (!metadataValue.providers || typeof metadataValue.providers !== "object" || Array.isArray(metadataValue.providers)) {
        metadataValue.providers = {};
      }
      return metadataValue.providers;
    }
    return metadataValue;
  }

  function providerModels(name) {
    const providersByName = metadataProviders();
    const provider = providersByName[name];
    if (!provider || typeof provider !== "object" || Array.isArray(provider)) {
      providersByName[name] = { models: {} };
    } else if (!provider.models || typeof provider.models !== "object" || Array.isArray(provider.models)) {
      provider.models = {};
    }
    return providersByName[name].models;
  }

  function metadataJson() {
    return JSON.stringify(metadataValue, null, 2) + "\n";
  }

  function loadMetadataValue(contents) {
    const parsed = JSON.parse(contents);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
      throw new Error("api.json must contain a JSON object.");
    }
    metadataValue = parsed;
    metadataWrapped = Object.prototype.hasOwnProperty.call(parsed, "providers") &&
      parsed.providers && typeof parsed.providers === "object" && !Array.isArray(parsed.providers);
    selectedMetadataProvider = null;
    selectedMetadataModel = null;
    renderMetadata();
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
      label.appendChild(checkbox);
      label.appendChild(document.createTextNode(effort.label));
      container.appendChild(label);
    }
  }

  function selectedEfforts() {
    return Array.from($("metadata-efforts").querySelectorAll("input:checked"), (input) => input.value);
  }

  function renderMetadataProviders() {
    const select = $("metadata-provider");
    select.textContent = "";
    for (const name of Object.keys(metadataProviders()).sort()) {
      const option = document.createElement("option");
      option.value = name;
      option.textContent = name;
      select.appendChild(option);
    }
    if (selectedMetadataProvider && metadataProviders()[selectedMetadataProvider]) {
      select.value = selectedMetadataProvider;
    } else {
      selectedMetadataProvider = null;
      select.selectedIndex = -1;
    }
    $("metadata-provider-name").value = selectedMetadataProvider || "";
  }

  function renderMetadataModels() {
    const select = $("metadata-model");
    select.textContent = "";
    const models = selectedMetadataProvider ? providerModels(selectedMetadataProvider) : {};
    for (const name of Object.keys(models).sort()) {
      const option = document.createElement("option");
      option.value = name;
      option.textContent = name;
      select.appendChild(option);
    }
    if (selectedMetadataModel && models[selectedMetadataModel]) {
      select.value = selectedMetadataModel;
      fillMetadataModelForm();
    } else {
      selectedMetadataModel = null;
      select.selectedIndex = -1;
      clearMetadataModelForm();
    }
  }

  function clearMetadataModelForm() {
    $("metadata-model-id").value = "";
    $("metadata-model-docs").value = "";
    renderEfforts([]);
  }

  function fillMetadataModelForm() {
    const model = providerModels(selectedMetadataProvider)[selectedMetadataModel] || {};
    $("metadata-model-id").value = selectedMetadataModel || "";
    $("metadata-model-docs").value = model.docs || "";
    renderEfforts(model.efforts || []);
  }

  function renderMetadata() {
    $("metadata-format").value = metadataWrapped ? "wrapped" : "direct";
    renderMetadataProviders();
    renderMetadataModels();
    $("metadata-contents").value = metadataJson();
  }

  function selectMetadataProvider(name) {
    selectedMetadataProvider = name || null;
    selectedMetadataModel = null;
    renderMetadataProviders();
    renderMetadataModels();
  }

  function selectMetadataModel(name) {
    selectedMetadataModel = name || null;
    renderMetadataModels();
  }

  function newMetadataProvider() {
    selectedMetadataProvider = null;
    selectedMetadataModel = null;
    renderMetadataProviders();
    renderMetadataModels();
    $("metadata-provider-name").focus();
  }

  function saveMetadataProvider() {
    const name = $("metadata-provider-name").value.trim();
    if (!name) {
      setStatus("Provider name is required.", true);
      return;
    }
    const providersByName = metadataProviders();
    const oldName = selectedMetadataProvider;
    if (oldName && oldName !== name) {
      if (providersByName[name]) {
        setStatus("A provider with that name already exists.", true);
        return;
      }
      providersByName[name] = providersByName[oldName];
      delete providersByName[oldName];
    } else if (!providersByName[name]) {
      providersByName[name] = { models: {} };
    }
    selectedMetadataProvider = name;
    selectedMetadataModel = null;
    renderMetadata();
    setStatus("Provider ready. Add a model capability.");
  }

  function deleteMetadataProvider() {
    if (!selectedMetadataProvider) {
      setStatus("Select a provider to delete.", true);
      return;
    }
    if (!confirm("Delete provider '" + selectedMetadataProvider + "' and all its model metadata?")) return;
    delete metadataProviders()[selectedMetadataProvider];
    selectedMetadataProvider = null;
    selectedMetadataModel = null;
    renderMetadata();
    setStatus("Deleted provider metadata.");
  }

  function newMetadataModel() {
    if (!selectedMetadataProvider) {
      setStatus("Select or create a provider first.", true);
      return;
    }
    selectedMetadataModel = null;
    $("metadata-model").selectedIndex = -1;
    clearMetadataModelForm();
    $("metadata-model-id").focus();
  }

  function saveMetadataModel() {
    if (!selectedMetadataProvider) {
      setStatus("Select or create a provider first.", true);
      return;
    }
    const name = $("metadata-model-id").value.trim();
    if (!name) {
      setStatus("Model ID is required.", true);
      return;
    }
    const models = providerModels(selectedMetadataProvider);
    const oldName = selectedMetadataModel;
    if (oldName && oldName !== name) {
      if (models[name]) {
        setStatus("A model with that ID already exists.", true);
        return;
      }
      models[name] = models[oldName];
      delete models[oldName];
    }
    const old = models[name] && typeof models[name] === "object" ? models[name] : {};
    const model = Object.assign({}, old, { efforts: selectedEfforts() });
    const docs = $("metadata-model-docs").value.trim();
    if (docs) model.docs = docs;
    else delete model.docs;
    models[name] = model;
    selectedMetadataModel = name;
    renderMetadata();
    setStatus("Saved model capability.");
  }

  function deleteMetadataModel() {
    if (!selectedMetadataProvider || !selectedMetadataModel) {
      setStatus("Select a model to delete.", true);
      return;
    }
    if (!confirm("Delete metadata for '" + selectedMetadataModel + "'?")) return;
    delete providerModels(selectedMetadataProvider)[selectedMetadataModel];
    selectedMetadataModel = null;
    renderMetadata();
    setStatus("Deleted model metadata.");
  }

  async function loadMetadata() {
    const response = await api("/api/metadata");
    if (!response.ok) {
      setStatus(await errorMessage(response), true);
      return;
    }
    const document = await response.json();
    try {
      loadMetadataValue(document.contents);
    } catch (error) {
      setStatus("Invalid metadata from disk: " + error.message, true);
      return;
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
    const contents = metadataJson();
    const response = await api("/api/metadata", {
      method: "PUT",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ contents: contents }),
    });
    if (!response.ok) {
      setStatus(await errorMessage(response), true);
      return;
    }
    const document = await response.json();
    $("metadata-contents").value = document.contents;
    $("metadata-path").textContent = document.path;
    setStatus("Saved API metadata.");
  }

  function applyMetadataJson() {
    try {
      loadMetadataValue($("metadata-contents").value);
      setStatus("Applied JSON to the form. Save metadata to write it to disk.");
    } catch (error) {
      setStatus("Invalid JSON: " + error.message, true);
    }
  }

  // --------------------------------------------------------------- wiring

  $("new-agent").addEventListener("click", () => {
    clearAgentForm();
    $("agent-name").focus();
    setStatus("");
  });
  $("agent-provider").addEventListener("change", () => updateModelChoices(""));
  $("agent-form").addEventListener("submit", saveAgent);
  $("delete-agent").addEventListener("click", deleteAgent);
  $("add-agent-rule").addEventListener("click", () => addRuleRow("agent-rules", null, false));

  $("new-workflow").addEventListener("click", () => {
    clearWorkflowForm();
    $("workflow-name").focus();
    setStatus("");
  });
  $("workflow-form").addEventListener("submit", saveWorkflow);
  $("delete-workflow").addEventListener("click", deleteWorkflow);

  $("new-mcp").addEventListener("click", () => {
    clearMcpForm();
    $("mcp-name").focus();
    setStatus("");
  });
  $("mcp-form").addEventListener("submit", saveMcp);
  $("delete-mcp").addEventListener("click", deleteMcp);
  $("add-mcp-rule").addEventListener("click", () => addRuleRow("mcp-rules", null, true));

  $("edit-metadata").addEventListener("click", editMetadata);
  $("metadata-form").addEventListener("submit", saveMetadata);
  $("reload-metadata").addEventListener("click", loadMetadata);
  $("metadata-provider").addEventListener("change", (event) => selectMetadataProvider(event.target.value));
  $("metadata-model").addEventListener("change", (event) => selectMetadataModel(event.target.value));
  $("new-metadata-provider").addEventListener("click", newMetadataProvider);
  $("save-metadata-provider").addEventListener("click", saveMetadataProvider);
  $("delete-metadata-provider").addEventListener("click", deleteMetadataProvider);
  $("new-metadata-model").addEventListener("click", newMetadataModel);
  $("save-metadata-model").addEventListener("click", saveMetadataModel);
  $("delete-metadata-model").addEventListener("click", deleteMetadataModel);
  $("apply-metadata-json").addEventListener("click", applyMetadataJson);
  $("metadata-format").addEventListener("change", (event) => {
    metadataWrapped = event.target.value === "wrapped";
    if (metadataWrapped) {
      const direct = metadataValue;
      metadataValue = { providers: direct };
    } else {
      metadataValue = metadataValue.providers || {};
    }
    selectedMetadataProvider = null;
    selectedMetadataModel = null;
    renderMetadata();
  });

  renderEfforts([]);
  clearAgentForm();
  Promise.all([loadProviders(), loadAgents(), loadWorkflows(), loadMcp()]).catch((error) =>
    setStatus(String(error), true)
  );
})();
