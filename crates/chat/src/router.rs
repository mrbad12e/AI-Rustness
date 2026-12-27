//! Turn-scoped process pool. Only the interactive front ends enter this scope.
use crate::{CancelToken, ChatObserver, SessionOptions, SubagentRequest, SubagentScope};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path, process::Stdio, time::Duration};
use store::Store;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdout, Command},
};

const READ: &[&str] = &["read_file", "read_lines", "grep", "list_dir", "find_files"];
const MAX_TASKS: usize = 32;
#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
struct Role {
    models: Vec<Model>,
    max_concurrent: usize,
}
#[derive(Deserialize, Serialize, Clone)]
#[serde(deny_unknown_fields)]
struct Model {
    provider: String,
    model: String,
}
type Config = BTreeMap<String, Role>;

tokio::task_local! { static GOAL: Config; }

pub fn objective(text: &str) -> Option<&str> {
    let rest = text.trim().strip_prefix("/goal")?;
    (rest.is_empty() || rest.starts_with(char::is_whitespace)).then(|| rest.trim())
}

fn config(bytes: &[u8]) -> Result<Config> {
    let roles: Config = serde_json::from_slice(bytes)?;
    ensure!(!roles.is_empty(), "router needs at least one role");
    let mut slots = 0;
    for (name, role) in &roles {
        ensure!(
            !name.is_empty()
                && name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c)),
            "invalid router role: {name}"
        );
        ensure!(
            (1..=8).contains(&role.max_concurrent),
            "{name}: expected 1–8 workers"
        );
        slots += role.max_concurrent;
        ensure!(slots <= 8, "at most eight workers per goal");
        ensure!(
            role.models.len() == 1
                && !role.models[0].provider.trim().is_empty()
                && !role.models[0].model.trim().is_empty(),
            "{name}: specify one provider/model pair"
        );
    }
    Ok(roles)
}

pub async fn scope<T>(future: impl std::future::Future<Output = Result<T>>) -> Result<T> {
    ensure!(
        crate::turn_mode().interactive,
        "/goal needs an interactive session"
    );
    let path = std::path::PathBuf::from(std::env::var_os("HOME").context("missing HOME")?)
        .join(".agents/router.json");
    let roles = std::fs::read(&path)
        .map_err(anyhow::Error::from)
        .and_then(|bytes| config(&bytes))
        .with_context(|| format!("reading {}", path.display()))?;
    GOAL.scope(roles, future).await
}

#[derive(Serialize, Deserialize)]
struct Job {
    parent: String,
    tools: Vec<String>,
    options: SessionOptions,
    role: String,
    model: Model,
    task: String,
}
struct Worker {
    child: Child,
    replies: Lines<BufReader<ChildStdout>>,
}
impl Worker {
    fn spawn(mut cmd: Command) -> Result<Self> {
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let replies = BufReader::new(child.stdout.take().unwrap()).lines();
        Ok(Self { child, replies })
    }
    async fn exchange(&mut self, request: &[u8]) -> Result<String> {
        self.child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(request)
            .await?;
        let line = self
            .replies
            .next_line()
            .await?
            .context("worker exited before replying")?;
        Ok(serde_json::from_str::<String>(&line)?)
    }
}

pub(crate) struct Router {
    workers: BTreeMap<String, Vec<Worker>>,
    models: BTreeMap<String, Model>,
    tools: Vec<String>,
    parent: String,
    options: SessionOptions,
    count: usize,
    running: tokio::task::JoinSet<(String, usize, usize, Result<String>, Worker)>,
}

