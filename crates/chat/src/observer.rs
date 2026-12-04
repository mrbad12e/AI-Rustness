//! Plain-stdout observer used by the non-TUI front ends.

use chat_protocol::ChatObserver;

/// Preserves the CLI's existing output format and prints streamed text live.
#[derive(Default)]
pub struct PrintObserver {
    thinking_open: bool,
    assistant_open: bool,
}

impl PrintObserver {
    fn flush_stdout() {
        use std::io::Write;
        let _ = std::io::stdout().flush();
    }
}

impl ChatObserver for PrintObserver {
    fn attribution(&mut self, who: &str) {
        println!("{}", who);
    }

    fn thinking(&mut self, text: &str) {
        println!("\n[thinking]\n{}\n[/thinking]", text);
    }

    fn thinking_delta(&mut self, text: &str) {
        if !self.thinking_open {
            print!("\n[thinking]\n");
            self.thinking_open = true;
        }
        print!("{}", text);
        Self::flush_stdout();
    }

    fn thinking_end(&mut self) {
        if self.thinking_open {
            println!("\n[/thinking]");
            self.thinking_open = false;
        }
    }

    fn assistant(&mut self, text: &str) {
        println!("Assistant: {}", text);
    }

    fn assistant_delta(&mut self, text: &str) {
        if !self.assistant_open {
            print!("Assistant: ");
            self.assistant_open = true;
        }
        print!("{}", text);
        Self::flush_stdout();
    }

    fn assistant_end(&mut self) {
        if self.assistant_open {
            println!();
            self.assistant_open = false;
        }
    }

    fn tool_call(&mut self, name: &str, arguments: &str) {
        println!("\n-> {}({})", name, arguments);
    }

    fn tool_result(&mut self, _name: &str, text: &str, _is_error: bool) {
        println!("{}", text);
    }

    fn error(&mut self, text: &str) {
        eprintln!("{}", text);
    }

    fn warning(&mut self, text: &str) {
        eprintln!("warning: {}", text);
    }

    fn info(&mut self, text: &str) {
        println!("{}", text);
    }
}
