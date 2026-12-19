use super::*;

use crate::images::adapter::{ImageAdapter, Reply, decode, prepare};
use crate::images::parse_size;

const PNG: &[u8] = &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13];

#[test]
fn load_image_reads_the_bytes_and_sniffs_the_type() {
    let dir = temp_dir("image-load");
    let path = dir.join("shot.png");
    fs::write(&path, PNG).expect("write");
    let image = load_image(path.to_str().unwrap()).expect("loads");
    assert_eq!(image.mime, "image/png");
    assert_eq!(image.data, PNG);
    assert!(image.label().starts_with("image/png, "));
}

#[test]
fn read_image_says_the_image_is_attached() {
    let dir = temp_dir("image-read");
    let path = dir.join("diagram.png");
    fs::write(&path, PNG).expect("write");
    let text = read_image(path.to_str().unwrap()).expect("reads");
    assert!(text.contains("[image attached:"), "{text}");
    assert!(
        text.contains("next user message"),
        "the model must know where to look: {text}"
    );
}

#[test]
fn read_image_refuses_text_that_is_not_an_image() {
    let dir = temp_dir("image-text");
    let path = dir.join("notes.txt");
    fs::write(&path, "just words\n").expect("write");
    let error = read_image(path.to_str().unwrap()).unwrap_err();
    assert!(error.contains("not a PNG"), "{error}");
}

#[test]
fn read_image_refuses_an_oversized_file_without_truncating_it() {
    let dir = temp_dir("image-big");
    let path = dir.join("huge.png");
    let mut file = fs::File::create(&path).expect("create");
    use std::io::Write;
    file.write_all(PNG).expect("write");
    file.set_len(MAX_IMAGE_BYTES + 1).expect("sparse");
    drop(file);
    let error = read_image(path.to_str().unwrap()).unwrap_err();
    assert!(error.contains("max 8.0 MB"), "{error}");
}

#[test]
fn parse_size_reads_the_pixels_the_nim_shape_needs() {
    assert_eq!(parse_size("1024x1024").unwrap(), (1024, 1024));
    assert_eq!(parse_size("1344X768").unwrap(), (1344, 768));
    let error = parse_size("1024").unwrap_err();
    assert!(error.contains("WIDTHxHEIGHT"), "{error}");
    let error = parse_size("0x512").unwrap_err();
    assert!(error.contains("positive integers"), "{error}");
}

#[test]
fn each_adapter_builds_its_own_request() {
    let openai = prepare(
        ImageAdapter::Openai,
        "https://api.openai.com/v1/",
        "gpt-image-1",
        "a red cube",
        "1024x1024",
    )
    .unwrap();
    assert_eq!(openai.url, "https://api.openai.com/v1/images/generations");
    assert_eq!(openai.body["size"], "1024x1024");
    assert!(openai.headers.is_empty());

    let self_hosted = prepare(
        ImageAdapter::SelfHosted,
        "https://ai.api.nvidia.com/v1/genai",
        "black-forest-labs/flux-3-image-klein",
        "a red cube",
        "1024x768",
    )
    .unwrap();
    assert_eq!(
        self_hosted.url,
        "https://ai.api.nvidia.com/v1/genai/black-forest-labs/flux-3-image-klein"
    );
    assert_eq!(self_hosted.body["width"], 1024);
    assert_eq!(self_hosted.body["height"], 768);
    assert_eq!(self_hosted.headers, vec![("Accept", "application/json")]);

    let open_weight = prepare(
        ImageAdapter::OpenWeight,
        "https://api.replicate.com/v1",
        "black-forest-labs/flux-schnell",
        "a red cube",
        "1024x1024",
    )
    .unwrap();
    assert_eq!(
        open_weight.url,
        "https://api.replicate.com/v1/models/black-forest-labs/flux-schnell/predictions"
    );
    assert_eq!(open_weight.body["input"]["prompt"], "a red cube");
    assert_eq!(open_weight.headers, vec![("Prefer", "wait=60")]);
}

#[test]
fn open_weight_refuses_a_model_that_is_not_owner_and_name() {
    let error = prepare(
        ImageAdapter::OpenWeight,
        "https://api.replicate.com/v1",
        "flux-schnell",
        "a red cube",
        "1024x1024",
    )
    .unwrap_err();
    assert!(error.contains("owner/name"), "{error}");
}

#[test]
fn a_prediction_reply_is_a_url_a_picture_or_a_pending_id() {
    match decode(
        ImageAdapter::OpenWeight,
        r#"{"id":"p1","status":"succeeded","output":["https://delivery.replicate/x.jpg"]}"#,
    )
    .unwrap()
    {
        Reply::Fetch(url) => assert_eq!(url, "https://delivery.replicate/x.jpg"),
        _ => panic!("a finished prediction with a URL must be fetched"),
    }
    match decode(
        ImageAdapter::OpenWeight,
        r#"{"status":"succeeded","output":"data:image/png;base64,AAAA"}"#,
    )
    .unwrap()
    {
        Reply::Data(encoded) => assert_eq!(encoded, "AAAA"),
        _ => panic!("a data: URL is decoded in place"),
    }
    match decode(
        ImageAdapter::OpenWeight,
        r#"{"id":"p2","status":"processing"}"#,
    )
    .unwrap()
    {
        Reply::Pending(id) => assert_eq!(id, "p2"),
        _ => panic!("a running prediction must be polled"),
    }
    let error = decode(
        ImageAdapter::OpenWeight,
        r#"{"status":"failed","error":"NSFW filter"}"#,
    )
    .unwrap_err();
    assert!(error.contains("NSFW filter"), "{error}");
}

#[test]
fn the_openai_shape_still_carries_base64() {
    match decode(ImageAdapter::Openai, r#"{"data":[{"b64_json":"AAAA"}]}"#).unwrap() {
        Reply::Data(encoded) => assert_eq!(encoded, "AAAA"),
        _ => panic!("the OpenAI shape carries base64"),
    }
}

#[test]
fn generate_image_without_a_provider_explains_the_config_key() {
    // No test installs an image config, so the process-wide handle is unset and
    // the tool must refuse with the fix, not attempt a request.
    let error = generate_image("a cat", None, None, None).unwrap_err();
    assert!(error.contains("[image]"), "{error}");
    assert!(error.contains("credential/config.json"), "{error}");
}
