//! Verifies Rustlog macro expansion with a renamed dependency.

#![cfg(test)]

use diagnostics::{Destination, Level, LevelFilter, Logger, TextFormatter, Timestamp};
use std::{
    io::{self, Write},
    sync::{Arc, Mutex},
};

#[derive(Clone, Default)]
struct Output(Arc<Mutex<Vec<u8>>>);

impl Write for Output {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn external_hygiene_with_renamed_crate() {
    // Deliberately shadow common expansion names at the call site.
    macro_rules! format_args {
        (@check) => {};
        ($($arg:tt)*) => {
            compile_error!("caller format_args used")
        };
    }
    macro_rules! module_path {
        (@check) => {};
        () => {
            compile_error!("caller module_path used")
        };
    }
    format_args!(@check);
    module_path!(@check);

    let output = Output::default();
    let logger = Logger::builder()
        .level(LevelFilter::Trace)
        .destination(
            Destination::writer(output.clone())
                .formatter(TextFormatter::default().timestamp(Timestamp::Off)),
        )
        .build()
        .unwrap();
    logger.clone().install().unwrap();
    let request = "abc";
    diagnostics::info!(target: "global", request = request, concat!("request ", "accepted"));
    diagnostics::log!(Level::Debug, logger: logger, "request = {request}");
    let value = diagnostics::scope_time!(logger: logger, level: Level::Trace, target: "scope", "timer", {
        1 + 2
    });
    assert_eq!(value, 3);
    let output = String::from_utf8(output.0.lock().unwrap().clone()).unwrap();
    assert!(output.contains("INFO [global] request accepted request=\"abc\""));
    assert!(output.contains("DEBUG [rustlog_renamed_consumer] request = abc"));
    assert!(output.contains("TRACE [scope] timer took "));
}
