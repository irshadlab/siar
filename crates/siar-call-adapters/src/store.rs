//! Encrypted call history over `siar-storage` (§92–98).

use std::sync::Arc;

use siar_call_core::{CallHistoryEntry, JournalEntry, MissedCallEvent};
use siar_call_protocol::CallId;
use siar_call_security::{HistoryVault, VaultError};
use siar_storage::{CallRecordRepository, StorageError, KIND_HISTORY, KIND_JOURNAL, KIND_MISSED};

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("storage: {0}")]
    Storage(#[from] StorageError),
}

pub struct CallStore {
    repo: Arc<dyn CallRecordRepository>,
    vault: HistoryVault,
}

fn id_text(id: CallId) -> String {
    id.as_bytes().iter().map(|b| format!("{b:02x}")).collect()
}

fn to_hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn from_hex(s: &str) -> Option<Vec<u8>> {
    s.len().is_multiple_of(2).then_some(())?;
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

impl CallStore {
    pub fn new(repo: Arc<dyn CallRecordRepository>, vault: HistoryVault) -> Self {
        Self { repo, vault }
    }

    pub fn record_history(&self, e: &CallHistoryEntry) -> Result<(), StoreError> {
        Ok(self.repo.put(&id_text(e.call_id), KIND_HISTORY, &to_hex(&self.vault.seal_entry(e)))?)
    }

    pub fn record_missed(&self, m: &MissedCallEvent) -> Result<(), StoreError> {
        Ok(self.repo.put(&id_text(m.call_id), KIND_MISSED, &to_hex(&self.vault.seal_missed(m)))?)
    }

    pub fn journal_upsert(&self, j: &JournalEntry) -> Result<(), StoreError> {
        Ok(self.repo.put(&id_text(j.call_id), KIND_JOURNAL, &to_hex(&self.vault.seal_journal(j)))?)
    }

    pub fn journal_remove(&self, id: CallId) -> Result<(), StoreError> {
        Ok(self.repo.delete(&id_text(id), KIND_JOURNAL)?)
    }

    /// Newest first. A record that fails authentication or decoding (corruption, another device's
    /// key) is skipped and counted, never fatal: one bad row must not hide the rest of the history.
    pub fn history(&self) -> Result<(Vec<CallHistoryEntry>, usize), StoreError> {
        let mut bad = 0;
        let mut out: Vec<CallHistoryEntry> = self
            .repo
            .list(KIND_HISTORY)?
            .into_iter()
            .filter_map(|(_, s)| match from_hex(&s).map(|b| self.vault.open_entry(&b)) {
                Some(Ok(e)) => Some(e),
                _ => {
                    bad += 1;
                    None
                }
            })
            .collect();
        out.sort_by_key(|e| std::cmp::Reverse(e.ended_at.0));
        Ok((out, bad))
    }

    pub fn missed(&self) -> Result<Vec<MissedCallEvent>, StoreError> {
        let mut out: Vec<MissedCallEvent> = self
            .repo
            .list(KIND_MISSED)?
            .into_iter()
            .filter_map(|(_, s)| from_hex(&s).and_then(|b| self.vault.open_missed(&b).ok()))
            .collect();
        out.sort_by_key(|m| std::cmp::Reverse(m.timestamp.0));
        Ok(out)
    }

    /// Calls that were in progress when the process died (§97–98).
    pub fn journal(&self) -> Result<Vec<JournalEntry>, StoreError> {
        Ok(self.repo.list(KIND_JOURNAL)?.into_iter().filter_map(|(_, s)| from_hex(&s).and_then(|b| self.vault.open_journal(&b).ok())).collect())
    }

    /// The user deletes one call from history (§93).
    pub fn delete_call(&self, id: CallId) -> Result<(), StoreError> {
        Ok(self.repo.delete_call(&id_text(id))?)
    }

    pub fn clear_history(&self) -> Result<(), StoreError> {
        self.repo.delete_kind(KIND_HISTORY)?;
        Ok(self.repo.delete_kind(KIND_MISSED)?)
    }
}

#[allow(dead_code)]
fn _vault_err(_: VaultError) {}
