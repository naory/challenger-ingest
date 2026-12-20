//! The fetch loop: take every validated ledger in order and append it to the log.

use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use ingest_log::{GapRecord, LogWriter, Record};
use log::{debug, info, warn};

use crate::node::{Node, NodeError};

/// Retry policy.
#[derive(Debug, Clone)]
pub struct Policy {
    /// Wait between tip polls when caught up.
    pub poll: Duration,
    /// Attempts for a ledger that the node reports as `lgrNotFound` before writing a gap.
    pub not_found_attempts: u32,
    /// Retry `lgrNotFound` only within this many ledgers of the tip, where validations may
    /// still be arriving. Further back, the node will not get the ledger (it was down or the
    /// ledger left its window), so the gap is written at once. Without this, catching up after
    /// an outage costs a few seconds of retries per ledger and the fetcher never gets back to
    /// the tip.
    pub retry_window: u32,
    /// Attempts for any other RPC error (usually `txSetUnavailable`) before writing a gap.
    /// `tooBusy`, `noNetwork` and `noCurrent` do not count: they are retried until they clear.
    pub rpc_attempts: u32,
    /// First retry delay; doubles each attempt up to `max_backoff`.
    pub backoff: Duration,
    /// Longest retry delay, also used while the node is unreachable.
    pub max_backoff: Duration,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            poll: Duration::from_secs(1),
            not_found_attempts: 3,
            retry_window: 8,
            rpc_attempts: 5,
            backoff: Duration::from_secs(1),
            max_backoff: Duration::from_secs(10),
        }
    }
}

/// What the last [`Fetcher::step`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Wrote a ledger.
    Ledger(u32),
    /// Wrote a gap.
    Gap(u32),
    /// Caught up with the tip, or the node is not ready yet.
    Idle,
    /// A sleep reported a stop request; nothing was written for the ledger in flight.
    Stopped,
}

/// Timing of the last ledger written, for metrics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fetched {
    /// Ledger sequence.
    pub seq: u32,
    /// `true` if a gap was written instead of the ledger.
    pub gap: bool,
    /// Transactions in the ledger (0 for a gap).
    pub txs: usize,
    /// Ledger close time, Ripple epoch seconds (`None` for a gap).
    pub close_time: Option<u32>,
    /// Time spent getting and writing it, including retries.
    pub elapsed: Duration,
    /// Validated tip known when it was written.
    pub tip: u32,
}

/// Follows the node from `next` onwards.
pub struct Fetcher<N, S> {
    node: N,
    log: LogWriter,
    policy: Policy,
    sleep: S,
    next: Option<u32>,
    tip: u32,
    last: Option<Fetched>,
}

impl<N: Node, S: FnMut(Duration) -> bool> Fetcher<N, S> {
    /// Resumes after the last ledger in `log`. On an empty log it starts at `start`, or at the
    /// node's validated tip when `start` is `None`.
    pub fn new(node: N, log: LogWriter, start: Option<u32>, policy: Policy, sleep: S) -> Self {
        let next = log.last_seq().map(|s| s + 1).or(start);
        Self {
            node,
            log,
            policy,
            sleep,
            next,
            tip: 0,
            last: None,
        }
    }

    /// Timing of the last ledger or gap written.
    pub fn last_fetched(&self) -> Option<&Fetched> {
        self.last.as_ref()
    }

    /// Next ledger to fetch, once known.
    pub fn next_seq(&self) -> Option<u32> {
        self.next
    }

