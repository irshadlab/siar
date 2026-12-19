//! Opaque, already-encrypted call records (`call_records` table): history entries, missed-call
//! events and the crash journal. This layer never sees a peer, a time or a duration; it stores
//! `sealed` strings keyed by `(call_id, kind)` and nothing else, so a copy of the database
//! reveals *that* calls happened (a random id each), not who, when or how long.

use std::sync::Arc;

use stoolap::Database;

use crate::StorageError;

/// Stable record kinds.
pub const KIND_HISTORY: &str = "history";
pub const KIND_MISSED: &str = "missed";
pub const KIND_JOURNAL: &str = "journal";

pub trait CallRecordRepository: Send + Sync {
    /// Insert or fully replace the record for `(call_id, kind)`.
    fn put(&self, call_id: &str, kind: &str, sealed: &str) -> Result<(), StorageError>;
    /// Every `(call_id, sealed)` of one kind. Order is unspecified: callers sort after decrypting.
    fn list(&self, kind: &str) -> Result<Vec<(String, String)>, StorageError>;
    fn delete(&self, call_id: &str, kind: &str) -> Result<(), StorageError>;
    /// Removes every record of a call, whatever its kind (the user deleting one call).
    fn delete_call(&self, call_id: &str) -> Result<(), StorageError>;
    /// Removes all records of one kind (the user clearing history).
    fn delete_kind(&self, kind: &str) -> Result<(), StorageError>;
}

pub struct StoolapCallRecordRepository {
    db: Arc<Database>,
}

impl StoolapCallRecordRepository {
    pub fn new(db: Arc<Database>) -> Self {
        Self { db }
    }
}

impl CallRecordRepository for StoolapCallRecordRepository {
    fn put(&self, call_id: &str, kind: &str, sealed: &str) -> Result<(), StorageError> {
        self.db
            .execute("DELETE FROM call_records WHERE call_id = $1 AND kind = $2", (call_id.to_owned(), kind.to_owned()))
            .map_err(StorageError::from_stoolap)?;
        self.db
            .execute(
                "INSERT INTO call_records (call_id, kind, sealed) VALUES ($1, $2, $3)",
                (call_id.to_owned(), kind.to_owned(), sealed.to_owned()),
            )
            .map_err(StorageError::from_stoolap)?;
        Ok(())
    }

    fn list(&self, kind: &str) -> Result<Vec<(String, String)>, StorageError> {
        let rows = self
            .db
            .query("SELECT call_id, sealed FROM call_records WHERE kind = $1", (kind.to_owned(),))
            .map_err(StorageError::from_stoolap)?;
        let mut out = Vec::new();
        for row in rows {
            let row = row.map_err(StorageError::from_stoolap)?;
            out.push((row.get(0).map_err(StorageError::from_stoolap)?, row.get(1).map_err(StorageError::from_stoolap)?));
        }
        Ok(out)
    }

    fn delete(&self, call_id: &str, kind: &str) -> Result<(), StorageError> {
        self.db
            .execute("DELETE FROM call_records WHERE call_id = $1 AND kind = $2", (call_id.to_owned(), kind.to_owned()))
            .map_err(StorageError::from_stoolap)?;
        Ok(())
    }

    fn delete_call(&self, call_id: &str) -> Result<(), StorageError> {
        self.db
            .execute("DELETE FROM call_records WHERE call_id = $1", (call_id.to_owned(),))
            .map_err(StorageError::from_stoolap)?;
        Ok(())
    }

    fn delete_kind(&self, kind: &str) -> Result<(), StorageError> {
        self.db
            .execute("DELETE FROM call_records WHERE kind = $1", (kind.to_owned(),))
            .map_err(StorageError::from_stoolap)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo() -> StoolapCallRecordRepository {
        StoolapCallRecordRepository::new(crate::open_in_memory().unwrap())
    }

    #[test]
    fn put_replaces_and_kinds_are_independent() {
        let r = repo();
        r.put("a", KIND_HISTORY, "v1").unwrap();
        r.put("a", KIND_HISTORY, "v2").unwrap();
        r.put("a", KIND_MISSED, "m").unwrap();
        r.put("b", KIND_HISTORY, "x").unwrap();
        let mut h = r.list(KIND_HISTORY).unwrap();
        h.sort();
        assert_eq!(h, vec![("a".into(), "v2".into()), ("b".into(), "x".into())]);
        assert_eq!(r.list(KIND_MISSED).unwrap(), vec![("a".into(), "m".into())]);
        assert!(r.list(KIND_JOURNAL).unwrap().is_empty());
    }

    #[test]
    fn delete_one_record_one_call_or_a_whole_kind() {
        let r = repo();
        for (id, k) in [("a", KIND_HISTORY), ("a", KIND_MISSED), ("b", KIND_HISTORY), ("c", KIND_JOURNAL)] {
            r.put(id, k, "s").unwrap();
        }
        r.delete("a", KIND_MISSED).unwrap();
        assert!(r.list(KIND_MISSED).unwrap().is_empty());
        r.delete_call("a").unwrap();
        assert_eq!(r.list(KIND_HISTORY).unwrap().len(), 1);
        r.delete_kind(KIND_HISTORY).unwrap();
        assert!(r.list(KIND_HISTORY).unwrap().is_empty());
        assert_eq!(r.list(KIND_JOURNAL).unwrap().len(), 1, "other kinds are untouched");
        r.delete("zzz", KIND_HISTORY).unwrap(); // unknown: no-op
    }

    #[test]
    fn records_survive_reopening_a_file_database() {
        let dir = std::env::temp_dir().join(format!("siar-callrec-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.db");
        let p = path.to_str().unwrap();
        {
            let r = StoolapCallRecordRepository::new(crate::open(p).unwrap());
            r.put("call-1", KIND_HISTORY, "sealed-bytes").unwrap();
        }
        let r = StoolapCallRecordRepository::new(crate::open(p).unwrap());
        assert_eq!(r.list(KIND_HISTORY).unwrap(), vec![("call-1".into(), "sealed-bytes".into())]);
        std::fs::remove_dir_all(dir).ok();
    }
}
