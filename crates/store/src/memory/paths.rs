use super::*;

/// The directory a scope's files live in.
pub fn memory_dir(scope: &str, project: &str) -> Result<PathBuf> {
    match scope {
        "system" => Ok(system_memory_dir()),
        "global" => {
            let home = home_dir()?;
            Ok(home.join(MEMORY_DIR))
        }
        "project" => {
            if project.trim().is_empty() {
                anyhow::bail!("a project-scoped memory needs a project directory");
            }
            Ok(Path::new(project).join(MEMORY_DIR))
        }
        other => {
            anyhow::bail!("unknown memory scope '{other}'; use 'system', 'global' or 'project'")
        }
    }
}

/// Where machine-wide knowledge is installed by default.
///
/// `/etc` is the conventional place for configuration an administrator owns,
/// and the command sandbox already mounts it read-only. The harness only ever
/// reads this directory; nothing in a session writes to it.
pub const SYSTEM_MEMORY_DEFAULT_DIR: &str = "/etc/my-harness/memory";

/// The machine-wide memory directory.
///
/// `HARNESS_SYSTEM_MEMORY_DIR` overrides the default so an installer (or a test)
/// can stage the files somewhere else without touching `/etc`. Like [`home_dir`],
/// it is read here rather than passed in, because the tool layer has no `Store`
/// and no session to carry the setting.
///
/// A missing directory is not an error: most machines have no system knowledge,
/// and [`memory_files`] already treats a missing directory as "no entries".
pub fn system_memory_dir() -> PathBuf {
    match std::env::var("HARNESS_SYSTEM_MEMORY_DIR") {
        Ok(dir) if !dir.trim().is_empty() => PathBuf::from(dir.trim()),
        _ => PathBuf::from(SYSTEM_MEMORY_DEFAULT_DIR),
    }
}

/// `$HOME`, used for the global directory. Read here rather than passed in so the
/// tool layer (which has no `Store` and no session) can call it directly.
pub(super) fn home_dir() -> Result<PathBuf> {
    match std::env::var("HOME") {
        Ok(home) if !home.trim().is_empty() => Ok(PathBuf::from(home)),
        _ => anyhow::bail!("HOME is not set, so global memory has no directory"),
    }
}

/// Extensions a memory file may use.
///
/// `.json` is what [`MemoryStore::add`] writes. `.md` is here because the whole
/// point of the format is that the body is plain Markdown and the JSON header is
/// optional: a user who writes `memory/build-step.md` by hand must get that fact
/// injected, and a file named `.md` is the name they will reach for. Without this,
/// the module's promise that such a file works held only for a Markdown file
/// misleadingly named `.json`, and the real thing was silently ignored.
pub(super) const MEMORY_EXTENSIONS: &[&str] = &["json", "md"];

/// Files in a memory directory that this module can read.
pub(super) fn memory_files(dir: &Path) -> Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        // A missing directory is "no memory", not an error: the common case is a
        // project that has never recorded one.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(error).with_context(|| format!("reading {}", dir.display()));
        }
    };
    let mut paths = Vec::new();
    for entry in entries {
        let path = entry?.path();
        if path.is_file()
            && path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| MEMORY_EXTENSIONS.contains(&ext))
        {
            paths.push(path);
        }
    }
    // Stable order so the injected block and `/memory` list do not shuffle.
    paths.sort();
    Ok(paths)
}