    /// Fetches at most one ledger. Every sleep goes through the injected closure; when it
    /// returns `false` (stop requested) this returns [`Step::Stopped`] at once and writes
    /// nothing for the ledger in flight.
    pub fn step(&mut self) -> Result<Step> {
        let Some(next) = self.next.filter(|&n| n <= self.tip) else {
            match self.node.validated_tip() {
                Ok(tip) => {
                    self.tip = self.tip.max(tip);
                    if self.next.is_none() {
                        info!("empty log: starting at the validated tip {tip}");
                        self.next = Some(tip);
                    }
                }
                // The node briefly has no validated header every so often; that is routine.
                Err(NodeError::Rpc { code, message }) if code == "lgrNotFound" => {
                    debug!("waiting for the node: {code}: {message}")
                }
                Err(e) => warn!("waiting for the node: {e}"),
            }
            if self.next.is_some_and(|n| n <= self.tip) {
                return self.step();
            }
            if !(self.sleep)(self.policy.poll) {
                return Ok(Step::Stopped);
            }
            return Ok(Step::Idle);
        };

        let started = Instant::now();
        let Some(record) = self.fetch_one(next)? else {
            return Ok(Step::Stopped);
        };
        self.log
            .append(&record)
            .with_context(|| format!("appending ledger {next}"))?;
        self.next = Some(next + 1);
        self.last = Some(Fetched {
            seq: next,
            gap: matches!(record, Record::Gap(_)),
            txs: match &record {
                Record::Ledger(l) => l.txs.len(),
                Record::Gap(_) => 0,
            },
            close_time: match &record {
                Record::Ledger(l) => Some(l.close_time),
                Record::Gap(_) => None,
            },
            elapsed: started.elapsed(),
            tip: self.tip,
        });
        Ok(match record {
            Record::Ledger(_) => Step::Ledger(next),
            Record::Gap(g) => {
                warn!("gap at {next}: {}", g.reason);
                Step::Gap(next)
            }
        })
    }

    /// Gets ledger `seq`, retrying as the policy allows. Never gives up while the node is down,
    /// busy or out of sync:
    /// ledgers it misses while down come back as `lgrNotFound` and become gaps then. A bad reply
    /// is an error, not a gap: it means a node bug or the wrong node version. Returns `None` when
    /// a backoff sleep reports a stop; a stop never produces a gap.
    fn fetch_one(&mut self, seq: u32) -> Result<Option<Record>> {
        let mut not_found = 0;
        let mut rpc_errors = 0;
        let mut delay = self.policy.backoff;
        loop {
            let err = match self.node.tx_set(seq) {
                Ok(ledger) => return Ok(Some(Record::Ledger(ledger))),
                Err(e) => e,
            };
            let give_up = match &err {
                NodeError::Rpc { code, .. } if code == "lgrNotFound" => {
                    not_found += 1;
                    not_found >= self.policy.not_found_attempts
                        || self.tip.saturating_sub(seq) > self.policy.retry_window
                }
                // The node cannot answer right now (too many `tx_set` walks in flight, or not
                // in sync with the network). Like an outage, that says nothing about the ledger.
                NodeError::Rpc { code, .. } if is_node_busy(code) => false,
                NodeError::Rpc { .. } => {
                    rpc_errors += 1;
                    rpc_errors >= self.policy.rpc_attempts
                }
                NodeError::Transport(_) => false,
                NodeError::BadReply(_) => anyhow::bail!("ledger {seq}: {err}"),
            };
            if give_up {
                return Ok(Some(Record::Gap(GapRecord {
                    seq,
                    reason: err.to_string(),
                })));
            }
            warn!("ledger {seq}: {err}; retrying in {delay:?}");
            if !(self.sleep)(delay) {
                return Ok(None);
            }
            delay = (delay * 2).min(self.policy.max_backoff);
        }
    }
}

/// RPC error codes that mean "ask again later", whatever the ledger.
fn is_node_busy(code: &str) -> bool {
    matches!(code, "tooBusy" | "noNetwork" | "noCurrent")
}

#[cfg(test)]
mod tests {
    use super::*;
    use ingest_log::{LedgerRecord, LogReader, Position};
    use std::collections::{HashMap, VecDeque};

    #[derive(Default)]
    struct FakeNode {
        tips: VecDeque<Result<u32, NodeError>>,
        /// Scripted replies per ledger; a ledger with none left returns a good record.
        replies: HashMap<u32, VecDeque<Result<(), NodeError>>>,
        calls: Vec<u32>,
    }

