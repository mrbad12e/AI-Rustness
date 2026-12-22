use super::*;

/// A partial rewrite of one entry, for [`MemoryStore::update_full`].
///
/// Every field is optional so the caller can change exactly what it means to
/// change: `None` leaves the file's value alone, and `Some("")` clears a header.
/// That distinction matters for `/memorize`, whose retag step must be able to
/// remove a stale subject without guessing an empty string means "unchanged".
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EntryEdit {
    /// The new body. Required: an entry with no body has nothing to say.
    pub body: String,
    pub kind: Option<String>,
    /// The prompt-visible one-liner. `Some("")` removes it, falling back to the
    /// first sentence of the body.
    pub summary: Option<String>,
    /// `Some("")` removes the subject.
    pub subject: Option<String>,
    /// Ids this entry absorbed, appended to any it already records.
    pub merged_from: Vec<String>,
}

impl EntryEdit {
    /// A body-only edit, which is what `/memory edit` and a correction need.
    pub fn body(body: impl Into<String>) -> Self {
        Self {
            body: body.into(),
            ..Self::default()
        }
    }
}

/// Every memory that applies in one directory, plus the writes that operate on it.
///
/// Unlike [`Store`], this is plain files: it holds no connection, so it can be
/// opened anywhere (a tool call inside `spawn_blocking`, a test with a temp dir)
/// and two processes can use it at once. Writes are whole-file, which is what
/// makes hand-editing safe: there is no index to fall out of sync.
///
/// `home` is explicit rather than read from `$HOME` at call time so a test can
/// point the global scope at a temp directory. Reading `$HOME` implicitly once made
/// the test suite write real global entries into the developer's `~/.agents/`, where
/// they then collided with the next run.
#[derive(Debug, Clone)]
pub struct MemoryStore {
    /// The project directory whose `.agents/memory/` is read, empty for globals only.
    project: String,
    /// The directory that owns the global `memory/` (normally `$HOME`).
    home: Option<PathBuf>,
    /// The machine-wide directory, when system knowledge should be included.
    ///
    /// `None` is what [`MemoryStore::with_home`] leaves, so a test that points
    /// `home` at a temp directory cannot accidentally read the host's `/etc`.
    /// Production paths use [`MemoryStore::new`], which fills the default in.
    system: Option<PathBuf>,
}

impl MemoryStore {
    /// Memory for `project`: machine-wide entries, its own entries, and every
    /// global one from `$HOME`.
    pub fn new(project: impl Into<String>) -> Self {
        Self {
            project: project.into(),
            home: None,
            system: Some(system_memory_dir()),
        }
    }

    /// The same, with the global scope read from `home` instead of `$HOME`.
    ///
    /// System knowledge is left out unless [`MemoryStore::with_system_root`] adds
    /// it, so the temp `home` a test passes is the whole input.
    pub fn with_home(project: impl Into<String>, home: impl Into<PathBuf>) -> Self {
        Self {
            project: project.into(),
            home: Some(home.into()),
            system: None,
        }
    }

    /// Read machine-wide entries from `dir` instead of the default `/etc` path.
    pub fn with_system_root(mut self, dir: impl Into<PathBuf>) -> Self {
        self.system = Some(dir.into());
        self
    }

    /// Leave machine-wide entries out of [`MemoryStore::all`].
    pub fn without_system(mut self) -> Self {
        self.system = None;
        self
    }

    pub fn project(&self) -> &str {
        &self.project
    }

    fn project_dir(&self) -> Result<PathBuf> {
        memory_dir("project", &self.project)
    }

    fn global_dir(&self) -> Result<PathBuf> {
        match &self.home {
            Some(home) => Ok(home.join(MEMORY_DIR)),
            None => memory_dir("global", ""),
        }
    }

