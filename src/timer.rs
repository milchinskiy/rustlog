use crate::{Field, Logger, Metadata, Record};
use std::{borrow::Cow, time::Instant};

/// A lexical timer that emits the label and integer `elapsed_ns` field on drop.
/// [`crate::TextFormatter`] also renders the same duration in human-readable units.
#[derive(Debug)]
#[must_use = "keep the timer alive for the scope you want to measure"]
pub struct TimerGuard<'a> {
    logger: &'a Logger,
    metadata: Metadata<'a>,
    label: Cow<'a, str>,
    start: Instant,
}

impl Logger {
    /// Starts timing if the current filters enable the metadata. The label is
    /// evaluated only when starting. Drop rechecks current filters.
    pub fn timer<'a, S: Into<Cow<'a, str>>>(
        &'a self,
        metadata: Metadata<'a>,
        label: impl FnOnce() -> S,
    ) -> Option<TimerGuard<'a>> {
        if !self.enabled(metadata.level(), metadata.target()) {
            return None;
        }
        let label = label().into();
        Some(TimerGuard {
            logger: self,
            metadata,
            label,
            start: Instant::now(),
        })
    }
}

impl Drop for TimerGuard<'_> {
    fn drop(&mut self) {
        if let Some(admission) = self.logger.__prepare(self.metadata) {
            let elapsed = self.start.elapsed();
            let _ = admission.emit(
                &Record::new(
                    self.metadata,
                    format_args!("{}", self.label),
                    &[Field::new("elapsed_ns", elapsed.as_nanos())],
                )
                .with_elapsed(elapsed),
            );
        }
    }
}