    fn rpc(code: &str) -> NodeError {
        NodeError::Rpc {
            code: code.into(),
            message: "m".into(),
        }
    }

    impl Node for FakeNode {
        fn validated_tip(&mut self) -> Result<u32, NodeError> {
            self.tips
                .pop_front()
                .unwrap_or(Err(NodeError::Transport("no tips left".into())))
        }

        fn tx_set(&mut self, seq: u32) -> Result<LedgerRecord, NodeError> {
            self.calls.push(seq);
            if let Some(Err(e)) = self.replies.get_mut(&seq).and_then(VecDeque::pop_front) {
                return Err(e);
            }
            Ok(LedgerRecord {
                seq,
                hash: "AA".into(),
                tx_root: "BB".into(),
                close_time: 1,
                txs: vec![],
            })
        }
    }

    fn fetcher(
        dir: &std::path::Path,
        node: FakeNode,
        start: Option<u32>,
    ) -> Fetcher<FakeNode, impl FnMut(Duration) -> bool> {
        let log = LogWriter::open(dir).unwrap();
        Fetcher::new(node, log, start, Policy::default(), |_| true)
    }

    fn logged(dir: &std::path::Path) -> Vec<(u32, bool)> {
        let mut r = LogReader::new(dir, Position::default());
        let mut out = Vec::new();
        while let Some((rec, _)) = r.next_record().unwrap() {
            out.push((rec.seq(), matches!(rec, Record::Gap(_))));
        }
        out
    }

    #[test]
    fn starts_at_the_tip_and_follows_every_ledger() {
        let dir = tempfile::tempdir().unwrap();
        let node = FakeNode {
            tips: [Ok(100), Ok(100), Ok(103)].into(),
            ..Default::default()
        };
        let mut f = fetcher(dir.path(), node, None);
        assert_eq!(f.step().unwrap(), Step::Ledger(100));
        assert_eq!(f.step().unwrap(), Step::Idle);
        for seq in 101..=103 {
            assert_eq!(f.step().unwrap(), Step::Ledger(seq));
        }
        assert_eq!(
            logged(dir.path()),
            vec![(100, false), (101, false), (102, false), (103, false)]
        );
    }

    #[test]
    fn resumes_after_the_last_logged_ledger() {
        let dir = tempfile::tempdir().unwrap();
        let mut f = fetcher(
            dir.path(),
            FakeNode {
                tips: [Ok(50)].into(),
                ..Default::default()
            },
            Some(48),
        );
        while f.step().unwrap() != Step::Idle {}
        drop(f);
        let f = fetcher(dir.path(), FakeNode::default(), Some(1));
        assert_eq!(f.next_seq(), Some(51));
    }

    #[test]
    fn retries_then_writes_a_gap() {
        let dir = tempfile::tempdir().unwrap();
        let mut replies = HashMap::new();
        // 11 recovers after one txSetUnavailable; 12 is never found.
        replies.insert(11, [Err(rpc("txSetUnavailable"))].into());
        replies.insert(12, (0..3).map(|_| Err(rpc("lgrNotFound"))).collect());
        let mut f = fetcher(
            dir.path(),
            FakeNode {
                tips: [Ok(13)].into(),
                replies,
                ..Default::default()
            },
            Some(11),
        );
        assert_eq!(f.step().unwrap(), Step::Ledger(11));
        assert_eq!(f.step().unwrap(), Step::Gap(12));
        assert_eq!(f.step().unwrap(), Step::Ledger(13));
        assert_eq!(f.node.calls, vec![11, 11, 12, 12, 12, 13]);
        assert_eq!(
            logged(dir.path()),
            vec![(11, false), (12, true), (13, false)]
        );
    }

