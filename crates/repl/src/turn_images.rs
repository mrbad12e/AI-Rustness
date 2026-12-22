use super::*;
use std::fs;

/// One image read from disk, waiting to be attached to the user message.
///
/// The bytes are here rather than in `mentions` because reading a file is the
/// caller's job: that crate stays unable to touch a session or a database.
pub struct PendingImage {
    pub mime: String,
    pub name: String,
    pub data: Vec<u8>,
}

/// Reads the bytes behind mention images, naming any that cannot be read.
///
/// One reader for every path that can attach an image — a typed turn, a `/skill`
/// invocation, a composed prompt — so the caps, the warnings and the caption
/// cannot drift between them.
pub fn load_pending_images(
    images: &[app::mentions::ImageRef],
    observer: &mut dyn ChatObserver,
) -> Vec<PendingImage> {
    let (pending, warnings) = read_pending_images(images);
    for warning in warnings {
        observer.warning(&warning);
    }
    pending
}

/// The same read, with its warnings returned instead of reported.
///
/// The TUI has no `ChatObserver` at this point in a skill invocation — it reports
/// through `Update` — so the split lets both front ends share one reader.
pub fn read_pending_images(images: &[app::mentions::ImageRef]) -> (Vec<PendingImage>, Vec<String>) {
    let mut pending = Vec::with_capacity(images.len());
    let mut warnings = Vec::new();
    for image in images {
        match fs::read(&image.path) {
            Ok(data) => pending.push(PendingImage {
                mime: image.mime.clone(),
                name: image.display.clone(),
                data,
            }),
            Err(error) => warnings.push(format!(
                "could not read image '{}': {}",
                image.display, error
            )),
        }
    }
    (pending, warnings)
}
