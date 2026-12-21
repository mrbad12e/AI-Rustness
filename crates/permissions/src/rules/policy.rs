use super::*;

/// What one shell command turned out to be, in the reading the policy needs.
#[derive(Debug, Clone)]
pub struct Command {
    text: String,
    sites: Vec<Invocation>,
}

/// A program a command invokes, and the verdict its program rules give it.
#[derive(Debug, Clone)]
pub struct Invocation {
    program: String,
    /// Whether it sits downstream of a pipe, so a filter here may only be
    /// trimming another program's output.
    piped: bool,
    verdict: Option<Verdict>,
}

impl Command {
    /// Reads `text` the way the policy does: heredoc bodies stripped, then split
    /// into the programs it invokes, each judged by `policy`.
    ///
    /// The split is a heuristic that backs a nudge, not a shell parser. It handles
    /// the common `a && b`, `a | b`, `a; b`, `sudo`, `env`, `xargs` and `sh -c`
    /// forms. Obfuscation (`eval`, encoded strings, aliases) can still bypass it;
    /// the sandbox remains the real boundary.
    pub fn parse(text: &str, policy: &Policy) -> Self {
        let sites = CommandLine::parse(text)
            .programs()
            .into_iter()
            .map(|(program, piped)| Invocation {
                verdict: policy.program_verdict(&program),
                program,
                piped,
            })
            .collect();
        Self {
            text: text.to_string(),
            sites,
        }
    }

    /// The command as written.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The programs it invokes, each with its verdict, in the order they appear.
    pub fn invocations(&self) -> &[Invocation] {
        &self.sites
    }

    /// A non-filter program that is allowed outright.
    ///
    /// A downstream filter (`... | head`, `... | grep`) is trimming the output of a
    /// program that is already allowed. Its read-replacement rule exists to stop a
    /// *file read* through the shell, so it must not veto the pipeline:
    /// `cargo build 2>&1 | tail -5` was denied because of `tail`. Requiring the
    /// producer to be allowed outright is what keeps `cat x | grep y` and
    /// `ls | head` denied.
    pub fn has_allowed_producer(&self) -> bool {
        self.sites.iter().any(|site| {
            !site.piped
                && !is_output_filter(&site.program)
                && site.verdict == Some(Verdict::Allowed)
        })
    }
}

impl Invocation {
    /// The program's name.
    pub fn program(&self) -> &str {
        &self.program
    }

    /// Whether the program sits downstream of a pipe.
    pub fn is_piped(&self) -> bool {
        self.piped
    }

    /// The verdict its program-level rules give, `None` when none match.
    pub fn verdict(&self) -> Option<Verdict> {
        self.verdict
    }
}

/// The result of evaluating a shell command against a policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BashVerdict {
    /// The combined verdict for the whole command.
    pub verdict: Verdict,
    /// The individual actions that asked for confirmation, used to build a
    /// session grant when the user approves.
    pub asks: Vec<Action>,
    /// The programs inside the command that were denied outright, in the order
    /// they appear.
    ///
    /// Carried out of `allows_bash` so a refusal can name the program that
    /// caused it: "the `ls` program is denied" is actionable, while "shell
    /// commands are denied in this session" is false when `cd` and `echo` in the
    /// same session work fine.
    pub denied: Vec<String>,
}

/// A collection of rules. When no rule matches, `default` decides the verdict;
/// `Policy::new()` defaults to deny, `Policy::allow_all()` defaults to allow.
///
/// `ActionKind::Tool` is the exception: a policy that says nothing about a tool
/// (every agent written before the tool axis existed) allows it, so adding the
/// axis cannot silently strip tools from existing agents. A default policy
/// closes that hole with its own `Tool("*")` rule.
#[derive(Debug, Clone)]
pub struct Policy {
    rules: Vec<Rule>,
    default: Verdict,
}

impl Policy {
    /// Creates an empty policy that denies everything by default.
    pub fn new() -> Self {
        Self {
            rules: Vec::new(),
            default: Verdict::Denied,
        }
    }

    /// Creates a policy that allows everything by default.
    pub fn allow_all() -> Self {
        Self {
            rules: Vec::new(),
            default: Verdict::Allowed,
        }
    }

