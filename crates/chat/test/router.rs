use super::*;

#[test]
fn command_and_config() {
    assert_eq!(objective("/goal  inspect"), Some("inspect"));
    assert_eq!(objective("/goals"), None);
    let mut data = json!({"explorer":{"max_concurrent":2,"models":[{"provider":"p","model":"m"}]}});
    assert!(config(data.to_string().as_bytes()).is_ok());
    data["explorer"]["max_concurrent"] = json!(9);
    assert!(config(data.to_string().as_bytes()).is_err());
    assert!(config(b"{}").is_err());
}

#[cfg(unix)]
fn pool(scripts: &[&str]) -> Router {
    let workers = scripts
        .iter()
        .map(|script| {
            let mut cmd = Command::new("sh");
            cmd.args(["-c", script]);
            Worker::spawn(cmd).unwrap()
        })
        .collect();
    Router {
        workers: BTreeMap::from([("r".into(), workers)]),
        models: BTreeMap::from([(
            "r".into(),
            Model {
                provider: "p".into(),
                model: "m".into(),
            },
        )]),
        parent: "root".into(),
        options: SessionOptions::default(),
        tools: vec!["grep".into()],
        count: 0,
        running: Default::default(),
    }
}

#[cfg(unix)]
#[tokio::test]
async fn crash_is_isolated_and_survivor_wakes_again() {
    let mut router = pool(&[
        "while read -r job; do echo '\"ok\"'; done",
        "read -r job; exit 1",
    ]);
    let task = json!({"role":"r","task":"inspect"});
    let first = router.submit(&task).unwrap();
    let second = router.submit(&task).unwrap();
    assert_ne!(first.split("PID ").last(), second.split("PID ").last());
    assert!(router.submit(&task).is_err());
    let token = CancelToken::default();
    let report = router
        .call("goal_wait", &Value::Null, &token)
        .await
        .unwrap();
    assert!(
        report.contains("failed") && report.contains(": ok"),
        "{report}"
    );
    let third = router.submit(&task).unwrap();
    assert_eq!(second.split("PID ").last(), third.split("PID ").last());
    assert!(
        router
            .call("goal_wait", &Value::Null, &token)
            .await
            .unwrap()
            .contains(": ok")
    );
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn cancelling_drops_both_processes() {
    let mut router = pool(&["read -r job; exec sleep 60"; 2]);
    let pids: Vec<_> = router.workers["r"]
        .iter()
        .map(|w| w.child.id().unwrap())
        .collect();
    for _ in 0..2 {
        router
            .submit(&json!({"role":"r","task":"inspect"}))
            .unwrap();
    }
    tokio::task::yield_now().await;
    let token = CancelToken::default();
    token.cancel();
    assert!(
        router
            .call("goal_wait", &Value::Null, &token)
            .await
            .is_err()
    );
    drop(router);
    tokio::time::timeout(Duration::from_secs(3), async {
        while pids
            .iter()
            .any(|pid| Path::new(&format!("/proc/{pid}")).exists())
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
}
