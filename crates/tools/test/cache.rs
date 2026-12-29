use super::*;

struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn fixture(name: &str) -> (Scratch, Cache) {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let home = std::env::temp_dir().join(format!("overlay-{name}-{}-{nonce}", std::process::id()));
    fs::create_dir(&home).unwrap();
    let scratch = Scratch(home.clone());
    fs::create_dir_all(home.join(".cache/tectonic")).unwrap();
    (scratch, Cache::at(&home).unwrap())
}

#[test]
fn select_program_not_argument() {
    assert!(matches("/opt/tex/bin/tectonic main.tex"));
    assert!(matches("cd -- '/some dir' && { tectonic main.tex; }"));
    assert!(!matches("echo tectonic"));
}

#[test]
fn explicit_consent_lock_and_revocation() {
    let (home, cache) = fixture("consent");
    assert!(!cache.approved());
    cache.approve().unwrap();
    let next = Cache::at(&home.0).unwrap();
    assert!(next.approved());
    let mut cmd = Command::new("bwrap");
    let lock = next.attach(&mut cmd).unwrap();
    assert!(cache.attach(&mut cmd).is_err());
    drop(lock);
    assert!(cache.attach(&mut cmd).is_ok());
    fs::remove_dir(cache.state.join("approved")).unwrap();
    assert!(!next.approved());
    fs::remove_dir(&cache.lower).unwrap();
    std::os::unix::fs::symlink(&home.0, &cache.lower).unwrap();
    assert!(Cache::at(&home.0).is_none());
}

#[test]
#[ignore = "requires unprivileged bwrap OverlayFS"]
fn real_overlay() {
    let (home, cache) = fixture("mount");
    cache.approve().unwrap();
    fs::write(cache.lower.join("old"), "host").unwrap();
    fs::write(home.0.join("hidden"), "private").unwrap();
    for script in [
        "test ! -e ../../hidden && test \"$(<old)\" = host && echo copy > old && echo new > added",
        "test \"$(<old)\" = copy && test \"$(<added)\" = new",
    ] {
        let mut cmd = Command::new("bwrap");
        cmd.args(["--ro-bind", "/", "/", "--tmpfs"]).arg(&home.0);
        let _lock = cache.attach(&mut cmd).unwrap();
        assert!(
            cmd.arg("--chdir")
                .arg(&cache.lower)
                .args(["bash", "-c", script])
                .status()
                .unwrap()
                .success()
        );
    }
    assert_eq!(fs::read_to_string(cache.lower.join("old")).unwrap(), "host");
    assert!(!cache.lower.join("added").exists());
}
