import { $ } from "./api.js";

const KINDS = [
  { value: "ReadFile", label: "Read file" },
  { value: "WriteFile", label: "Write file" },
  { value: "RunCommand", label: "Run command" },
  { value: "Network", label: "Network" },
  { value: "Tool", label: "Tool" },
];

let nextRuleId = 1;

function decisionOf(rule) {
  if (rule.allow === true) return "allow";
  if (rule.allow === "ask") return "ask";
  return "deny";
}

function addButtonFor(containerId) {
  return containerId === "agent-rules" ? $("add-agent-rule") : $("add-mcp-rule");
}

function renumber(containerId) {
  const rows = Array.from($(containerId).children);
  rows.forEach((row, index) => {
    const number = index + 1;
    row.setAttribute("aria-label", "Permission rule " + number);
    const marker = row.querySelector(".rule-number");
    if (marker) marker.textContent = String(number);
    for (const control of row.querySelectorAll("[data-rule-label]")) {
      control.setAttribute(
        "aria-label",
        "Permission rule " + number + " " + control.dataset.ruleLabel
      );
    }
    const remove = row.querySelector(".remove");
    if (remove) remove.setAttribute("aria-label", "Remove permission rule " + number);
  });
}

function makeField(className, labelText, control) {
  const field = document.createElement("label");
  field.className = "rule-field " + className;
  const label = document.createElement("span");
  label.className = "rule-label";
  label.textContent = labelText;
  field.append(label, control);
  return field;
}

export function addRuleRow(containerId, rule, allowAskOnly) {
  const uid = nextRuleId++;
  const row = document.createElement("div");
  row.className = "rule-row";
  row.dataset.ruleId = String(uid);
  row.setAttribute("role", "group");

  const marker = document.createElement("span");
  marker.className = "rule-number";
  marker.setAttribute("aria-hidden", "true");

  const kind = document.createElement("select");
  kind.className = "rule-kind";
  kind.id = "rule-" + uid + "-kind";
  kind.dataset.ruleLabel = "kind";
  for (const item of KINDS) {
    const option = document.createElement("option");
    option.value = item.value;
    option.textContent = item.label;
    kind.appendChild(option);
  }
  const chosenKind = rule && rule.kind ? String(rule.kind) : "ReadFile";
  if (!KINDS.some((item) => item.value === chosenKind)) {
    const option = document.createElement("option");
    option.value = chosenKind;
    option.textContent = chosenKind;
    kind.appendChild(option);
  }
  kind.value = chosenKind;

  const pattern = document.createElement("input");
  pattern.className = "rule-pattern";
  pattern.id = "rule-" + uid + "-pattern";
  pattern.dataset.ruleLabel = "pattern";
  pattern.type = "text";
  pattern.placeholder = "glob pattern, e.g. /** or cargo *";
  pattern.value = rule && rule.pattern ? rule.pattern : "";

  const decision = document.createElement("select");
  decision.className = "rule-decision";
  decision.id = "rule-" + uid + "-decision";
  decision.dataset.ruleLabel = "decision";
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
    decision.appendChild(option);
  }
  let chosenDecision = rule ? decisionOf(rule) : allowAskOnly ? "deny" : "allow";
  if (allowAskOnly && chosenDecision === "allow") chosenDecision = "deny";
  decision.value = chosenDecision;

  const remove = document.createElement("button");
  remove.type = "button";
  remove.className = "remove";
  remove.textContent = "Remove";
  remove.addEventListener("click", () => {
    const container = $(containerId);
    const rows = Array.from(container.children);
    const index = rows.indexOf(row);
    row.remove();
    renumber(containerId);
    const remaining = Array.from(container.children);
    const neighbour = remaining[index] || remaining[index - 1];
    const target = neighbour ? neighbour.querySelector(".remove") : addButtonFor(containerId);
    if (target) target.focus();
  });

  row.append(
    marker,
    makeField("rule-kind-field", "Kind", kind),
    makeField("rule-pattern-field", "Pattern", pattern),
    makeField("rule-decision-field", "Decision", decision),
    remove
  );
  $(containerId).appendChild(row);
  renumber(containerId);
  return row;
}

export function fillRules(containerId, rules, allowAskOnly) {
  $(containerId).textContent = "";
  for (const rule of rules || []) addRuleRow(containerId, rule, allowAskOnly);
}

export function collectRules(containerId) {
  const rules = [];
  const blanks = [];
  const rows = Array.from($(containerId).children);
  rows.forEach((row, index) => {
    const patternInput = row.querySelector(".rule-pattern");
    const pattern = patternInput.value.trim();
    if (!pattern) {
      blanks.push({
        field: patternInput,
        message:
          "Rule " + (index + 1) + " needs a pattern. Enter a pattern or remove the rule.",
      });
      return;
    }
    const decision = row.querySelector(".rule-decision").value;
    rules.push({
      kind: row.querySelector(".rule-kind").value,
      pattern,
      allow: decision === "allow" ? true : decision === "ask" ? "ask" : false,
    });
  });
  return { rules, blanks };
}

export function snapshotRules(containerId) {
  return Array.from($(containerId).children, (row) => [
    row.querySelector(".rule-kind").value,
    row.querySelector(".rule-pattern").value,
    row.querySelector(".rule-decision").value,
  ]);
}
