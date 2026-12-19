//! Asset store: hashing, dedupe, links, missing files, and the sweep.

use super::*;

const PNG: &[u8] = &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3, 4];

#[test]
fn sha256_matches_the_nist_vectors() {
    assert_eq!(
        content_id(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        content_id(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[test]
fn the_same_bytes_are_stored_once() {
    let dir = TempDir::new("assets-dedupe");
    let store = Store::open(dir.db()).unwrap();
    let first = store.put_asset(PNG, "image/png", "a.png").unwrap();
    let second = store.put_asset(PNG, "image/png", "b.png").unwrap();
    assert_eq!(first.sha256, second.sha256);

    let assets = dir.0.join("assets");
    let entries: Vec<_> = fs::read_dir(&assets).unwrap().collect();
    assert_eq!(entries.len(), 1, "one file per distinct content");
    assert_eq!(store.asset_bytes(&first.sha256).unwrap(), PNG);
}

#[test]
fn an_attachment_round_trips_with_its_message() {
    let dir = TempDir::new("assets-roundtrip");
    let mut store = Store::open(dir.db()).unwrap();
    let session = new_session(&mut store, "vision");
    let asset = store.put_asset(PNG, "image/png", "shot.png").unwrap();
    store
        .append_message_with_assets(
            &session.id,
            1,
            &NewMessage::user("[image: shot.png]"),
            &[asset.clone()],
        )
        .unwrap();

    let loaded = store.load_session(&session.id).unwrap();
    let row = loaded.messages.iter().find(|row| row.seq == 1).unwrap();
    assert_eq!(row.content.as_deref(), Some("[image: shot.png]"));
    assert_eq!(row.assets.len(), 1);
    assert_eq!(row.assets[0].asset.sha256, asset.sha256);
    assert_eq!(row.assets[0].asset.mime, "image/png");
    assert_eq!(row.assets[0].data.as_deref(), Some(PNG));
}

#[test]
fn a_missing_file_does_not_break_the_session() {
    let dir = TempDir::new("assets-missing");
    let mut store = Store::open(dir.db()).unwrap();
    let session = new_session(&mut store, "vision");
    let asset = store.put_asset(PNG, "image/png", "gone.png").unwrap();
    store
        .append_message_with_assets(&session.id, 1, &NewMessage::user("look"), &[asset.clone()])
        .unwrap();
    fs::remove_file(dir.0.join("assets").join(&asset.sha256)).unwrap();

    let loaded = store.load_session(&session.id).unwrap();
    let row = loaded.messages.iter().find(|row| row.seq == 1).unwrap();
    assert_eq!(row.assets.len(), 1);
    assert!(
        row.assets[0].data.is_none(),
        "the link survives, the bytes do not"
    );
}

#[test]
fn the_sweep_keeps_every_referenced_file() {
    let dir = TempDir::new("assets-gc");
    let mut store = Store::open(dir.db()).unwrap();
    let session = new_session(&mut store, "vision");
    let kept = store.put_asset(PNG, "image/png", "kept.png").unwrap();
    let orphan = store
        .put_asset(b"orphan", "image/png", "orphan.png")
        .unwrap();
    store
        .append_message_with_assets(&session.id, 1, &NewMessage::user("kept"), &[kept.clone()])
        .unwrap();
    // A stale temp file from a crash between write and rename.
    fs::write(dir.0.join("assets").join("deadbeef.tmp-1"), b"partial").unwrap();

    assert_eq!(store.gc_assets().unwrap(), 2);
    assert!(dir.0.join("assets").join(&kept.sha256).exists());
    assert!(!dir.0.join("assets").join(&orphan.sha256).exists());
}

#[test]
fn a_hash_that_is_not_a_hash_cannot_escape_the_directory() {
    let dir = TempDir::new("assets-traversal");
    let store = Store::open(dir.db()).unwrap();
    assert!(store.asset_bytes("../harness.db").is_err());
    assert!(store.asset_bytes(&"A".repeat(64)).is_err());
}

#[test]
fn deleting_a_session_releases_its_links() {
    let dir = TempDir::new("assets-cascade");
    let mut store = Store::open(dir.db()).unwrap();
    let session = new_session(&mut store, "vision");
    let asset = store.put_asset(PNG, "image/png", "shot.png").unwrap();
    store
        .append_message_with_assets(&session.id, 1, &NewMessage::user("look"), &[asset.clone()])
        .unwrap();
    store.delete_session(&session.id).unwrap();
    assert_eq!(store.gc_assets().unwrap(), 1);
}