    /// Write an entry, choosing the directory from the scope: `project` goes under
    /// the project, `global` under `home`.
    ///
    /// `system` has no writable directory on purpose: machine-wide knowledge is
    /// installed by an administrator, not by a model turn. The message says how to
    /// provision it instead of merely refusing, so an error is actionable.
    fn dir_for(&self, scope: &str) -> Result<PathBuf> {
        match scope {
            "global" => self.global_dir(),
            "project" => self.project_dir(),
            "system" => anyhow::bail!(
                "system memory is read-only: install entries under {}; a session writes only 'project' or 'global' memory",
                self.system_dir()
                    .map(|dir| dir.display().to_string())
                    .unwrap_or_else(|| SYSTEM_MEMORY_DEFAULT_DIR.to_string())
            ),
            other => {
                anyhow::bail!("unknown memory scope '{other}'; use 'system', 'global' or 'project'")
            }
        }
    }

    /// The machine-wide directory this store reads, if system entries are in play.
    pub fn system_dir(&self) -> Option<PathBuf> {
        self.system.clone()
    }

    /// Every applicable entry: machine-wide first (they apply to every session),
    /// then project-scoped, then globals, each in file order. A file that cannot be
    /// parsed is skipped rather than failing the whole set: one malformed entry must
    /// not cost the user their other memories. Use [`MemoryStore::all_reported`]
    /// when the user should see the breakage.
    pub fn all(&self) -> Vec<Memory> {
        self.all_reported().0
    }

    /// The same list, but reporting files that could not be read. `/memory` uses
    /// this so a broken file is visible instead of silently missing.
    pub fn all_reported(&self) -> (Vec<Memory>, Vec<String>) {
        let mut memories = Vec::new();
        let mut unreadable = Vec::new();
        if let Some(dir) = self.system_dir() {
            read_scope(&dir, "system", "", &mut memories, &mut unreadable);
        }
        if !self.project.trim().is_empty() {
            if let Ok(dir) = self.project_dir() {
                read_scope(
                    &dir,
                    "project",
                    &self.project,
                    &mut memories,
                    &mut unreadable,
                );
            }
        }
        if let Ok(dir) = self.global_dir() {
            read_scope(&dir, "global", "", &mut memories, &mut unreadable);
        }
        (memories, unreadable)
    }

    /// Add an entry. Rejects a body that duplicates a live entry in the same scope,
    /// which keeps the injection from repeating itself.
    pub fn add(
        &self,
        scope: &str,
        kind: &str,
        body: &str,
        subject: &str,
        source_note: Option<&str>,
    ) -> Result<Memory> {
        self.add_full(scope, kind, body, subject, source_note, "")
    }

    /// [`MemoryStore::add`] with an explicit prompt-visible summary.
    ///
    /// `summary` is the one line the entry contributes to every later session;
    /// when it is empty the renderer falls back to the body's first sentence, so
    /// every caller that predates this argument keeps working.
    pub fn add_full(
        &self,
        scope: &str,
        kind: &str,
        body: &str,
        subject: &str,
        source_note: Option<&str>,
        summary: &str,
    ) -> Result<Memory> {
        let body = body.trim();
        if body.is_empty() {
            anyhow::bail!("memory body must not be empty");
        }
        if scope.trim() == "system" {
            // Checked before the duplicate scan so the answer is about authority,
            // not about whether a matching entry happens to exist.
            self.dir_for("system")?;
        }
        let scope = normalize_scope(scope)?;
        let project = if scope == "project" {
            let project = self.project.trim();
            if project.is_empty() {
                anyhow::bail!("a project-scoped memory needs a project directory");
            }
            project.to_string()
        } else {
            String::new()
        };
        if self
            .all()
            .iter()
            .any(|memory| memory.scope == scope && memory.body == body)
        {
            anyhow::bail!("an identical {scope} memory already exists");
        }
        let id = Uuid::now_v7().to_string();
        let now = now_iso();
        let memory = Memory {
            id,
            scope: scope.clone(),
            project: project.clone(),
            kind: match kind.trim() {
                "" => "fact".to_string(),
                kind => kind.trim().to_string(),
            },
            body: body.to_string(),
            subject: subject.trim().to_string(),
            summary: summary.trim().to_string(),
            merged_from: Vec::new(),
            source_note: source_note.map(|note| note.to_string()),
            created_at: now.clone(),
            updated_at: now,
            path: String::new(),
        };
        let dir = self.dir_for(&scope)?;
        // `.md` rather than `.json`: the file is a Markdown document with front
        // matter, so the extension should say so. `metadata_files` still reads the
        // `.json` entries written before this changed.
        let path = dir.join(format!("{}.md", memory.id));
        write_memory(&path, &MemoryFile::from_memory(&memory))?;
        Ok(Memory {
            path: path.to_string_lossy().to_string(),
            ..memory
        })
    }

