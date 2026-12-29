//! Linux Tectonic cache consent is independent of command permissions. The
//! selector limits unnecessary mounts; it is NOT isolation within a Bash call.
use permissions::ApprovalRequest;
use std::io;

pub fn offer(request: &ApprovalRequest<'_>) -> Option<&'static str> {
    #[cfg(target_os = "linux")]
    if request.tool == "bash"
        && linux::matches(&request.target?.target)
        && matches!(super::choose_backend(), Ok(super::Backend::Bwrap(_)))
        && linux::Cache::detect().is_some_and(|cache| !cache.approved())
    {
        return Some(
            "[c] allow once + reuse Tectonic cache\n    ALL projects: Bash calls naming tectonic share cache reads + overlay writes.",
        );
    }
    let _ = request;
    None
}

pub fn approve(request: &ApprovalRequest<'_>) -> io::Result<()> {
    if offer(request).is_some() {
        #[cfg(target_os = "linux")]
        if let Some(cache) = linux::Cache::detect() {
            return cache.approve();
        }
    }
    Err(io::Error::other("no eligible Tectonic cache"))
}

#[cfg(target_os = "linux")]
pub(super) use linux::mount;

#[cfg(target_os = "linux")]
mod linux {
    use super::io;
    use permissions::AccessGrant;
    use std::fs::{self, File};
    use std::os::unix::fs::DirBuilderExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    pub(super) fn matches(line: &str) -> bool {
        permissions::parse_programs(line)
            .iter()
            .any(|name| Path::new(name).file_name().is_some_and(|n| n == "tectonic"))
    }

    pub(super) struct Cache {
        lower: PathBuf,
        state: PathBuf,
    }

    fn real_dir(path: &Path) -> bool {
        path.is_dir() && path.canonicalize().is_ok_and(|actual| actual == path)
    }

    fn private_dir(path: &Path) -> io::Result<()> {
        if !path.exists() {
            fs::DirBuilder::new().mode(0o700).create(path)?;
        }
        if !real_dir(path) {
            return Err(io::Error::other("unsafe overlay directory"));
        }
        Ok(())
    }

    impl Cache {
        pub(super) fn detect() -> Option<Self> {
            let home = std::env::home_dir()?;
            if home.starts_with("/tmp")
                || std::env::var_os("TECTONIC_CACHE_DIR").is_some()
                || std::env::var_os("XDG_CACHE_HOME")
                    .is_some_and(|v| Path::new(&v) != home.join(".cache"))
            {
                return None;
            }
            Self::at(&home)
        }

        fn at(home: &Path) -> Option<Self> {
            let lower = home.join(".cache/tectonic");
            real_dir(&lower).then(|| Self {
                lower,
                state: home.join(".agents/tectonic-overlay"),
            })
        }

        pub(super) fn approved(&self) -> bool {
            real_dir(&self.state.join("approved"))
        }

        pub(super) fn approve(&self) -> io::Result<()> {
            private_dir(self.state.parent().unwrap())?;
            private_dir(&self.state)?;
            private_dir(&self.state.join("upper"))?;
            private_dir(&self.state.join("work"))?;
            private_dir(&self.state.join("approved"))
        }

        fn attach(&self, cmd: &mut Command) -> io::Result<File> {
            let lock = File::open(&self.state)?;
            lock.try_lock().map_err(|e| {
                io::Error::other(format!("Tectonic overlay busy; retry later: {e}"))
            })?;
            let upper = self.state.join("upper");
            let work = self.state.join("work");
            if !real_dir(&upper) || !real_dir(&work) || !real_dir(&self.lower) {
                return Err(io::Error::other("invalid Tectonic overlay paths"));
            }
            cmd.arg("--overlay-src")
                .arg(&self.lower)
                .arg("--overlay")
                .arg(upper)
                .arg(work)
                .arg(&self.lower);
            Ok(lock)
        }
    }

    pub(crate) fn mount(
        cmd: &mut Command,
        line: &str,
        project: &Path,
        grants: &[AccessGrant],
    ) -> io::Result<Option<File>> {
        if !matches(line) {
            return Ok(None);
        }
        let Some(cache) = Cache::detect().filter(Cache::approved) else {
            return Ok(None);
        };
        for root in std::iter::once(project).chain(grants.iter().map(|g| Path::new(&g.path))) {
            for path in [&cache.lower, &cache.state] {
                if root.starts_with(path) || path.starts_with(root) {
                    return Err(io::Error::other(
                        "Tectonic overlay overlaps project or directory grant",
                    ));
                }
            }
        }
        cache.attach(cmd).map(Some)
    }

    #[cfg(test)]
    mod tests {
        include!("../../test/cache.rs");
    }
}
