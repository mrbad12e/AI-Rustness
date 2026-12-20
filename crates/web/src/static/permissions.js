import { $ } from "./api.js";

const KINDS = [
  { value: "ReadFile", label: "Read file" },
  { value: "WriteFile", label: "Write file" },
  { value: "RunCommand", label: "Run command" },
  { value: "Network", label: "Network" },
  { value: "Tool", label: "Tool" },
];

function decisionOf(rule) {
  if (rule.allow === true) return "allow";
  if (rule.allow === "ask") return "ask";
  return "deny";
}

export function addRuleRow(containerId, rule, allowAskOnly) {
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
  kind.value = rule && rule.kind ? rule.kind : "ReadFile";

  const pattern = document.createElement("input");
  pattern.className = "rule-pattern";
  pattern.type = "text";
  pattern.placeholder = "glob pattern, e.g. /** or cargo *";
  pattern.value = rule && rule.pattern ? rule.pattern : "";

  const decision = document.createElement("select");
  decision.className = "rule-decision";
  const choices = allowAskOnly
    ? [{ value: "deny", label: "Deny" }, { value: "ask", label: "Ask" }]
    : [{ value: "allow", label: "Allow" }, { value: "ask", label: "Ask" }, { value: "deny", label: "Deny" }];
  for (const choice of choices) {
    const option = document.createElement("option");
    option.value = choice.value;
    option.textContent = choice.label;
    decision.appendChild(option);
  }
  const selected = rule ? decisionOf(rule) : allowAskOnly ? "deny" : "allow";
  decision.value = allowAskOnly && selected === "allow" ? "deny" : selected;

  const remove = document.createElement("button");
  remove.type = "button";
  remove.className = "remove";
  remove.textContent = "Remove";
  remove.addEventListener("click", () => row.remove());

  row.append(kind, pattern, decision, remove);
  $(containerId).appendChild(row);
}

export function fillRules(containerId, rules, allowAskOnly) {
  $(containerId).textContent = "";
  for (const rule of rules || []) addRuleRow(containerId, rule, allowAskOnly);
}

export function collectRules(containerId) {
  const rules = [];
  for (const row of $(containerId).children) {
    const pattern = row.querySelector(".rule-pattern").value.trim();
    if (!pattern) continue;
    const decision = row.querySelector(".rule-decision").value;
    rules.push({
      kind: row.querySelector(".rule-kind").value,
      pattern,
      allow: decision === "allow" ? true : decision === "ask" ? "ask" : false,
    });
  }
  return rules;
}
