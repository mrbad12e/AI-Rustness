use super::*;

#[test]
fn managed_jobs_are_counted_and_rendered_in_the_panel() {
    let mut app = App::new("test");
    app.apply(Update::BackgroundJobs(vec![ManagedJobRow {
        id: "job-1".into(),
        kind: "shell".into(),
        label: "cargo build".into(),
        command: "cargo build".into(),
        status: "running".into(),
        log: "Compiling crate".into(),
    }]));
    assert_eq!(app.total_background_jobs(), 1);
    assert_eq!(app.running_shells(), 1);
    app.handle_event(Event::Key(ctrl(KeyCode::Char('b'))));
    let mut buffer = Vec::new();
    crate::render::draw(&mut buffer, &mut app, 80, 24).unwrap();
    let text = String::from_utf8_lossy(&buffer);
    assert!(text.contains("model-job-1"));
    assert!(text.contains("cargo build"));
    assert!(text.contains("Compiling crate"));
}

#[test]
fn ctrl_d_on_a_managed_job_emits_a_kill_action() {
    let mut app = App::new("test");
    app.apply(Update::Info("show panel".into()));
    app.apply(Update::BackgroundJobs(vec![ManagedJobRow {
        id: "job-2".into(),
        kind: "shell".into(),
        label: "cargo test".into(),
        command: "cargo test".into(),
        status: "running".into(),
        log: String::new(),
    }]));
    app.handle_event(Event::Key(ctrl(KeyCode::Char('b'))));
    assert_eq!(
        app.handle_event(Event::Key(ctrl(KeyCode::Char('d')))),
        Some(Action::KillManagedJob("job-2".into()))
    );
}
