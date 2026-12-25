use super::*;

#[tokio::test]
async fn answering_allow_for_this_project_writes_the_setting_and_stops_asking() {
    // The flow the feature exists for: a project needs a program the profile only
    // asks about, the user says "allow for this project", and the *next* session
    // in that directory starts already approved.
    let project = std::env::temp_dir().join(format!(
        "chat-project-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0)
    ));
    let _dir_cleanup = ScratchDir(project.clone());
    std::fs::create_dir_all(&project).unwrap();
    // A directory outside the launch directory, requested through the same
    // "allow for this project" answer. The grant has no `Rule` representation,
    // so it exercises the `access` field in project settings.
    let external = std::path::PathBuf::from("/var/tmp").join(format!("chat-external-{}", std::process::id()));
    let _external_cleanup = ScratchDir(external.clone());
    std::fs::create_dir_all(&external).unwrap();
    std::fs::write(external.join("visible.txt"), "visible").unwrap();
    let external_text = external.to_string_lossy().to_string();
    tools::sandbox::set_access_grants(Vec::new());

    // `bun` is not in the default profile, so it only "asks"; list_dir also
    // asks for read-only access to an external directory.
    let calls = serde_json::json!([
        {
            "id": "c1",
            "type": "function",
            "function": {
                "name": "bash",
                "arguments": serde_json::json!({"command": "bun --version"}).to_string()
            }
        },
        {
            "id": "c2",
            "type": "function",
            "function": {
                "name": "list_dir",
                "arguments": serde_json::json!({"path": external_text})
                .to_string()
            }
        },
        {
            "id": "c3",
            "type": "function",
            "function": {
                "name": "list_dir",
                "arguments": serde_json::json!({"path": external_text})
                .to_string()
            }
        }
    ])
    .to_string();
    let base_url = serve_one_tool_round(&calls);

    let db = std::env::temp_dir().join(format!("chat-projectdb-{}.db", std::process::id()));
    let _db_cleanup = ScratchDb(db.clone());
    let mut store = store::Store::open(&db).unwrap();

    let mut options = SessionOptions::from_json(r#"{"stream":false}"#);
    // `serve_one_tool_round` answers once and stops listening, so the turn's next
    // round fails to connect — and a connection failure is retryable. A three-attempt
    // budget keeps that genuine dead end to ~3s instead of the default budget's ~71s;
    // the retry policy is exercised by its own tests.
    options.retry_attempts = 3;
    // Rules the user already has: a denial for `ls` proves the file did not
    // replace the profile, it was inserted before it.
    let profile = permissions::default_session_rules(project.to_str().unwrap());
    let mut session = store
        .create_session(store::NewSession {
            provider: "test",
            base_url: &base_url,
            model: "test-model",
            cwd: project.to_str().unwrap(),
            system_prompt: "sys",
            options_json: &options.to_json(),
            context_window: 0,
            permissions: &profile,
            ..store::NewSession::default()
        })
        .unwrap();

    let mut history = vec![ChatMessage::new(Role::USER, "check bun")];
    let mut next_seq = 1;
    let cancel = CancelToken::default();
    let mut observer = RecordingObserver::default();
    let mut approver = ProjectApprover { asked: 0 };
    let _ = run_turn(
        &reqwest::Client::new(),
        &mut session,
        "key",
        &options,
        &mut history,
        &mut next_seq,
        &mut store,
        &mut observer,
        &mut approver,
        &Steering::default(),
        &cancel,
    )
    .await;
    assert_eq!(
        approver.asked, 2,
        "the program and first external list_dir should ask; the second list_dir in the batch should use the grant"
    );

    // The approval was recorded in the project's local settings file.
    let approval = permissions::user_approval_path(&project);
    let written =
        std::fs::read_to_string(&approval).expect("answering `project` must record the approval");
    assert!(
        written.contains("bun"),
        "the approval names the program: {written}"
    );
    assert!(
        written.contains("\"access\"") && written.contains(&external_text),
        "the directory grant must be in the same user file: {written}"
    );
    // A project directory grant is file-backed, not a session row entry.
    assert!(
        session.sandbox_grants.is_empty(),
        "a project grant must not be written to the session row: {:?}",
        session.sandbox_grants
    );
    assert!(approval.starts_with(project.join(".agents")));

    // Next session: no prompt for `bun` any more.
    crate::turn::forget_project_settings(project.to_str().unwrap());
    let next = store
        .create_session(store::NewSession {
            provider: "test",
            base_url: &base_url,
            model: "test-model",
            cwd: project.to_str().unwrap(),
            system_prompt: "sys",
            options_json: &options.to_json(),
            context_window: 0,
            permissions: &profile,
            ..store::NewSession::default()
        })
        .unwrap();
    let mut worker = next.clone();
    worker.agent = "swarm-worker:review".into();
    assert!(crate::turn::turn_grants(&worker).is_empty());
    let grants = crate::turn::turn_grants(&next);
    assert!(
        grants
            .iter()
            .any(|grant| grant.path == external_text && !grant.write),
        "the project directory grant must survive a restart: {grants:?}"
    );
    // A production turn installs this set before building the policy.
    tools::sandbox::set_access_grants(grants);
    let policy = crate::turn::policy_for_session(&next);
    assert_eq!(
        policy
            .allows(&permissions::Action::run_command("bun"))
            .unwrap(),
        permissions::Verdict::Allowed,
        "a recorded project approval must survive a restart"
    );
    assert_eq!(
        policy
            .allows(&permissions::Action::read_file(
                external.join("note.txt").to_string_lossy()
            ))
            .unwrap(),
        permissions::Verdict::Allowed,
        "the recorded read grant must apply to the file tools too"
    );
    // The profile is still in force behind the project block.
    assert_eq!(
        policy
            .allows(&permissions::Action::run_command("ls"))
            .unwrap(),
        permissions::Verdict::Denied
    );
    tools::sandbox::set_access_grants(Vec::new());
    crate::turn::forget_project_settings(project.to_str().unwrap());
}