    /// Rewrite an entry's body in place, keeping its file (and therefore its id and
    /// its `git` history). This is the edit path `/memory edit` uses, and it is
    /// also how a correction reaches a file the user edited by hand.
    pub fn update(&self, id: &str, body: &str, kind: Option<&str>) -> Result<Memory> {
        let edit = EntryEdit {
            body: body.to_string(),
            kind: kind.map(str::to_string),
            ..EntryEdit::default()
        };
        self.update_full(id, &edit)
    }

    /// Rewrite an entry from a partial edit, leaving every field the edit does not
    /// mention exactly as the file had it.
    ///
    /// `/memorize` needs this: a consolidation rewrites the body *and* the summary
    /// together, and a merge also records which ids it absorbed. One field at a
    /// time would mean several whole-file writes for one logical change, which is
    /// what makes an interrupted pass leave a half-rewritten entry.
    pub fn update_full(&self, id: &str, edit: &EntryEdit) -> Result<Memory> {
        let body = edit.body.trim();
        if body.is_empty() {
            anyhow::bail!("memory body must not be empty");
        }
        let memory = self.find(id)?.ok_or_else(|| {
            anyhow::anyhow!("no memory matches '{id}'; run /memory to see the ids")
        })?;
        self.ensure_writable(&memory)?;
        let path = PathBuf::from(&memory.path);
        // Re-read from disk so unknown keys and the original header survive the
        // rewrite: an edit must not drop a field this version does not know about.
        let mut file = match fs::read_to_string(&path) {
            Ok(text) => {
                MemoryFile::parse(&text).unwrap_or_else(|_| MemoryFile::from_memory(&memory))
            }
            Err(_) => MemoryFile::from_memory(&memory),
        };
        file.header
            .insert("version".to_string(), Value::from(FORMAT_VERSION));
        if !file.header.contains_key("id") {
            file.header
                .insert("id".to_string(), Value::from(memory.id.clone()));
        }
        if let Some(kind) = edit
            .kind
            .as_deref()
            .map(str::trim)
            .filter(|k| !k.is_empty())
        {
            file.header.insert("kind".to_string(), Value::from(kind));
        }
        if let Some(summary) = edit.summary.as_deref().map(str::trim) {
            if summary.is_empty() {
                file.header.remove("summary");
            } else {
                file.header
                    .insert("summary".to_string(), Value::from(summary));
            }
        }
        if let Some(subject) = edit.subject.as_deref().map(str::trim) {
            if subject.is_empty() {
                file.header.remove("subject");
            } else {
                file.header
                    .insert("subject".to_string(), Value::from(subject));
            }
        }
        if !edit.merged_from.is_empty() {
            // Absorbed ids accumulate: a second merge must not forget the first.
            let mut merged = memory.merged_from.clone();
            for absorbed in &edit.merged_from {
                if !merged.contains(absorbed) {
                    merged.push(absorbed.clone());
                }
            }
            file.header
                .insert("merged_from".to_string(), Value::from(merged.join(", ")));
        }
        file.header
            .insert("updated_at".to_string(), Value::from(now_iso()));
        file.body = body.to_string();
        write_memory(&path, &file)?;
        Ok(self.find(id)?.unwrap_or(memory))
    }

