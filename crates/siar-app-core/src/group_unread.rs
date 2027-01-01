//! Group unread badges that survive a restart.
//!
//! Direct chats recompute unread from stored history. Group (MLS) history is
//! not stored, so the count itself is what has to be saved.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use siar_domain::ConversationId;

#[derive(Debug, Default)]
pub struct GroupUnread {
    path: PathBuf,
    counts: BTreeMap<String, (ConversationId, u32)>,
}

impl GroupUnread {
    /// A missing or damaged file means "nothing unread".
    pub fn load(path: &Path) -> Self {
        let counts = std::fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| {
                let (id, n) = line.split_once('=')?;
                let id: ConversationId = id.parse().ok()?;
                Some((id.to_string(), (id, n.parse().ok()?)))
            })
            .collect();
        Self {
            path: path.to_path_buf(),
            counts,
        }
    }

    pub fn entries(&self) -> impl Iterator<Item = (ConversationId, u32)> + '_ {
        self.counts.values().copied()
    }

    /// Writes only when the number changes.
    pub fn set(&mut self, conversation: ConversationId, count: u32) -> std::io::Result<()> {
        let key = conversation.to_string();
        let old = self.counts.get(&key).map_or(0, |&(_, n)| n);
        if old == count {
            return Ok(());
        }
        if count == 0 {
            self.counts.remove(&key);
        } else {
            self.counts.insert(key, (conversation, count));
        }
        let text: String = self
            .counts
            .iter()
            .map(|(id, (_, n))| format!("{id}={n}\n"))
            .collect();
        let tmp = self.path.with_extension("tmp");
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, &self.path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_survive_a_reload_and_zero_removes_them() {
        let path = std::env::temp_dir().join(format!("siar-gu-{}.txt", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let (a, b) = (ConversationId::new(), ConversationId::new());
        let mut u = GroupUnread::load(&path);
        u.set(a, 3).unwrap();
        u.set(b, 1).unwrap();
        u.set(b, 0).unwrap();
        let again: Vec<_> = GroupUnread::load(&path).entries().collect();
        assert_eq!(again, [(a, 3)]);
        let _ = std::fs::remove_file(&path);
    }
}
