//! Unit tests for the `tools` crate. These only touch files in temp dirs.

use std::env;
use std::fs;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

/// A scratch directory that deletes itself when the test ends.
///
/// These tests used to leave one `my-rust-harness-tools-*` directory behind each,
/// so every run added to a pile in `/tmp` that nothing ever pruned.
struct Scratch(PathBuf);

impl Deref for Scratch {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // Never panic while unwinding from a failing assertion.
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn temp_dir(name: &str) -> Scratch {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = env::temp_dir().join(format!(
        "my-rust-harness-tools-{}-{}-{}",
        process::id(),
        name,
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&dir).expect("create temp dir");
    Scratch(dir)
}

#[test]
fn write_file_create_new_does_not_overwrite() {
    let scratch = temp_dir("write-create-new");
    let path = scratch.join("AGENTS.md");
    let path = path.to_str().unwrap();
    write_file(path, "original", true).unwrap();
    assert!(write_file(path, "replacement", true).is_err());
    assert_eq!(fs::read_to_string(path).unwrap(), "original");
}

fn replace(path: &Path, old_str: &str, new_str: &str) -> Result<String, String> {
    str_replace(path.to_str().expect("utf-8 path"), old_str, new_str, false)
}

fn replace_all(path: &Path, old_str: &str, new_str: &str) -> Result<String, String> {
    str_replace(path.to_str().expect("utf-8 path"), old_str, new_str, true)
}

/// The grant registry is process-wide (like the real turn loop's), so tests that
/// install or clear grants must not overlap: one test's `set_access_grants(vec![])`
/// would otherwise pull a directory out from under another test's command.
///
/// **`background_guard` is the same lock, and that is load-bearing.**
/// `background::start` refuses to run when the installed grants include a one-turn
/// one, because a job outlives the approval that started it. So a grant another
/// test installed is not merely shared state to that test — it is a *refusal*:
/// `background_kill_stops_a_running_job` failed roughly one run in five with a
/// message about `/var/tmp/my-rust-harness-grant-<pid>`, a directory it never
/// mentioned. Two mutexes over one registry do not serialize anything; there is
/// one.
fn grant_guard() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A background job's registry is process-wide too — and it interacts with the
/// grant registry above through `background::start`'s one-turn-grant refusal, so
/// it takes the **same** lock rather than a second one. See `grant_guard`.
///
/// It also serialises the two things that are process-wide without being part of
/// that registry but are only meaningful one-at-a-time anyway: the pending
/// `Ctrl-B` hand-off request (`background::request_hand_off`) and the count of
/// bounded waits. A test that presses the key must not overlap a `bash` test, or
/// the other test's command is adopted instead of answering — which is exactly
/// what a real user's keystroke does to the call it is aimed at, so it is a true
/// interference rather than a test artefact.
fn background_guard() -> std::sync::MutexGuard<'static, ()> {
    grant_guard()
}

/// The decision store and its listener are process-wide too, and that is
/// sharper than the grant registry: while a listener is installed the session
/// counts as *interactive*, so a `decision_ask` in one test blocks waiting for a
/// human instead of failing open — a neighbouring test that expects the
/// fail-open line would sit there for the full 300 s timeout. The end-to-end
/// test installs a listener, so every decision test takes this lock.
fn decision_guard() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Whether the platform can sandbox a command at all.
///
/// `SandboxedCommand::new` now fails closed when `bwrap`/`sandbox-exec` is
/// missing, so a machine without the helper cannot exercise these tests. They
/// skip rather than fail, because "no sandbox installed" is an environment
/// fact, not a product regression.
fn sandbox_available() -> bool {
    sandbox::SandboxedCommand::new("true", &[] as &[&str]).is_ok()
}

/// The knowledge tools share one process-wide database (a `OnceLock`), so the
/// tests below point it at one temp file and then cooperate on its contents.
fn knowledge_db() -> &'static std::path::Path {
    static DB: OnceLock<PathBuf> = OnceLock::new();
    DB.get_or_init(|| {
        let dir = knowledge_root();
        let path = dir.join("k.db");
        set_knowledge_db(&path);
        // Memory is files now: point the roots at this temp dir as well, or the
        // `project` tests would write a real `.agents/memory/` into the repository
        // and the `global` ones into `$HOME` (which is often read-only).
        let project = dir.join("project");
        let home = dir.join("home");
        let _ = fs::create_dir_all(&project);
        let _ = fs::create_dir_all(&home);
        set_memory_roots(&project, &home);
        path
    })
}

