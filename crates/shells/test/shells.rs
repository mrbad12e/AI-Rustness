//! Unit tests for the `shells` crate. These start real `bash` commands, so
//! each one polls with a deadline instead of assuming how fast it finishes.

use std::time::{Duration, Instant};

use super::*;

/// Polls until `done` holds. Reader threads finish after `try_wait` reports
/// the exit, so output can arrive a moment after the shell looks finished.
fn until(shells: &mut Shells, mut done: impl FnMut(&Shells) -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        shells.poll();
        if done(shells) {
            return true;
        }
        thread::sleep(Duration::from_millis(10));
    }
    false
}

#[test]
fn output_is_captured_and_the_exit_code_reported() {
    let mut shells = Shells::new();
    let id = shells.start("printf 'one\\ntwo\\n'").unwrap();
    assert_eq!(shells.running(), 1);

    assert!(until(&mut shells, |shells| {
        shells.get(id).is_some_and(|shell| {
            shell.state() == State::Done(Some(0)) && shell.last_line().as_deref() == Some("two")
        })
    }));

    let shell = shells.get(id).unwrap();
    assert_eq!(shell.command(), "printf 'one\\ntwo\\n'");
    assert_eq!(shell.output(), vec!["one".to_string(), "two".to_string()]);
    assert_eq!(shells.running(), 0);
}

#[test]
fn a_failing_command_still_reports_its_code() {
    let mut shells = Shells::new();
    let id = shells.start("exit 3").unwrap();
    assert!(until(&mut shells, |shells| {
        shells
            .get(id)
            .is_some_and(|shell| shell.state() == State::Done(Some(3)))
    }));
    assert_eq!(shells.get(id).unwrap().state().label(), "exit 3");
}

#[test]
fn killing_a_running_shell_is_reported() {
    let mut shells = Shells::new();
    let id = shells.start("sleep 5").unwrap();
    assert_eq!(shells.get(id).unwrap().state(), State::Running);

    shells.kill(id);
    assert_eq!(shells.get(id).unwrap().state(), State::Killed);
    assert_eq!(shells.running(), 0);

    // Killing an already finished shell is a no-op.
    shells.kill(id);
    assert_eq!(shells.get(id).unwrap().state(), State::Killed);
}
