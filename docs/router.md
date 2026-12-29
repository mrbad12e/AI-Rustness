# `/goal`: local worker processes

Create `~/.agents/router.json`. Role names refer to installed agents; replace the example provider names and model IDs with your own. Each role currently takes exactly one provider/model pair. Credentials come from the saved provider configuration, not this file or the process arguments.

```json
{
  "explorer": {
    "models": [{"provider": "local", "model": "reader"}],
    "max_concurrent": 2
  },
  "code-reviewer": {
    "models": [{"provider": "local", "model": "reviewer"}],
    "max_concurrent": 1
  }
}
```

In an interactive root session with a file-backed database and delegation enabled, type:

```text
/goal Ask explorer to map the parser and code-reviewer to check its tests in parallel. Compare their findings.
```

This starts three separate copies of the harness in the example. No port or daemon is needed. Each process sleeps on a private pipe until assigned a task. The leader decides what to delegate; starting workers alone makes no worker provider requests. `goal_submit` returns a task ID and PID, and `goal_wait` collects all outstanding reports before the next batch. A full role refuses further tasks until collection. If the leader tries to finish with tasks outstanding, the harness requests collection first.

Workers use separate sessions in the selected database. They can only use enabled `read_file`, `read_lines`, `list_dir`, `find_files` and `grep` tools under the agent and parent permission rules. Approval requests fail closed. The **leader** retains its normal editing permissions. The router replaces foreground delegation only during this turn and uses the existing `subagent` permission. Normal turns are unchanged.

Limits: eight processes total, 32 tasks per goal, 15 minutes per task. A failed process costs its slot for the remainder of the turn; tasks are not automatically retried. A successful worker can take a new task in a fresh session. Ending the turn or cancelling it (Esc in the TUI) shuts down the pool. No worker or queue survives a restart. Piped input, scheduled jobs and `--prompt` do not activate routing.
