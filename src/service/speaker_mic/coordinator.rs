//! Arbitration between speakers: when two speakers hear the same wake
//! phrase, the one whose phrase was louder takes the turn.
//!
//! A speaker with a phrase in flight (speech started, transcript not yet
//! handled) is *pending*. A claim goes through at once when no other speaker
//! is pending; otherwise it waits (at most [`Coordinator::window`]) for the
//! other pending speakers to claim too or to finish without a match, then
//! the loudest claim wins. A claim for an assistant that was just won by
//! ANOTHER speaker (within the window) is the same utterance heard twice:
//! it loses. The winning speaker itself may claim again at once.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::oneshot;

/// How often a waiting contest re-checks whether everyone is in.
const POLL: Duration = Duration::from_millis(20);

struct Entrant {
    output_id: String,
    rms: f32,
    tx: oneshot::Sender<bool>,
}

enum Contest {
    /// Collecting claims until `deadline` or every speaker in `waiting_for`
    /// has claimed or gone quiet.
    Open {
        deadline: Instant,
        waiting_for: HashSet<String>,
        entrants: Vec<Entrant>,
    },
    /// Won by speaker `by` at `at`.
    Decided { at: Instant, by: String },
}

#[derive(Default)]
struct Inner {
    /// Phrases in flight per speaker.
    pending: HashMap<String, usize>,
    /// Per assistant id.
    contests: HashMap<String, Contest>,
}

pub(crate) struct Coordinator {
    window: Duration,
    inner: Mutex<Inner>,
}

impl Coordinator {
    pub(crate) fn new(window: Duration) -> Arc<Self> {
        Arc::new(Self {
            window,
            inner: Mutex::new(Inner::default()),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `output_id` started hearing a phrase.
    pub(crate) fn begin(&self, output_id: &str) {
        *self
            .lock()
            .pending
            .entry(output_id.to_string())
            .or_default() += 1;
    }

    /// `output_id` finished handling a phrase (claimed or not).
    pub(crate) fn end(&self, output_id: &str) {
        let mut inner = self.lock();
        if let Some(n) = inner.pending.get_mut(output_id) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                inner.pending.remove(output_id);
            }
        }
    }

    /// `output_id` heard `assistant_id`'s wake phrase at loudness `rms`.
    /// Resolves to whether it takes the turn.
    pub(crate) async fn claim(
        self: &Arc<Self>,
        assistant_id: &str,
        output_id: &str,
        rms: f32,
    ) -> bool {
        let rx = {
            let mut inner = self.lock();
            let now = Instant::now();
            let others: HashSet<String> = inner
                .pending
                .keys()
                .filter(|o| o.as_str() != output_id)
                .cloned()
                .collect();
            match inner.contests.get_mut(assistant_id) {
                Some(Contest::Open {
                    entrants,
                    waiting_for,
                    ..
                }) => {
                    let (tx, rx) = oneshot::channel();
                    waiting_for.remove(output_id);
                    entrants.push(Entrant {
                        output_id: output_id.to_string(),
                        rms,
                        tx,
                    });
                    rx
                }
                Some(Contest::Decided { at, by })
                    if *by != output_id && now.duration_since(*at) < self.window =>
                {
                    return false;
                }
                _ if others.is_empty() => {
                    inner.contests.insert(
                        assistant_id.to_string(),
                        Contest::Decided {
                            at: now,
                            by: output_id.to_string(),
                        },
                    );
                    return true;
                }
                _ => {
                    let (tx, rx) = oneshot::channel();
                    inner.contests.insert(
                        assistant_id.to_string(),
                        Contest::Open {
                            deadline: now + self.window,
                            waiting_for: others,
                            entrants: vec![Entrant {
                                output_id: output_id.to_string(),
                                rms,
                                tx,
                            }],
                        },
                    );
                    let me = self.clone();
                    let assistant = assistant_id.to_string();
                    tokio::spawn(async move { me.decide(assistant).await });
                    rx
                }
            }
        };
        rx.await.unwrap_or(false)
    }

    /// Wait for the open contest on `assistant_id` to fill, then pick the
    /// loudest entrant.
    async fn decide(self: Arc<Self>, assistant_id: String) {
        loop {
            tokio::time::sleep(POLL).await;
            let mut inner = self.lock();
            let Inner { pending, contests } = &mut *inner;
            let Some(Contest::Open {
                deadline,
                waiting_for,
                ..
            }) = contests.get_mut(&assistant_id)
            else {
                return;
            };
            // A speaker that went quiet without claiming is out.
            waiting_for.retain(|o| pending.contains_key(o));
            if !waiting_for.is_empty() && Instant::now() < *deadline {
                continue;
            }
            let Some(Contest::Open { entrants, .. }) = contests.remove(&assistant_id) else {
                return;
            };
            let winner = entrants
                .iter()
                .enumerate()
                .max_by(|a, b| a.1.rms.total_cmp(&b.1.rms))
                .map(|(i, _)| i);
            if let Some(w) = winner {
                contests.insert(
                    assistant_id.clone(),
                    Contest::Decided {
                        at: Instant::now(),
                        by: entrants[w].output_id.clone(),
                    },
                );
            }
            for (i, e) in entrants.into_iter().enumerate() {
                tracing::debug!(output = %e.output_id, rms = e.rms, won = Some(i) == winner, "speaker mic: arbitration");
                let _ = e.tx.send(Some(i) == winner);
            }
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn speaker_mic_coordinator_alone_wins_at_once_and_loudest_wins_contest() {
        let c = Coordinator::new(Duration::from_millis(500));
        // Nobody else pending: immediate win; a late echo of it loses.
        c.begin("a");
        assert!(c.claim("nova", "a", 100.0).await);
        c.end("a");
        assert!(!c.claim("nova", "b", 900.0).await);
        // The winner saying the wake phrase again is a new request.
        c.begin("a");
        assert!(c.claim("nova", "a", 100.0).await);
        c.end("a");

        // Two speakers mid-phrase: the louder wins, whoever claims first.
        let c = Coordinator::new(Duration::from_millis(500));
        c.begin("a");
        c.begin("b");
        let quiet = {
            let c = c.clone();
            tokio::spawn(async move { c.claim("nova", "a", 300.0).await })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        let loud = c.claim("nova", "b", 900.0).await;
        assert!(loud);
        assert!(!quiet.await.unwrap());

        // The other speaker finishes without a match: no waiting the window.
        let c = Coordinator::new(Duration::from_secs(5));
        c.begin("a");
        c.begin("b");
        let started = Instant::now();
        let claim = {
            let c = c.clone();
            tokio::spawn(async move { c.claim("nova", "a", 300.0).await })
        };
        tokio::time::sleep(Duration::from_millis(30)).await;
        c.end("b");
        assert!(claim.await.unwrap());
        assert!(started.elapsed() < Duration::from_secs(1));
    }
}
