//! Per-listener concurrent connection limits and inbound work budgets.
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::Instant;

#[derive(Default)]
struct Counts {
    active: usize,
    peers: HashMap<IpAddr, usize>,
}

#[derive(Clone, Default)]
pub(super) struct ListenerBudget(Arc<Mutex<Counts>>);

pub(super) struct Lease(ListenerBudget, IpAddr);

impl ListenerBudget {
    pub(super) fn acquire(&self, peer: IpAddr) -> Option<Lease> {
        let mut counts = self.0.lock().unwrap();
        if counts.active >= 256 || counts.peers.get(&peer).copied().unwrap_or(0) >= 32 {
            return None;
        }
        counts.active += 1;
        *counts.peers.entry(peer).or_default() += 1;
        Some(Lease(self.clone(), peer))
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let mut counts = self.0.0.lock().unwrap();
        counts.active -= 1;
        let count = counts.peers.get_mut(&self.1).unwrap();
        *count -= 1;
        if *count == 0 {
            counts.peers.remove(&self.1);
        }
    }
}

pub(super) struct Inbound {
    last: Instant,
    credit: f64,
    rate: f64,
}

impl Inbound {
    pub(super) fn new(game: bool) -> Self {
        let rate = if game { 600.0 } else { 24.0 };
        Self { last: Instant::now(), credit: rate * 2.0, rate }
    }

    pub(super) fn accept(&mut self, bytes: usize) -> bool {
        let now = Instant::now();
        let elapsed = now.duration_since(self.last).as_secs_f64();
        self.last = now;
        self.credit = (self.credit + elapsed * self.rate).min(self.rate * 2.0);
        self.credit -= 1.0 + bytes as f64 / 4096.0;
        self.credit >= 0.0
    }
}


