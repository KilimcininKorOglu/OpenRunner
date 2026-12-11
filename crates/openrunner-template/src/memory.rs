//! The limits on the depth, the work and the size of one evaluation.

use crate::error::Failure;

/// The size charged for a value that holds no text.
pub(crate) const MIN_OBJECT_SIZE: i64 = 24;

/// The size charged for a text before its characters.
pub(crate) const STRING_OVERHEAD: i64 = 26;

/// The most an evaluation may use.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Limits {
    pub depth: u32,
    pub events: u32,
    pub bytes: i64,
}

impl Limits {
    /// The limits every public entry point uses.
    pub(crate) const DEFAULT: Limits = Limits {
        depth: 50,
        events: 1_000_000,
        bytes: 10 * 1024 * 1024,
    };
}

/// What an evaluation has used so far.
pub(crate) struct Memory {
    limits: Limits,
    depth: u32,
    events: u32,
    bytes: i64,
}

impl Memory {
    pub(crate) fn new(limits: Limits) -> Self {
        Self {
            limits,
            depth: 0,
            events: 0,
            bytes: 0,
        }
    }

    pub(crate) fn bytes(&self) -> i64 {
        self.bytes
    }

    pub(crate) fn max_bytes(&self) -> i64 {
        self.limits.bytes
    }

    /// Adds `bytes`; fails when the total passes the limit.
    pub(crate) fn add_bytes(&mut self, bytes: i64) -> Result<(), Failure> {
        self.bytes = self.bytes.saturating_add(bytes);
        if self.bytes > self.limits.bytes {
            return Err(Failure::Size);
        }
        Ok(())
    }

    /// Gives back `bytes`; fails when more is given back than was added.
    pub(crate) fn subtract_bytes(&mut self, bytes: i64) -> Result<(), Failure> {
        if bytes > self.bytes {
            return Err(Failure::State("more bytes given back than were added"));
        }
        self.bytes -= bytes;
        Ok(())
    }

    /// Counts one more nested value; fails at the depth limit.
    pub(crate) fn increment_depth(&mut self) -> Result<(), Failure> {
        if self.depth >= self.limits.depth {
            return Err(Failure::Depth);
        }
        self.depth += 1;
        Ok(())
    }

    pub(crate) fn decrement_depth(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    /// Counts one more step of work; fails at the event limit.
    pub(crate) fn increment_events(&mut self) -> Result<(), Failure> {
        if self.events >= self.limits.events {
            return Err(Failure::Events);
        }
        self.events += 1;
        Ok(())
    }
}

/// The size charged for a text on its own: the overhead and two bytes for
/// each UTF-16 unit.
pub(crate) fn text_bytes(text: &str) -> i64 {
    let units = i64::try_from(text.encode_utf16().count()).unwrap_or(i64::MAX);
    STRING_OVERHEAD.saturating_add(units.saturating_mul(2))
}