/// The directory those process-wide paths live in, prepared exactly once.
///
/// This is the one temp location in the suite that cannot use [`Scratch`]: the
/// database behind it is a `OnceLock` static, which is never dropped, so a guard's
/// lifetime has nothing to bind to. So it is placed where something else already
/// owns the cleanup — `target/`, the cache AGENTS.md documents as reclaimable, which
/// `cargo clean` removes wholesale. The name still carries the process id, because a
/// concurrent `cargo test -p tools` must not share one SQLite file, and the
/// alternative (fixed name under `/tmp`) makes two runs corrupt each other's fixture.
fn knowledge_root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let parent = knowledge_root_parent();
        prune_dead_fixtures(&parent);
        let dir = parent.join(format!("harness-tools-test-{}", process::id()));
        // A recycled process id must not inherit a previous run's database.
        let _ = fs::remove_dir_all(&dir);
        if fs::create_dir_all(&dir).is_err() {
            // A read-only `target/` (some CI checkouts) must not fail the suite.
            return std::env::temp_dir().join(format!("harness-knowledge-{}", process::id()));
        }
        dir
    })
}

/// Remove fixtures left by test processes that no longer exist.
///
/// Without this the pid-keyed name makes the directory inherently one-per-run, which
/// is how `/tmp` collected hundreds. It is skipped when liveness cannot be observed,
/// because then a *concurrent* run's live directory is indistinguishable from a
/// stale one and deleting it would corrupt that run's fixture.
fn prune_dead_fixtures(parent: &Path) {
    if !Path::new("/proc/self").exists() {
        return;
    }
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name
            .to_str()
            .and_then(|name| name.strip_prefix("harness-tools-test-"))
        else {
            continue;
        };
        if !Path::new("/proc").join(pid).exists() {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

/// `target/` when Cargo built this test binary, otherwise the temp directory.
///
/// `cargo` puts a unit test's executable under
/// `target/<profile>/build/<pkg>/<hash>/out/`, so the nearest ancestor named
/// `target` is the directory `cargo clean` wipes.
fn knowledge_root_parent() -> PathBuf {
    let target = std::env::current_exe().ok().and_then(|exe| {
        exe.ancestors()
            .find(|path| path.file_name().is_some_and(|name| name == "target"))
            .map(Path::to_path_buf)
    });
    target.unwrap_or_else(std::env::temp_dir)
}

/// The project directory the memory tools were pointed at.
fn memory_project_dir() -> PathBuf {
    knowledge_db();
    knowledge_root().join("project")
}

fn decision_owner_name() -> String {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    format!(
        "session-decision-{}-{}",
        process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

/// Polls until the owner has a pending decision, so the test does not race the
/// blocked tool thread that is about to store it.
fn wait_for_pending(owner: &str) -> bool {
    for _ in 0..400 {
        if decision_api_handle()
            .list_for(Some(owner))
            .iter()
            .any(|decision| decision.answer.is_none())
        {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    false
}

/// Background jobs share the process-wide registry, so a test that starts one
/// must not overlap another that starts, polls, or clears: an unrelated
/// `clear_background_session` would otherwise kill a job mid-assertion.
/// Job ids come from one process-wide counter, and these tests run in parallel,
/// so the id is parsed from the result rather than assumed to be `bg1`.
fn id_from_started(started: &str) -> String {
    started
        .split_whitespace()
        .find(|word| word.starts_with("bg") && word.chars().skip(2).all(|c| c.is_ascii_digit()))
        .expect("the started message names the id")
        .to_string()
}

/// Polls until the job stops running, so a test never depends on how fast the
/// machine is. Returns the last report.
fn poll_until_settled(id: &str) -> String {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let mut last = String::new();
    while std::time::Instant::now() < deadline {
        match execute_tool("background_poll", &serde_json::json!({"id": id})) {
            Ok(report) => {
                let settled = report.contains("exited") || report.contains("killed");
                last = report;
                if settled {
                    return last;
                }
            }
            Err(error) => panic!("background_poll failed: {error}"),
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    panic!("job {id} did not settle within 20s; last report: {last}");
}

mod admin_tools;
mod agent_jobs;
mod background_tools;
mod bash_tools;
mod context_tools;
mod decision_tools;
mod descriptions;
mod file_tools;
mod image_tools;
mod list_dir_tools;
mod knowledge_tools;
mod sandbox_tools;
mod semantic_tools;
mod str_replace_tools;
mod subagent_tools;
#[path = "swarm_tools.rs"]
mod swarm_tools;
mod todo_tools;
mod web_tools;
