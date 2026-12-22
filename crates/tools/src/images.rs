//! Image tools: reading a picture for the model to look at, and generating one.
//!
//! Reading is the unusual half. A tool returns a `String`, and no provider in this
//! harness's supported set reliably accepts an image inside `role: "tool"`, so
//! `read_image` validates the file and says it was attached; the *turn runner*
//! (`chat::turn`) appends the bytes as a user part after the tool result. That
//! keeps `execute_tool`'s contract, the 40k clip, and every provider that accepts
//! images on a user message.
//!
//! Generating writes a file and returns its path. The base64 never becomes a tool
//! result: the clip would corrupt it, and the model should look at the artifact
//! with `read_image` rather than pay to have it in the transcript twice.
//!
//! The three request/response shapes live in [`adapter`]: an OpenAI-compatible
//! endpoint, a serverless runner (Replicate's predictions API) and NVIDIA NIM's native
//! `genai` route. This module owns everything that is the same for all three — the
//! prompt checks, naming the file, checking that the bytes are a picture.

pub(crate) mod adapter;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use adapter::ImageAdapter;

/// The producer side's configuration, installed once by the binary at startup.
///
/// A process-wide handle for the same reason the knowledge tools have one: the
/// `execute_tool` signature must stay stable, and `tools` cannot read
/// `~/.agents/credential/config.json` (that is `app`'s job). `None` means image
/// generation was not configured, and the tool refuses with a sentence saying so.
#[derive(Clone, Debug)]
pub struct ImageConfig {
    /// The image endpoint's API base, for example `https://api.openai.com/v1`.
    pub base_url: String,
    /// Which adapter speaks to `base_url`.
    pub adapter: ImageAdapter,
    pub api_key: String,
    pub model: String,
    /// Default `WxH` when a call does not name one.
    pub size: String,
    /// Where a generated file goes when the call does not name a path.
    pub dir: PathBuf,
}

static CONFIG: OnceLock<Option<ImageConfig>> = OnceLock::new();

/// Installs the producer configuration. The first call wins, so one test cannot
/// redirect another mid-run — the same rule every other process-wide handle has.
pub fn configure_images(config: Option<ImageConfig>) {
    let _ = CONFIG.set(config);
}

/// The installed producer configuration, if any.
pub fn image_config() -> Option<&'static ImageConfig> {
    CONFIG.get().and_then(|config| config.as_ref())
}

/// More than this and the provider's request ceiling is in reach before the
/// conversation is; refusing is the honest failure, truncating is a corrupt image.
pub const MAX_IMAGE_BYTES: u64 = 8 * 1024 * 1024;

/// The prompt length a provider will usually accept.
pub const MAX_PROMPT_CHARS: usize = 8_000;

/// A validated image read from disk.
#[derive(Debug, Clone)]
pub struct LoadedImage {
    pub path: String,
    pub mime: String,
    pub data: Vec<u8>,
}

impl LoadedImage {
    /// A label for the transcript row: `image/png, 412 kB`.
    pub fn label(&self) -> String {
        format!("{}, {}", self.mime, size_label(self.data.len() as u64))
    }
}

/// Validates and reads one image.
///
/// The mime type comes from the bytes, never the extension: a `.png` holding
/// prose is refused with a sentence that says what it actually is, instead of
/// being sent to the provider as a corrupt image part.
pub fn load_image(path: &str) -> Result<LoadedImage, String> {
    let meta = fs::metadata(path).map_err(|error| format!("read_image({}): {}", path, error))?;
    if meta.len() > MAX_IMAGE_BYTES {
        return Err(format!(
            "read_image({}): image is {} (max {}). Shrink it with bash (for example \
			 `convert` or `magick -resize`) and try again.",
            path,
            size_label(meta.len()),
            size_label(MAX_IMAGE_BYTES)
        ));
    }
    let data = fs::read(path).map_err(|error| format!("read_image({}): {}", path, error))?;
    let mime = sniff_image(&data).ok_or_else(|| {
        format!(
            "read_image({}): not a PNG, JPEG, GIF, or WebP image; use read_file for text",
            path
        )
    })?;
    Ok(LoadedImage {
        path: path.to_string(),
        mime: mime.to_string(),
        data,
    })
}

/// `read_image`: validate, and say what the turn is about to attach.
pub(super) fn read_image(path: &str) -> Result<String, String> {
    let image = load_image(path)?;
    Ok(format!(
        "[image attached: {} ({})]\nThe image follows in the next user message. \
		 Describe what you actually see rather than assuming from the file name.",
        image.path,
        image.label()
    ))
}

