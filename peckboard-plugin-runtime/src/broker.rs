//! Per-plugin caps on brokered HTTP: requests in flight and bytes buffered.
//! Excess is refused, never queued.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Default cap on requests in flight per plugin.
pub const MAX_IN_FLIGHT: usize = 8;
/// Default cap on response bytes buffered per plugin.
pub const MAX_BUFFERED_BYTES: usize = 32 * 1024 * 1024;

/// Why the broker refused.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum BrokerError {
    /// Too many requests in flight.
    #[error("too many HTTP requests in flight (limit {0})")]
    TooManyInFlight(usize),
    /// The buffered-bytes budget is used up.
    #[error("HTTP response buffer budget exceeded (limit {0} bytes)")]
    BufferFull(usize),
}

/// Counters shared by all calls of one plugin.
#[derive(Debug)]
pub struct HttpBroker {
    in_flight: AtomicUsize,
    buffered: AtomicUsize,
    max_in_flight: usize,
    max_buffered: usize,
}

impl HttpBroker {
    /// A broker with the given caps.
    pub fn new(max_in_flight: usize, max_buffered: usize) -> Arc<Self> {
        Arc::new(HttpBroker {
            in_flight: AtomicUsize::new(0),
            buffered: AtomicUsize::new(0),
            max_in_flight,
            max_buffered,
        })
    }

    /// Start a request, or refuse when `max_in_flight` are running.
    pub fn begin(self: &Arc<Self>) -> Result<HttpPermit, BrokerError> {
        self.in_flight
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < self.max_in_flight).then_some(n + 1)
            })
            .map_err(|_| BrokerError::TooManyInFlight(self.max_in_flight))?;
        Ok(HttpPermit {
            broker: self.clone(),
            reserved: AtomicUsize::new(0),
        })
    }

    /// Requests in flight now.
    pub fn in_flight(&self) -> usize {
        self.in_flight.load(Ordering::Acquire)
    }

    /// Bytes buffered now.
    pub fn buffered(&self) -> usize {
        self.buffered.load(Ordering::Acquire)
    }
}

/// One request's share of the broker; released on drop.
#[derive(Debug)]
pub struct HttpPermit {
    broker: Arc<HttpBroker>,
    reserved: AtomicUsize,
}

impl HttpPermit {
    /// Reserve `bytes` more buffer for this request's response.
    pub fn reserve(&self, bytes: usize) -> Result<(), BrokerError> {
        let max = self.broker.max_buffered;
        self.broker
            .buffered
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                n.checked_add(bytes).filter(|t| *t <= max)
            })
            .map_err(|_| BrokerError::BufferFull(max))?;
        self.reserved.fetch_add(bytes, Ordering::AcqRel);
        Ok(())
    }

    /// Make sure at least `total` bytes are reserved for this request.
    pub fn ensure(&self, total: usize) -> Result<(), BrokerError> {
        let have = self.reserved.load(Ordering::Acquire);
        if total > have {
            self.reserve(total - have)
        } else {
            Ok(())
        }
    }

    /// Bytes reserved by this request.
    pub fn reserved(&self) -> usize {
        self.reserved.load(Ordering::Acquire)
    }
}

impl Drop for HttpPermit {
    fn drop(&mut self) {
        let r = self.reserved.load(Ordering::Acquire);
        self.broker.buffered.fetch_sub(r, Ordering::AcqRel);
        self.broker.in_flight.fetch_sub(1, Ordering::AcqRel);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn in_flight_cap_refuses_excess() {
        let b = HttpBroker::new(MAX_IN_FLIGHT, MAX_BUFFERED_BYTES);
        let permits: Vec<_> = (0..MAX_IN_FLIGHT).map(|_| b.begin().unwrap()).collect();
        assert_eq!(b.begin().unwrap_err(), BrokerError::TooManyInFlight(8));
        drop(permits);
        assert_eq!(b.in_flight(), 0);
        assert!(b.begin().is_ok());
    }

    #[test]
    fn buffer_cap_refuses_excess_and_releases() {
        let b = HttpBroker::new(MAX_IN_FLIGHT, MAX_BUFFERED_BYTES);
        let p1 = b.begin().unwrap();
        p1.reserve(30 * 1024 * 1024).unwrap();
        let p2 = b.begin().unwrap();
        assert_eq!(
            p2.reserve(3 * 1024 * 1024).unwrap_err(),
            BrokerError::BufferFull(MAX_BUFFERED_BYTES)
        );
        p2.reserve(2 * 1024 * 1024).unwrap();
        p2.ensure(1024).unwrap();
        assert_eq!(p2.reserved(), 2 * 1024 * 1024);
        drop(p1);
        p2.ensure(20 * 1024 * 1024).unwrap();
        drop(p2);
        assert_eq!(b.buffered(), 0);
    }
}