    /// Move an entry's file into `<memory-dir>/.trash/`, so it stops being injected
    /// without being destroyed.
    ///
    /// `/memorize` needs a prune step to be useful, and a delete has no undo here:
    /// `.agents/` is git-ignored, so the file has no history to recover from.
    /// [`memory_files`] only reads the top level of a memory directory, so a file
    /// in `.trash/` is simply not seen any more.
    ///
    /// The filename keeps the entry id and has the move time prefixed, so two
    /// retirements of the same id (`/memory` cannot create one, but a hand-written
    /// file can) never overwrite each other.
    pub fn retire(&self, id: &str, reason: &str) -> Result<Memory> {
        let memory = self.find(id)?.ok_or_else(|| {
            anyhow::anyhow!("no memory matches '{id}'; run /memory to see the ids")
        })?;
        self.ensure_writable(&memory)?;
        let path = PathBuf::from(&memory.path);
        let parent = path
            .parent()
            .ok_or_else(|| anyhow::anyhow!("memory {} has no directory", memory.path))?;
        let trash = parent.join(MEMORY_TRASH_DIR);
        fs::create_dir_all(&trash).with_context(|| format!("creating {}", trash.display()))?;
        let stem = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("entry");
        let stamp = now_iso().replace([':', '.'], "-");
        let target = trash.join(format!("{stamp}-{stem}.md"));
        // A sidecar note keeps the *reason* next to the file, so a later reader can
        // tell a deliberate prune from an accidental one.
        if !reason.trim().is_empty() {
            let _ = fs::write(
                trash.join(format!("{stamp}-{stem}.reason.txt")),
                format!("retired: {}\nreason: {}\n", now_iso(), reason.trim()),
            );
        }
        fs::rename(&path, &target)
            .with_context(|| format!("moving {} into {}", path.display(), trash.display()))?;
        Ok(memory)
    }

    /// Delete an entry's file.
    pub fn remove(&self, id: &str) -> Result<Memory> {
        let memory = self.find(id)?.ok_or_else(|| {
            anyhow::anyhow!("no memory matches '{id}'; run /memory to see the ids")
        })?;
        self.ensure_writable(&memory)?;
        fs::remove_file(&memory.path).with_context(|| format!("removing {}", memory.path))?;
        Ok(memory)
    }

