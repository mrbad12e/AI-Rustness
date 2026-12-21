use super::*;

use anyhow::Context;
use std::io::{self, Write};
use std::process::Command;

/// Reads one line of stdin and treats `y`/`yes` (case-insensitive) as yes;
/// blank, EOF, or anything else as no.
fn confirm(prompt: &str) -> io::Result<bool> {
    print!("{prompt}");
    io::stdout().flush()?;
    let mut answer = String::new();
    match io::stdin().read_line(&mut answer) {
        Ok(0) => Ok(false),
        Ok(_) => {
            let answer = answer.trim().to_ascii_lowercase();
            Ok(answer == "y" || answer == "yes")
        }
        Err(error) => Err(error),
    }
}

impl ReplContext<'_> {
    /// `/workflow add`: present the draft for review before anything is saved.
    ///
    /// The draft names the included steps and the excluded `(command, reason)`
    /// pairs. Nothing is persisted until the user answers `y`.
    pub(super) fn workflow_draft(
        &mut self,
        name: &str,
        draft: &commands::WorkflowDraft,
    ) -> Result<()> {
        // The exclusions are printed either way: "no steps to save" on its own
        // tells the user nothing about *why*, and the reasons are the point of
        // the review — a silently empty draft looks like a broken command.
        if draft.included.is_empty() {
            println!("No steps to save: nothing in this conversation is a reusable recipe step.");
            if !draft.excluded.is_empty() {
                println!("Excluded:");
                for (command, reason) in &draft.excluded {
                    println!("  - {command} ({reason})");
                }
            }
            println!("Run the commands you want to keep, then /workflow add {name} again.");
            return Ok(());
        }
        let path = self.workflows.workflow_path(name)?;
        println!("Workflow '{name}' would be saved to {}.", path.display());
        println!("Included steps:");
        for (index, command) in draft.included.iter().enumerate() {
            println!("  {}. {command}", index + 1);
        }
        if !draft.excluded.is_empty() {
            println!("Excluded steps:");
            for (command, reason) in &draft.excluded {
                println!("  - {command} ({reason})");
            }
        }
        let count = draft.included.len();
        if !confirm(&format!("Save these {count} step(s)? [y/N]: "))? {
            println!("not saved");
            return Ok(());
        }
        let workflow = commands::Workflow::new(name, "", draft.included.clone());
        self.workflows.save(&workflow)?;
        println!("Saved workflow '{name}' to {}.", path.display());
        Ok(())
    }

    /// `/workflow edit`: open the saved TOML in `$EDITOR`, then re-read and
    /// re-validate it in place.
    pub(super) fn workflow_edit(&mut self, workflow: &commands::Workflow) -> Result<()> {
        let path = self.workflows.workflow_path(&workflow.name)?;
        println!("Editing {} at {}.", workflow.name, path.display());
        let editor = commands::editor_command();
        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg(format!("{editor} \"$1\""))
            .arg("sh")
            .arg(&path);
        let status = command
            .status()
            .with_context(|| format!("could not run editor '{editor}'"))?;
        if !status.success() {
            anyhow::bail!("editor '{editor}' exited with {status}");
        }
        match self.workflows.read(&workflow.name) {
            Ok(_) => println!("Re-read and validated {}.", path.display()),
            Err(error) => {
                let message = error.to_string();
                if message.contains("does not match its filename") {
                    println!("{message}");
                    println!(
                        "Hint: the workflow name inside the file no longer matches the filename. The file was not moved or deleted — edit the name back, or rename the file to match, then try again."
                    );
                } else {
                    println!("{message}");
                }
            }
        }
        Ok(())
    }

    /// `/workflow remove`: confirm, then delete the file.
    pub(super) fn workflow_remove(&mut self, name: &str) -> Result<()> {
        let path = self.workflows.workflow_path(name)?;
        if !confirm(&format!(
            "Remove workflow '{name}' ({})? [y/N]: ",
            path.display()
        ))? {
            println!("not removed");
            return Ok(());
        }
        match self.workflows.remove(name)? {
            true => println!("Removed workflow '{name}'."),
            false => println!("Workflow '{name}' not found."),
        }
        Ok(())
    }

    /// `/workflow invoke`: attach the recipe as reviewed context and run one
    /// ordinary turn. The task is `@`-expanded; the recipe steps are not.
    pub(super) async fn workflow_invoke(
        &mut self,
        invocation: commands::WorkflowInvocation,
    ) -> Result<()> {
        decision::decision_api().set_responder(Some(Arc::new(StdinDecisionResponder)));
        let mut observer = self.observer();
        let mut approver = StdinApprover;
        let cancel = CancelToken::default();

        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let expanded = expand_with_installed_agents(&invocation.task, &cwd);
        for warning in &expanded.warnings {
            observer.warning(warning);
        }
        let images = load_pending_images(&expanded.images, &mut observer);
        let invocation = invocation.with_task(expanded.text);

        observer.info(&format!(
            "Running workflow recipe '{}' with {} step(s). This is a recipe, not deterministic replay: each command runs through the ordinary turn, subject to this session's policy, approvals, and sandboxing.",
            invocation.workflow.name,
            invocation.workflow.steps.len(),
        ));

        submit_turn_with_images(
            self.client,
            self.session,
            self.api_key,
            self.options,
            self.history,
            self.next_seq,
            self.store,
            &invocation.prompt(),
            &images,
            &mut observer,
            &mut approver,
            &Steering::default(),
            &cancel,
        )
        .await
        .map(|_| ())
    }
}
