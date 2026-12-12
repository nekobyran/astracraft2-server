//! FIFO outbox between the session lock and one connection writer.
//!
//! Shape: `Mutex<VecDeque<ClearFrame>>` plus a `Condvar`. The identity layer
//! holds one `Arc<Outbox>` per live connection and enqueues inside the same
//! critical section that assigns saved-protocol sequence numbers; the writer
//! owns the socket and the RC4 states and only calls [`Outbox::pop`] outside
//! that lock. A reconnecting session closes its old `Arc<Outbox>` and then
//! replaces it; the identity layer compares arcs with `Arc::ptr_eq` so an old
//! writer never closes the new queue. This module therefore has no session id,
//! no hashing and no thread of its own.
//!
//! Close semantics (chosen once, not negotiated at runtime): [`Outbox::close`]
//! rejects further enqueues, wakes the writer, and lets it drain what is
//! already queued before [`Outbox::pop`] returns `None`. That fits the auth222
//! path, whose last frames must reach the socket before it closes.
//!
//! Dropping the session's `Arc` does not end a writer: the writer holds its own
//! `Arc` and is normally blocked inside [`Outbox::pop`]. A reconnect therefore
//! has to call [`Outbox::close`] on the old outbox explicitly, and only then
//! replace or unbind it. A writer that exits late still holds the outbox it was
//! created with; the identity layer uses `Arc::ptr_eq` so that such a reader
//! only ever closes its own outbox and never the replacement.
//!
//! Reference: Rust standard library documentation for `std::sync::Mutex`,
//! `std::sync::Condvar` and `std::collections::VecDeque`. No third-party code is
//! copied.

use crate::wire::ClearFrame;
use std::collections::VecDeque;
use std::sync::{Condvar, Mutex};

/// Frames waiting for one connection writer, in the order they were enqueued.
pub struct Outbox {
    state: Mutex<OutboxState>,
    ready: Condvar,
}

struct OutboxState {
    frames: VecDeque<ClearFrame>,
    bytes: usize,
    closed: bool,
}

impl OutboxState {
    fn admit(&mut self, count: usize, bytes: usize) -> bool {
        if self.closed {
            return false;
        }
        if self.frames.len() + count > 4096 || self.bytes + bytes > 4 * 1024 * 1024 {
            // Never drop an individual sequenced frame and continue a corrupt stream.
            self.closed = true;
            self.frames.clear();
            self.bytes = 0;
            return false;
        }
        self.bytes += bytes;
        true
    }

    fn take(&mut self) -> Option<ClearFrame> {
        let frame = self.frames.pop_front()?;
        self.bytes -= frame.body.len();
        Some(frame)
    }
}

impl Outbox {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(OutboxState {
                frames: VecDeque::new(),
                bytes: 0,
                closed: false,
            }),
            ready: Condvar::new(),
        }
    }

    /// Append one frame. Returns `false` when the queue is already closed, in
    /// which case nothing is enqueued.
    pub fn push(&self, frame: ClearFrame) -> bool {
        let mut state = self.state.lock().unwrap();
        if !state.admit(1, frame.body.len()) {
            self.ready.notify_one();
            return false;
        }
        state.frames.push_back(frame);
        drop(state);
        self.ready.notify_one();
        true
    }

    /// Append a batch in order. The batch is all-or-nothing: a closed queue
    /// keeps none of it and returns `false`.
    pub fn extend(&self, frames: Vec<ClearFrame>) -> bool {
        let bytes = frames.iter().map(|frame| frame.body.len()).sum();
        let mut state = self.state.lock().unwrap();
        if !state.admit(frames.len(), bytes) {
            self.ready.notify_one();
            return false;
        }
        let queued = !frames.is_empty();
        state.frames.extend(frames);
        drop(state);
        if queued {
            self.ready.notify_one();
        }
        true
    }

    /// Block until a frame is available. Returns `None` once the queue is
    /// closed and already drained.
    pub fn pop(&self) -> Option<ClearFrame> {
        let mut state = self.state.lock().unwrap();
        loop {
            if let Some(frame) = state.take() {
                return Some(frame);
            }
            if state.closed {
                return None;
            }
            state = self.ready.wait(state).unwrap();
        }
    }

    /// Drain only already available frames. Do not delay a lone input.
    pub(crate) fn batch(&self, target: &mut Vec<ClearFrame>) -> bool {
        target.clear();
        let mut state = self.state.lock().unwrap();
        while state.frames.is_empty() && !state.closed {
            state = self.ready.wait(state).unwrap();
        }
        let mut bytes = 0;
        while target.len() < 32 && bytes < 32768 {
            let Some(frame) = state.take() else { break };
            bytes += frame.body.len();
            target.push(frame);
        }
        !target.is_empty()
    }

    /// Stop accepting frames and wake the writer so it can drain and exit.
    pub fn close(&self) {
        let mut state = self.state.lock().unwrap();
        state.closed = true;
        drop(state);
        self.ready.notify_all();
    }
}

impl Default for Outbox {
    fn default() -> Self {
        Self::new()
    }
}


