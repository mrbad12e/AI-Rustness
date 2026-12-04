use std::io::{self, Write};

pub fn prompt(label: &str) -> io::Result<String> {
    Ok(prompt_or_eof(label)?.unwrap_or_default())
}

/// Like [`prompt`], but distinguishes end-of-input from an empty line.
///
/// A scripted session (`printf '...' | my-rust-harness --choose`) must stop when
/// stdin closes. Returning an empty string for EOF made the chat loop treat it
/// as a blank prompt and print `You:` forever.
pub fn prompt_or_eof(label: &str) -> io::Result<Option<String>> {
    print!("{}", label);
    io::stdout().flush()?;

    let mut input = String::new();
    if io::stdin().read_line(&mut input)? == 0 {
        return Ok(None);
    }
    Ok(Some(input.trim().to_string()))
}
