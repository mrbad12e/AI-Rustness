//! `@image.png` is an attachment the caller turns into a message part, not a text
//! block. These pin the classification, the cap, and the fall-through.

use super::*;

/// A temp directory that removes itself even when a test panics.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl std::ops::Deref for Scratch {
    type Target = PathBuf;
    fn deref(&self) -> &PathBuf {
        &self.0
    }
}

fn scratch(name: &str) -> Scratch {
    let dir = std::env::temp_dir().join(format!(
        "my-rust-harness-mentions-images-{}-{}",
        std::process::id(),
        name
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    Scratch(dir)
}

/// The smallest byte prefix that still identifies a format.
const PNG: &[u8] = &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13];

#[test]
fn a_png_mention_is_reported_as_an_image_not_inlined() {
    let dir = scratch("png");
    fs::write(dir.join("cat.png"), PNG).unwrap();

    let expanded = expand_mentions_in("look at @cat.png", &dir);
    assert_eq!(expanded.images.len(), 1);
    assert_eq!(expanded.images[0].mime, "image/png");
    assert_eq!(expanded.images[0].display, "cat.png");
    assert!(expanded.images[0].path.ends_with("cat.png"));
    assert!(
        expanded.text.contains("[image attached: cat.png]"),
        "{}",
        expanded.text
    );
    // The bytes must never become a text block: that is the mojibake this split
    // exists to avoid.
    assert!(!expanded.text.contains("<file path="), "{}", expanded.text);
}

#[test]
fn the_magic_bytes_decide_not_the_extension() {
    let dir = scratch("sniff");
    // A real PNG named `.txt`.
    fs::write(dir.join("actually.png.txt"), PNG).unwrap();
    // Prose named `.png`.
    fs::write(dir.join("prose.png"), "this is not an image\n").unwrap();

    let expanded = expand_mentions_in("a @actually.png.txt b", &dir);
    assert_eq!(expanded.images.len(), 1, "{}", expanded.text);

    let expanded = expand_mentions_in("a @prose.png b", &dir);
    assert!(expanded.images.is_empty());
    assert!(
        expanded.text.contains("<file path=\"prose.png\">"),
        "a mislabelled text file attaches as text: {}",
        expanded.text
    );
}

#[test]
fn an_oversized_image_is_refused_by_name_and_never_truncated() {
    let dir = scratch("too-big");
    let path = dir.join("huge.png");
    let mut file = fs::File::create(&path).unwrap();
    use std::io::Write;
    file.write_all(PNG).unwrap();
    // Sparse, so the test does not write 9 MB to disk.
    file.set_len(MAX_IMAGE_BYTES + 1).unwrap();
    drop(file);

    let expanded = expand_mentions_in("look @huge.png", &dir);
    assert!(expanded.images.is_empty());
    let warning = expanded.warnings.join("\n");
    assert!(warning.contains("over the 8 MB image limit"), "{warning}");
    assert!(
        !expanded.text.contains("[image attached"),
        "the transcript must not claim an image that was refused: {}",
        expanded.text
    );
}

#[test]
fn a_duplicate_mention_attaches_one_image() {
    let dir = scratch("dedupe");
    fs::write(dir.join("cat.png"), PNG).unwrap();
    let expanded = expand_mentions_in("@cat.png and again @cat.png", &dir);
    assert_eq!(expanded.images.len(), 1);
}