/// The mime type of an image, judged by its first bytes.
pub(super) fn sniff_image(bytes: &[u8]) -> Option<&'static str> {
    let prefix = &bytes[..bytes.len().min(12)];
    if prefix.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) {
        return Some("image/png");
    }
    if prefix.starts_with(&[0xff, 0xd8, 0xff]) {
        return Some("image/jpeg");
    }
    if prefix.starts_with(b"GIF87a") || prefix.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    if prefix.starts_with(b"RIFF") && prefix.len() >= 12 && &prefix[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    None
}

/// `generate_image`: one request, one file, one path.
pub(super) fn generate_image(
    prompt: &str,
    path: Option<&str>,
    size: Option<&str>,
    model: Option<&str>,
) -> Result<String, String> {
    let Some(config) = image_config() else {
        return Err(
            "generate_image: no image provider is configured. Add an `[image]` section \
			 (`provider`, optional `model` and `size`, optional `dir`) to \
			 .agents/config.toml; the provider must be one already listed in \
			 ~/.agents/credential/config.json."
                .to_string(),
        );
    };
    let prompt = prompt.trim();
    if prompt.is_empty() {
        return Err("generate_image: 'prompt' is empty".to_string());
    }
    if prompt.chars().count() > MAX_PROMPT_CHARS {
        return Err(format!(
            "generate_image: prompt is {} characters; the limit is {}",
            prompt.chars().count(),
            MAX_PROMPT_CHARS
        ));
    }

    let model = model.unwrap_or(&config.model);
    let size = size.unwrap_or(&config.size);
    let client = reqwest::blocking::Client::builder()
        .user_agent("my-rust-harness/0.1.0")
        .timeout(adapter::GENERATION_TIMEOUT)
        .build()
        .map_err(|error| format!("generate_image: failed to build client: {}", error))?;
    let data = adapter::generate(&client, config, model, prompt, size)
        .map_err(|error| format!("generate_image: {error}"))?;
    let mime = sniff_image(&data).ok_or_else(|| {
        "generate_image: the provider returned bytes that are not an image".to_string()
    })?;

    let target = match path {
        Some(path) => PathBuf::from(path),
        // The extension follows the bytes, not the provider's config: a model that
        // returns JPEG must not be saved as a `.png`.
        None => default_path(&config.dir, prompt, mime),
    };
    if let Some(parent) = target.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|error| format!("generate_image: creating {}: {}", parent.display(), error))?;
    }
    fs::write(&target, &data)
        .map_err(|error| format!("generate_image: writing {}: {}", target.display(), error))?;

    Ok(format!(
        "generated image: {} ({}, {}, model {})\n\
		 [the image is not attached to the conversation; call read_image on that path to look at it]\n\
		 [generation is billed per image by the provider and is not counted by /cost]",
        target.display(),
        size_label(data.len() as u64),
        size,
        model
    ))
}

/// `WIDTHxHEIGHT` as two positive integers.
///
/// Only the NIM adapter needs numbers; the OpenAI adapter passes the string through
/// for the provider to judge, so a typo there keeps its provider error.
pub(super) fn parse_size(size: &str) -> Result<(u32, u32), String> {
    let (width, height) = size
        .split_once(['x', 'X'])
        .ok_or_else(|| format!("'size' must be WIDTHxHEIGHT, got '{size}'"))?;
    let width = width.trim().parse::<u32>().ok().filter(|value| *value > 0);
    let height = height.trim().parse::<u32>().ok().filter(|value| *value > 0);
    match (width, height) {
        (Some(width), Some(height)) => Ok((width, height)),
        _ => Err(format!(
            "'size' must be two positive integers like 1024x1024, got '{size}'"
        )),
    }
}

/// `generated/<slug>-<millis>.<ext>`, so two generations never collide and the
/// name still says what the picture is.
fn default_path(dir: &Path, prompt: &str, mime: &str) -> PathBuf {
    let extension = match mime {
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        _ => "png",
    };
    let slug: String = prompt
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() {
                ch.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect::<String>()
        .split('-')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    let slug: String = slug.chars().take(48).collect();
    let slug = if slug.is_empty() {
        "image".to_string()
    } else {
        slug
    };
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or(0);
    dir.join(format!("{slug}-{millis}.{extension}"))
}

fn size_label(bytes: u64) -> String {
    match bytes {
        bytes if bytes >= 1024 * 1024 => format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0)),
        bytes if bytes >= 1024 => format!("{:.0} kB", bytes as f64 / 1024.0),
        bytes => format!("{bytes} B"),
    }
}