    /// Adds a rule to the policy. Rules are evaluated in insertion order; the
    /// first matching rule decides.
    pub fn with_rule(mut self, rule: Rule) -> Self {
        self.rules.push(rule);
        self
    }

    /// Adds a whole rule set at once, preserving its order.
    ///
    /// Order is significant, so this appends rather than replacing; callers that
    /// reconstruct a policy from stored JSON (a scheduled job reloading its rules)
    /// depend on the stored order being kept.
    pub fn with_rules(mut self, rules: impl IntoIterator<Item = Rule>) -> Self {
        self.rules.extend(rules);
        self
    }

    /// The policy's rules, in evaluation order.
    pub fn rules(&self) -> &[Rule] {
        &self.rules
    }

    /// Checks whether `action` is permitted. Returns the first matching rule's
    /// verdict, or the policy default when nothing matches.
    pub fn allows(&self, action: &Action) -> anyhow::Result<Verdict> {
        for rule in &self.rules {
            if rule.matches(action) {
                return Ok(rule.decision.verdict());
            }
        }
        if action.kind == ActionKind::Tool {
            return Ok(Verdict::Allowed);
        }
        Ok(self.default)
    }

    /// Evaluates a shell command.
    ///
    /// Two kinds of `RunCommand` rules are considered:
    /// - **command rules** (a pattern containing whitespace or shell syntax) are
    ///   matched against the whole command, so `allow_command("cargo test")`
    ///   keeps working;
    /// - **program rules** (a bare name such as `sed`, `cargo`, or `*`) are
    ///   matched against every program the command invokes, so a deny for `sed`
    ///   also catches `cd x && sed -i ...` and `sh -c 'sed ...'`.
    ///
    /// The verdicts are combined with deny winning over ask and ask over allow.
    pub fn allows_bash(&self, command: &str) -> anyhow::Result<BashVerdict> {
        let mut verdict: Option<Verdict> = None;
        let mut asks = Vec::new();
        let mut denied: Vec<String> = Vec::new();

        for rule in &self.rules {
            if rule.kind != ActionKind::RunCommand || !is_command_pattern(&rule.pattern) {
                continue;
            }
            if glob_matches(&rule.pattern, command) {
                let decision = rule.decision.verdict();
                if decision == Verdict::Ask {
                    asks.push(Action::run_command(command));
                }
                // A whole-command rule refuses the line, not one program in it,
                // so there is no program name to report.
                verdict = Some(decision);
                break;
            }
        }

        let command = Command::parse(command, self);
        let producer_allowed = command.has_allowed_producer();
        for site in command.invocations() {
            let Some(decision) = site.verdict() else {
                continue;
            };
            if site.is_piped() && is_output_filter(site.program()) && producer_allowed {
                continue;
            }
            let program = site.program();
            if decision == Verdict::Ask {
                asks.push(Action::run_command(program));
            }
            if decision == Verdict::Denied && !denied.iter().any(|seen| seen == program) {
                denied.push(program.to_string());
            }
            verdict = Some(match verdict {
                Some(current) => current.combine(decision),
                None => decision,
            });
        }

        Ok(BashVerdict {
            verdict: verdict.unwrap_or(self.default),
            asks,
            denied,
        })
    }

    /// The verdict of the first program-level rule that matches `program`.
    ///
    /// Bare rules name a command independently of how it was reached, while a
    /// rule containing `/` names an executable path. This distinction lets a
    /// project approve `.venv/bin/python` without also approving a system
    /// `python` (or an unrelated project-local copy).
    fn program_verdict(&self, program: &str) -> Option<Verdict> {
        let basename = program.rsplit('/').next().unwrap_or(program);
        self.rules
            .iter()
            .find(|rule| {
                rule.kind == ActionKind::RunCommand
                    && is_program_pattern(&rule.pattern)
                    && if rule.pattern.contains('/') {
                        glob_matches(&rule.pattern, program)
                    } else {
                        glob_matches(&rule.pattern, basename)
                    }
            })
            .map(|rule| rule.decision.verdict())
    }
}

impl Default for Policy {
    fn default() -> Self {
        Self::new()
    }
}
