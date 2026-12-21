use super::*;

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn init_refuses_an_existing_agents_file() {
    let scratch = Scratch(
        std::env::temp_dir().join(format!("harness-init-preflight-{}", std::process::id())),
    );
    fs::create_dir(&scratch.0).unwrap();
    let path = scratch.0.join("AGENTS.md");
    assert!(ensure_missing(&path).is_ok());
    fs::write(&path, "existing guidance").unwrap();
    assert!(
        ensure_missing(&path)
            .unwrap_err()
            .to_string()
            .contains("refusing to overwrite")
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), "existing guidance");
}