impl Router {
    pub(crate) fn start(
        store: &Store,
        session: &store::Session,
        options: &SessionOptions,
        names: &[String],
    ) -> Result<Option<Self>> {
        let Ok(roles) = GOAL.try_with(Clone::clone) else {
            return Ok(None);
        };
        if !session.parent_id.is_empty() {
            return Ok(None);
        }
        ensure!(
            names.iter().any(|n| n == "subagent"),
            "/goal requires delegation to be enabled"
        );
        let tools: Vec<_> = names
            .iter()
            .filter(|n| READ.contains(&n.as_str()))
            .cloned()
            .collect();
        ensure!(!tools.is_empty(), "/goal needs repository read tools");
        ensure!(
            store.path() != Path::new(":memory:") && !store.path().as_os_str().is_empty(),
            "/goal requires a file-backed database"
        );
        let mut workers = BTreeMap::new();
        let mut models = BTreeMap::new();
        for (name, mut role) in roles {
            let mut pool = Vec::new();
            for _ in 0..role.max_concurrent {
                let mut cmd = Command::new(std::env::current_exe()?);
                cmd.arg("--router-worker")
                    .arg(store.path())
                    .env("TOKIO_WORKER_THREADS", "1");
                pool.push(Worker::spawn(cmd)?);
            }
            models.insert(name.clone(), role.models.remove(0));
            workers.insert(name, pool);
        }
        Ok(Some(Self {
            workers,
            models,
            tools,
            parent: session.id.clone(),
            options: options.clone(),
            count: 0,
            running: Default::default(),
        }))
    }
    pub(crate) fn specs(&self) -> [tools::ToolSpec; 2] {
        let roles: Vec<_> = self.models.keys().collect();
        [
            tools::ToolSpec::new(
                "goal_submit",
                "Delegate a read-only repository task to an independent process. Returns immediately. Submit independent tasks together, then use goal_wait to collect reports before answering.",
                json!({"type":"object","properties":{"role":{"type":"string","enum":roles},"task":{"type":"string"}},"required":["role","task"],"additionalProperties":false}),
            ),
            tools::ToolSpec::new(
                "goal_wait",
                "Wait for all outstanding goal tasks and return their reports. Do not poll.",
                json!({"type":"object","properties":{},"additionalProperties":false}),
            ),
        ]
    }
    pub(crate) fn pending(&self) -> bool {
        !self.running.is_empty()
    }
    fn submit(&mut self, args: &Value) -> Result<String> {
        ensure!(self.count < MAX_TASKS, "goal task limit reached");
        let role = args["role"].as_str().context("missing role")?.to_owned();
        let task = args["task"]
            .as_str()
            .context("missing task")?
            .trim()
            .to_owned();
        ensure!(
            !task.is_empty() && task.len() <= 64000,
            "expected a task of 1–64000 bytes"
        );
        let pool = self.workers.get_mut(&role).context("unknown role")?;
        let worker = pool
            .pop()
            .context("no free workers for this role; collect outstanding tasks with goal_wait")?;
        let pid = worker.child.id().context("worker not running")?;
        let mut bytes = serde_json::to_vec(&Job {
            parent: self.parent.clone(),
            tools: self.tools.clone(),
            options: self.options.clone(),
            role: role.clone(),
            model: self.models[&role].clone(),
            task,
        })?;
        bytes.push(b'\n');
        self.count += 1;
        let id = self.count;
        self.running.spawn(async move {
            let mut worker = worker;
            let result = tokio::time::timeout(Duration::from_secs(900), worker.exchange(&bytes))
                .await
                .context("worker timed out")
                .and_then(|r| r);
            (role, id, pid as usize, result, worker)
        });
        Ok(format!("Task {id} assigned to PID {pid}"))
    }
    pub(crate) async fn call(
        &mut self,
        name: &str,
        args: &Value,
        cancel: &CancelToken,
    ) -> Result<String> {
        if name == "goal_submit" {
            return self.submit(args);
        }
        ensure!(self.pending(), "no outstanding goal tasks");
        let mut reports = Vec::new();
        while self.pending() {
            tokio::select! {
                done=self.running.join_next()=>{
                    let (role,id,pid,result,worker)=done.unwrap()?;
                    let text=match result {
                        Ok(text)=>{self.workers.get_mut(&role).unwrap().push(worker);text},
                        Err(e)=>format!("failed: {e:#}"),
                    };
                    reports.push(format!("Task {id} ({role}, PID {pid}): {text}"));
                }
                _=tokio::time::sleep(Duration::from_millis(50))=>ensure!(!cancel.is_cancelled(),"goal cancelled"),
            }
        }
        Ok(reports.join("\n\n"))
    }
}

#[cfg(test)]
#[path = "../test/router.rs"]
mod tests;

struct Silent;
impl ChatObserver for Silent {}

async fn execute(
    job: Job,
    store: &mut Store,
    client: &reqwest::Client,
    key: &dyn Fn(&store::Session) -> Result<String>,
) -> Result<String> {
    let parent = store.load_session(&job.parent)?.session;
    ensure!(parent.parent_id.is_empty(), "goal requires a root session");
    let tools: Vec<_> = job
        .tools
        .into_iter()
        .filter(|n| READ.contains(&n.as_str()))
        .collect();
    let request = SubagentRequest {
        task: job.task,
        agent: job.role,
        scope: SubagentScope::Repo,
        provider: Some(job.model.provider),
        model: Some(job.model.model),
        effort: None,
        background: false,
    };
    let mut prepared = crate::subagent::prepare_delegation_from_store(
        &job.options,
        store,
        &parent,
        "",
        &tools,
        &request,
        false,
    )?;
    if prepared.target.provider == parent.provider {
        prepared.api_key = key(&parent)?;
    }
    let report = crate::subagent::run_prepared(
        client,
        prepared,
        store,
        &mut Silent,
        &mut permissions::DenyApprover,
        &CancelToken::default(),
        &mut |_| {},
    )
    .await?;
    if let Some(reason) = report.stopped {
        anyhow::bail!("{reason}")
    }
    Ok(format!(
        "session {}\n{}",
        report.session_id,
        report.answer.chars().take(32000).collect::<String>()
    ))
}

/// Private binary entry point. EOF closes the worker, even during a provider call.
pub async fn worker(path: &Path, key: impl Fn(&store::Session) -> Result<String>) -> Result<()> {
    let mut store = Store::open(path)?;
    let client = reqwest::Client::builder().build()?;
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut out = tokio::io::stdout();
    while let Some(line) = lines.next_line().await? {
        let job = serde_json::from_str(&line)?;
        let result = tokio::select! {
            result=execute(job,&mut store,&client,&key)=>result,
            _=lines.next_line()=>return Ok(()),
        };
        let text = result.unwrap_or_else(|e| format!("failed: {e:#}"));
        let mut bytes = serde_json::to_vec(&text)?;
        bytes.push(b'\n');
        out.write_all(&bytes).await?;
        out.flush().await?;
    }
    Ok(())
}
