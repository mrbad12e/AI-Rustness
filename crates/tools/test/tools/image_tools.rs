use super::*;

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
fn generate_image_without_a_provider_explains_the_config_key() {
	// No test installs an image config, so the process-wide handle is unset and
	// the tool must refuse with the fix, not attempt a request.
	let error = generate_image("a cat", None, None, None).unwrap_err();
	assert!(error.contains("[image]"), "{error}");
	assert!(error.contains("credential/config.json"), "{error}");
}
