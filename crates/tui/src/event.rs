//! Background crossterm event reader.
//!
//! `crossterm::event::read` is blocking, so a dedicated thread feeds a channel.
//! The polling interval lets [`EventReader`] shut down promptly on drop instead
//! of leaving a thread blocked on stdin.
//!
//! The reader can also be paused: an external interactive program (such as the
//! editor started by `/skill:<name> edit`) must read the terminal itself, so the
//! TUI must stop consuming keys first.

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossterm::event::{self, Event};

/// How long [`EventReader::pause`] waits for the reader thread to stop reading.
/// One poll interval plus slack, so a paused reader is never mid-`read`.
const PAUSE_TIMEOUT: Duration = Duration::from_millis(500);

pub struct EventReader {
    stop: Arc<AtomicBool>,
    pause: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl EventReader {
    pub fn spawn() -> io::Result<(Self, Receiver<Event>)> {
        let (tx, rx) = mpsc::channel::<Event>();
        let stop = Arc::new(AtomicBool::new(false));
        let pause = Arc::new(AtomicBool::new(false));
        let paused = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let thread_pause = Arc::clone(&pause);
        let thread_paused = Arc::clone(&paused);

        let handle = thread::Builder::new()
            .name("tui-events".to_string())
            .spawn(move || {
                while !thread_stop.load(Ordering::Relaxed) {
                    if thread_pause.load(Ordering::Relaxed) {
                        thread_paused.store(true, Ordering::Relaxed);
                        thread::sleep(Duration::from_millis(10));
                        continue;
                    }
                    match event::poll(Duration::from_millis(100)) {
                        Ok(true) => {
                            // Re-check before consuming: `poll` leaves the event
                            // buffered, while `read` would take it away from the
                            // external program that is about to start.
                            if thread_pause.load(Ordering::Relaxed) {
                                thread_paused.store(true, Ordering::Relaxed);
                                continue;
                            }
                            match event::read() {
                                Ok(event) => {
                                    if tx.send(event).is_err() {
                                        break;
                                    }
                                }
                                Err(_) => break,
                            }
                        }
                        Ok(false) => {}
                        Err(_) => break,
                    }
                }
                thread_paused.store(true, Ordering::Relaxed);
            })?;

        Ok((
            Self {
                stop,
                pause,
                paused,
                handle: Some(handle),
            },
            rx,
        ))
    }

    /// Stops the reader from consuming terminal input, waiting until it is idle
    /// (or [`PAUSE_TIMEOUT`] elapses). Events already queued stay queued.
    pub fn pause(&self) {
        self.paused.store(false, Ordering::Relaxed);
        self.pause.store(true, Ordering::Relaxed);
        let deadline = Instant::now() + PAUSE_TIMEOUT;
        while !self.paused.load(Ordering::Relaxed) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Lets the reader consume terminal input again.
    pub fn resume(&self) {
        self.paused.store(false, Ordering::Relaxed);
        self.pause.store(false, Ordering::Relaxed);
    }
}

impl Drop for EventReader {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // Unblock a paused reader so the join below cannot wait forever.
        self.resume();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}