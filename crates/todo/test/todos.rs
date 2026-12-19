//! Unit tests for `todo`.

use super::*;

#[test]
fn add_toggle_rename_remove_round_trip() {
    let store = MemoryTodoStore::new();
    let todo = store.add(NewTodo::new("learn rust".to_string())).unwrap();
    assert!(!todo.completed);
    assert_eq!(todo.title, "learn rust");

    let toggled = store.toggle(todo.id, true).unwrap();
    assert!(toggled.completed);

    let renamed = store
        .rename(todo.id, "learn rust deeply".to_string())
        .unwrap();
    assert_eq!(renamed.title, "learn rust deeply");

    let got = store.get(todo.id).unwrap();
    assert_eq!(got.title, "learn rust deeply");
    assert!(got.completed);

    store.remove(todo.id).unwrap();
    assert!(store.get(todo.id).is_err());
    assert_eq!(store.stats().total, 0);
}

#[test]
fn list_filters_and_orders_newest_first() {
    let store = MemoryTodoStore::new();
    let a = store.add(NewTodo::new("a".to_string())).unwrap();
    let b = store.add(NewTodo::new("b".to_string())).unwrap();
    store.toggle(b.id, true).unwrap();

    let all = store.list(TodoFilter::All);
    assert_eq!(
        all.iter().map(|t| t.id).collect::<Vec<_>>(),
        vec![b.id, a.id]
    );

    let active = store.list(TodoFilter::Active);
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].id, a.id);

    let completed = store.list(TodoFilter::Completed);
    assert_eq!(completed.len(), 1);
    assert_eq!(completed[0].id, b.id);
}

#[test]
fn stats_counts() {
    let store = MemoryTodoStore::new();
    let _a = store.add(NewTodo::new("a".to_string())).unwrap();
    let b = store.add(NewTodo::new("b".to_string())).unwrap();
    store.toggle(b.id, true).unwrap();

    let stats = store.stats();
    assert_eq!(stats.total, 2);
    assert_eq!(stats.active, 1);
    assert_eq!(stats.completed, 1);
}

#[test]
fn empty_title_is_rejected() {
    let store = MemoryTodoStore::new();
    assert!(store.add(NewTodo::new("   ".to_string())).is_err());
    let todo = store.add(NewTodo::new("ok".to_string())).unwrap();
    assert!(store.rename(todo.id, "".to_string()).is_err());
}

#[test]
fn unknown_id_errors() {
    let store = MemoryTodoStore::new();
    let missing = TodoId::new();
    assert!(store.get(missing).is_err());
    assert!(store.toggle(missing, true).is_err());
    assert!(store.rename(missing, "x".to_string()).is_err());
    assert!(store.remove(missing).is_err());
}

#[test]
fn todo_short_id_is_16_chars() {
    let todo = Todo::new("buy milk".to_string());
    assert_eq!(todo.id.short().len(), 16);
}

#[test]
fn short_ids_stay_distinct_within_one_millisecond() {
    // UUIDv7 leads with the millisecond timestamp, so slicing the front of the
    // string made every TODO created in the same millisecond share a handle and
    // `todo_toggle` rejected the whole batch as ambiguous.
    let store = MemoryTodoStore::new();
    let mut seen = std::collections::HashMap::new();
    for i in 0..200 {
        let todo = store.add(NewTodo::new(format!("t{i}"))).unwrap();
        *seen.entry(todo.id.short()).or_insert(0usize) += 1;
    }
    let collisions: Vec<_> = seen.iter().filter(|(_, count)| **count > 1).collect();
    assert!(
        collisions.is_empty(),
        "short ids must stay unique for a burst of adds, collided on {:?}",
        collisions
    );
}

#[test]
fn todo_display_shows_box_and_title() {
    let todo = Todo::new("hello".to_string());
    let s = format!("{}", todo);
    assert!(s.contains("☐"));
    assert!(s.contains("hello"));
}

#[test]
fn new_todo_starts_incomplete() {
    let todo = Todo::new("task".to_string());
    assert!(!todo.completed);
}

#[test]
fn todo_id_round_trips_through_parse() {
    let todo = Todo::new("task".to_string());
    let parsed = TodoId::parse(&todo.id.to_string()).expect("parse");
    assert_eq!(parsed, todo.id);
    assert!(TodoId::parse("not-a-uuid").is_err());
}
