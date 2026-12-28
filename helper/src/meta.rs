//! State that Signal's message store does not keep: what has been read, what
//! still has to be told to other devices, and who has received our messages.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// How long delivery receipts are worth keeping.
const RECEIPT_DAYS: u64 = 60;
/// Reads that nobody could be told about are dropped after this long.
const PENDING_DAYS: u64 = 7;
const DAY_MS: u64 = 24 * 60 * 60 * 1000;

/// One message, named the way Signal names it: its author and its sent time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct MessageRef {
    pub author: Uuid,
    pub sent_at: u64,
}

/// A disappearing message whose timer is running.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Expiry {
    pub thread_id: String,
    pub row: u64,
    pub at: u64,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Receipts {
    #[serde(default)]
    pub delivered: BTreeSet<Uuid>,
    #[serde(default)]
    pub read: BTreeSet<Uuid>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Meta {
    /// thread_id -> sent time of the newest message that has been read
    pub last_read: HashMap<String, u64>,
    /// Unread messages older than their chat's read mark: they were sent
    /// before the newest read message but arrived after it.
    pub late: HashMap<String, BTreeSet<MessageRef>>,
    /// Reads that our other devices have not been told about yet.
    pub unsynced_reads: BTreeSet<MessageRef>,
    /// Reads whose author has not been sent a read receipt yet.
    pub unsent_receipts: BTreeSet<MessageRef>,
    /// Reads from another device that arrived before the message itself.
    pub early_reads: BTreeSet<MessageRef>,
    /// Sent time of our message -> who has it
    pub receipts: BTreeMap<u64, Receipts>,
    pub expiring: Vec<Expiry>,
    /// Whether the messages stored before this file existed have been scanned.
    pub scanned: bool,
    #[serde(skip)]
    path: PathBuf,
}

impl Meta {
    pub fn load(path: &Path) -> Self {
        let mut meta: Self = std::fs::read_to_string(path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        meta.path = path.to_path_buf();
        meta
    }

    /// Writes through a temporary file, so a crash cannot leave half a file.
    pub fn save(&self) {
        let Ok(text) = serde_json::to_string(self) else {
            return;
        };
        let tmp = self.path.with_extension("json.tmp");
        let written = std::fs::write(&tmp, text).and_then(|()| std::fs::rename(&tmp, &self.path));
        if let Err(err) = written {
            tracing::warn!(%err, "could not save state");
        }
    }

    pub fn read_until(&self, thread_id: &str) -> u64 {
        self.last_read.get(thread_id).copied().unwrap_or(0)
    }

    /// Moves a chat's read mark forward. Returns false when it was already there.
    pub fn advance(&mut self, thread_id: &str, sent_at: u64) -> bool {
        let mark = self.last_read.entry(thread_id.to_string()).or_insert(0);
        let moved = sent_at > *mark;
        *mark = (*mark).max(sent_at);
        moved
    }

    /// Notes a message that just arrived. Returns whether it is already read.
    pub fn arrived(&mut self, thread_id: &str, message: MessageRef) -> bool {
        if self.early_reads.remove(&message) {
            self.advance(thread_id, message.sent_at);
            return true;
        }
        if message.sent_at <= self.read_until(thread_id) {
            self.late
                .entry(thread_id.to_string())
                .or_default()
                .insert(message);
        }
        false
    }

    /// Notes one message read on another device. Returns whether that is news.
    pub fn read_elsewhere(&mut self, thread_id: &str, message: MessageRef) -> bool {
        let late = self
            .late
            .get_mut(thread_id)
            .is_some_and(|l| l.remove(&message));
        self.advance(thread_id, message.sent_at) || late
    }

    pub fn record_receipt(&mut self, from: Uuid, sent_at: u64, read: bool) {
        let entry = self.receipts.entry(sent_at).or_default();
        entry.delivered.insert(from);
        if read {
            entry.read.insert(from);
        }
    }

    pub fn status_of(&self, sent_at: u64) -> &'static str {
        match self.receipts.get(&sent_at) {
            Some(r) if !r.read.is_empty() => "read",
            Some(r) if !r.delivered.is_empty() => "delivered",
            _ => "sent",
        }
    }

    pub fn expire(&mut self, expiry: Expiry) {
        let known = |e: &Expiry| e.row == expiry.row && e.thread_id == expiry.thread_id;
        if !self.expiring.iter().any(known) {
            self.expiring.push(expiry);
        }
    }

    /// Removes and returns the disappearing messages whose time is up.
    pub fn take_expired(&mut self, now: u64) -> Vec<Expiry> {
        let (due, rest) = std::mem::take(&mut self.expiring)
            .into_iter()
            .partition(|e| e.at <= now);
        self.expiring = rest;
        due
    }

    pub fn prune(&mut self, now: u64) {
        let oldest_receipt = now.saturating_sub(RECEIPT_DAYS * DAY_MS);
        self.receipts = self.receipts.split_off(&oldest_receipt);
        let oldest_read = now.saturating_sub(PENDING_DAYS * DAY_MS);
        for refs in [
            &mut self.early_reads,
            &mut self.unsynced_reads,
            &mut self.unsent_receipts,
        ] {
            refs.retain(|r| r.sent_at >= oldest_read);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    #[test]
    fn read_mark_only_moves_forward() {
        let mut meta = Meta::default();
        assert!(meta.advance("a", 10));
        assert!(!meta.advance("a", 5));
        assert_eq!(meta.read_until("a"), 10);
    }

    #[test]
    fn a_message_that_arrives_late_is_still_unread() {
        let mut meta = Meta::default();
        meta.advance("a", 10);
        let late = MessageRef {
            author: user(1),
            sent_at: 9,
        };
        assert!(!meta.arrived("a", late));
        assert_eq!(meta.late["a"].len(), 1);
        assert!(meta.read_elsewhere("a", late));
        assert!(meta.late["a"].is_empty());
        assert!(!meta.read_elsewhere("a", late));
    }

    #[test]
    fn a_read_can_arrive_before_its_message() {
        let mut meta = Meta::default();
        let message = MessageRef {
            author: user(1),
            sent_at: 9,
        };
        meta.early_reads.insert(message);
        assert!(meta.arrived("a", message));
        assert_eq!(meta.read_until("a"), 9);
        assert!(meta.early_reads.is_empty());
    }

    #[test]
    fn receipts_move_a_message_from_sent_to_read() {
        let mut meta = Meta::default();
        assert_eq!(meta.status_of(7), "sent");
        meta.record_receipt(user(1), 7, false);
        assert_eq!(meta.status_of(7), "delivered");
        meta.record_receipt(user(1), 7, true);
        meta.record_receipt(user(2), 7, false);
        assert_eq!(meta.status_of(7), "read");
    }

    #[test]
    fn expired_messages_are_taken_once() {
        let mut meta = Meta::default();
        let first = Expiry {
            thread_id: "a".into(),
            row: 1,
            at: 100,
        };
        meta.expire(first.clone());
        meta.expire(Expiry {
            at: 500,
            ..first.clone()
        });
        meta.expire(Expiry {
            thread_id: "a".into(),
            row: 2,
            at: 900,
        });
        assert_eq!(meta.take_expired(100), vec![first]);
        assert!(meta.take_expired(100).is_empty());
        assert_eq!(meta.expiring.len(), 1);
    }

    #[test]
    fn reads_the_first_release_file() {
        let meta: Meta = serde_json::from_str(r#"{"last_read":{"contact:x":42}}"#).unwrap();
        assert_eq!(meta.read_until("contact:x"), 42);
        assert!(!meta.scanned);
    }
}