    #[test]
    fn catches_up_after_an_outage_without_retrying_old_ledgers() {
        // Back from an outage 100 ledgers behind: ledgers 1..=90 are gone, the last 10 are
        // still in the node's window.
        let dir = tempfile::tempdir().unwrap();
        let replies = (1..=90)
            .map(|seq| (seq, [Err(rpc("lgrNotFound"))].into()))
            .collect();
        let mut f = fetcher(
            dir.path(),
            FakeNode {
                tips: [Ok(100)].into(),
                replies,
                ..Default::default()
            },
            Some(1),
        );
        while f.step().unwrap() != Step::Idle {}
        // One call per ledger: no retries for ledgers far behind the tip.
        assert_eq!(f.node.calls, (1..=100).collect::<Vec<_>>());
        let log = logged(dir.path());
        assert_eq!(log.iter().filter(|(_, gap)| *gap).count(), 90);
        assert_eq!(log.last(), Some(&(100, false)));
    }

    #[test]
    fn stops_on_a_bad_reply_instead_of_writing_a_gap() {
        let dir = tempfile::tempdir().unwrap();
        let mut replies = HashMap::new();
        replies.insert(
            3,
            [Err(NodeError::BadReply("tx_count 2 but 1".into()))].into(),
        );
        let mut f = fetcher(
            dir.path(),
            FakeNode {
                tips: [Ok(3)].into(),
                replies,
                ..Default::default()
            },
            Some(3),
        );
        assert!(f.step().is_err());
        assert_eq!(f.next_seq(), Some(3));
        assert!(logged(dir.path()).is_empty());
    }

    #[test]
    fn waits_out_a_node_outage_without_writing_gaps() {
        let dir = tempfile::tempdir().unwrap();
        let mut replies = HashMap::new();
        replies.insert(
            5,
            (0..20)
                .map(|_| Err(NodeError::Transport("refused".into())))
                .collect(),
        );
        let mut f = fetcher(
            dir.path(),
            FakeNode {
                tips: [Err(NodeError::Transport("refused".into())), Ok(5)].into(),
                replies,
                ..Default::default()
            },
            Some(5),
        );
        assert_eq!(f.step().unwrap(), Step::Idle);
        assert_eq!(f.step().unwrap(), Step::Ledger(5));
        assert_eq!(f.node.calls.len(), 21);
    }

    #[test]
    fn a_busy_or_unsynced_node_is_waited_out_not_logged_as_a_gap() {
        // These codes say the node cannot answer right now, not that the ledger is gone.
        for code in ["tooBusy", "noNetwork", "noCurrent"] {
            let dir = tempfile::tempdir().unwrap();
            let mut replies = HashMap::new();
            replies.insert(5, (0..20).map(|_| Err(rpc(code))).collect());
            let mut f = fetcher(
                dir.path(),
                FakeNode {
                    tips: [Ok(5)].into(),
                    replies,
                    ..Default::default()
                },
                Some(5),
            );
            assert_eq!(f.step().unwrap(), Step::Ledger(5), "{code}");
            assert_eq!(f.node.calls.len(), 21, "{code}");
            assert_eq!(logged(dir.path()), vec![(5, false)], "{code}");
        }
    }

    #[test]
    fn stop_during_retry_writes_no_gap() {
        let dir = tempfile::tempdir().unwrap();
        let mut replies = HashMap::new();
        replies.insert(11, (0..10).map(|_| Err(rpc("txSetUnavailable"))).collect());
        let node = FakeNode {
            tips: [Ok(12)].into(),
            replies,
            ..Default::default()
        };
        let log = LogWriter::open(dir.path()).unwrap();
        let mut f = Fetcher::new(node, log, Some(11), Policy::default(), |_| false);
        assert_eq!(f.step().unwrap(), Step::Stopped);
        assert_eq!(f.next_seq(), Some(11));
        assert!(f.last_fetched().is_none());
        drop(f);
        assert!(logged(dir.path()).is_empty());
    }

    #[test]
    fn stop_during_poll_returns_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let node = FakeNode {
            tips: [Ok(5)].into(),
            ..Default::default()
        };
        let log = LogWriter::open(dir.path()).unwrap();
        let mut f = Fetcher::new(node, log, Some(6), Policy::default(), |_| false);
        assert_eq!(f.step().unwrap(), Step::Stopped);
    }
}