    /// Resolve a full id or a unique prefix of it.
    ///
    /// Both the start and the end of the id are accepted. A hand-written file may
    /// carry any id at all, and the handle the tools print is the *tail* (see
    /// [`short_id`]), so matching only the start would make the printed handle
    /// unusable.
    pub fn find(&self, prefix: &str) -> Result<Option<Memory>> {
        match self.matching(prefix)? {
            matches if matches.is_empty() => Ok(None),
            mut matches if matches.len() == 1 => Ok(matches.pop()),
            matches => anyhow::bail!(
                "'{}' is ambiguous ({} memories match): {}; use more characters",
                prefix,
                matches.len(),
                matches
                    .iter()
                    .map(|memory| short_id(&memory.id))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }

    /// Every entry whose id starts or ends with `prefix`.
    pub fn matching(&self, prefix: &str) -> Result<Vec<Memory>> {
        let prefix = prefix.trim().to_ascii_lowercase();
        if prefix.is_empty() {
            anyhow::bail!("empty memory id; run /memory to see the ids");
        }
        Ok(self
            .all()
            .into_iter()
            .filter(|memory| {
                let id = memory.id.to_ascii_lowercase();
                id.starts_with(&prefix) || id.ends_with(&prefix)
            })
            .collect())
    }

    /// Literal, ANDed full-text search over the entries, ranked by term frequency.
    ///
    /// There is no FTS index any more: at this size (tens of entries) a linear scan
    /// is faster than opening one, and it has no index to keep in sync with a file
    /// the user just edited. Matching is case-insensitive and per term, so a code
    /// query like `str_replace - exact` works without FTS5 quoting rules.
    pub fn search(&self, query: &str, limit: usize) -> Vec<MemoryHit> {
        search_entries(self.all(), query, limit, false)
    }

    /// Like [`MemoryStore::search`], but matches entries containing *any* term.
    /// Clustering wants recall, an explicit search wants precision.
    pub fn search_any(&self, query: &str, limit: usize) -> Vec<MemoryHit> {
        search_entries(self.all(), query, limit, true)
    }

    pub fn count(&self) -> usize {
        self.all().len()
    }

    /// Refuse to change an entry that belongs to the machine rather than the user.
    ///
    /// The file lives in `/etc` (or another administrator-owned directory), so a
    /// model turn or `/memory` must not rewrite it even by accident. Retiring,
    /// editing and deleting all pass through here so no one of them can widen the
    /// rule the others enforce.
    fn ensure_writable(&self, memory: &Memory) -> Result<()> {
        if memory.scope != "system" {
            return Ok(());
        }
        anyhow::bail!(
            "memory {} is system-scoped and read-only; an administrator manages it at {}",
            short_id(&memory.id),
            memory.path
        )
    }
}

pub(super) fn search_entries(
    entries: Vec<Memory>,
    query: &str,
    limit: usize,
    any: bool,
) -> Vec<MemoryHit> {
    let terms: Vec<String> = query
        .split_whitespace()
        .map(|term| term.to_lowercase())
        .filter(|term| term.chars().any(char::is_alphanumeric))
        .collect();
    if terms.is_empty() {
        return Vec::new();
    }
    let mut hits: Vec<MemoryHit> = entries
        .into_iter()
        .filter_map(|memory| {
            let haystack = format!("{} {}", memory.subject, memory.body).to_lowercase();
            let matched = if any {
                terms.iter().any(|term| haystack.contains(term))
            } else {
                terms.iter().all(|term| haystack.contains(term))
            };
            if !matched {
                return None;
            }
            // More distinct terms found means a better match; the body length
            // breaks ties in favour of the concise entry, like BM25 did.
            let score = terms
                .iter()
                .filter(|term| haystack.contains(term.as_str()))
                .count() as f64
                / (haystack.len() as f64 + 1.0);
            Some(MemoryHit { memory, score })
        })
        .collect();
    hits.sort_by(|left, right| {
        right
            .score
            .partial_cmp(&left.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    hits.truncate(limit.clamp(1, 50));
    hits
}

pub(super) fn normalize_scope(scope: &str) -> Result<String> {
    match scope.trim() {
        "system" => Ok("system".to_string()),
        "global" => Ok("global".to_string()),
        "project" => Ok("project".to_string()),
        other => {
            anyhow::bail!("unknown memory scope '{other}'; use 'system', 'global' or 'project'")
        }
    }
}

pub(super) fn read_scope(
    dir: &Path,
    scope: &str,
    project: &str,
    out: &mut Vec<Memory>,
    unreadable: &mut Vec<String>,
) {
    let Ok(paths) = memory_files(dir) else {
        return;
    };
    for path in paths {
        let Ok(text) = fs::read_to_string(&path) else {
            unreadable.push(format!("{}: unreadable", path.display()));
            continue;
        };
        match MemoryFile::parse(&text) {
            Ok(file) => {
                let memory = file.to_memory(scope, project, &path);
                if memory.body.is_empty() {
                    unreadable.push(format!("{}: empty body", path.display()));
                    continue;
                }
                out.push(memory);
            }
            Err(error) => unreadable.push(format!("{}: {:#}", path.display(), error)),
        }
    }
}

pub(super) fn write_memory(path: &Path, file: &MemoryFile) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    let text = file.write();
    // Write then rename so an interrupted write cannot leave a half-file that the
    // next history build would skip. The temp name keeps the target's own
    // extension (`.json.tmp` / `.md.tmp`), so it is never picked up as a memory
    // itself: only the exact `json`/`md` extensions are read.
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("json");
    let temporary = path.with_extension(format!("{extension}.tmp"));
    fs::write(&temporary, text).with_context(|| format!("writing {}", temporary.display()))?;
    fs::rename(&temporary, path).with_context(|| format!("renaming into {}", path.display()))?;
    Ok(())
}
