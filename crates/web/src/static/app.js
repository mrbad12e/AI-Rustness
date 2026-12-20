import { $, setStatus, showEditor, errorMessage } from "./api.js";
import { clearAgentForm, initAgents, loadAgents, loadProviders } from "./agents.js";
import { initWorkflows, loadWorkflows } from "./workflows.js";
import { clearMcpForm, initMcp, loadMcp } from "./mcp.js";
import { initMetadata } from "./metadata.js";

async function main() {
  initAgents();
  initWorkflows();
  initMcp();
  initMetadata();

  clearAgentForm();
  clearMcpForm();
  showEditor("agent-form");
  await Promise.all([loadProviders(), loadAgents(), loadWorkflows(), loadMcp()]);
}

main().catch((error) => {
  setStatus(error instanceof Error ? error.message : String(error), true);
});
