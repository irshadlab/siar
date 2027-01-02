//! Search across chats: decrypt stored history a page at a time, match, and
//! keep nothing. Bounded in pages and hits so one query can't stall the core.

use std::sync::atomic::Ordering;
use std::sync::Arc;

use siar_domain::{ConversationId, MessageContent};
use siar_ui_state::{SearchHit, SearchState, TimelineWindow};

use crate::core::Core;

const MAX_HITS: usize = 50;
const MAX_PAGES_PER_CHAT: usize = 20;
const MIN_QUERY_CHARS: usize = 2;
const SNIPPET_CHARS: usize = 80;

/// A window of the message around the first match, or `None`.
fn snippet(text: &str, needle_lower: &str) -> Option<String> {
    let lower = text.to_lowercase();
    let at = lower[..lower.find(needle_lower)?].chars().count();
    let start = at.saturating_sub(SNIPPET_CHARS / 3);
    let mut out: String = text
        .chars()
        .skip(start)
        .take(SNIPPET_CHARS)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if start > 0 {
        out.insert(0, '…');
    }
    Some(out)
}

fn matches<'a>(
    conversation: ConversationId,
    entries: impl DoubleEndedIterator<Item = &'a TimelineWindow>,
    needle: &str,
    hits: &mut Vec<SearchHit>,
) {
    for e in entries.rev() {
        if hits.len() >= MAX_HITS {
            return;
        }
        let MessageContent::Text(t) = &e.content else {
            continue;
        };
        if let Some(snippet) = snippet(t.as_str(), needle) {
            hits.push(SearchHit {
                conversation,
                message_id: e.message_id,
                snippet,
                from_me: e.from_me,
            });
        }
    }
}

impl Core {
    /// Starts a search, superseding any still running.
    pub(crate) fn search(self: &Arc<Self>, query: String) {
        let mine = self.search_generation.fetch_add(1, Ordering::SeqCst) + 1;
        let needle = query.trim().to_lowercase();
        if needle.chars().count() < MIN_QUERY_CHARS {
            self.hub.update(|s| s.search = SearchState::default());
            return;
        }
        self.hub.update(|s| {
            s.search = SearchState {
                query: query.clone(),
                searching: true,
                ..Default::default()
            };
        });
        let core = self.clone();
        tokio::spawn(async move {
            let stale = || core.search_generation.load(Ordering::SeqCst) != mine;
            let mut hits = Vec::new();
            let mut partial = false;
            let (direct, groups) = core.hub.read(|s| {
                let direct: Vec<_> = s.sendable.iter().copied().collect();
                let groups: Vec<_> = s
                    .groups
                    .ordered()
                    .iter()
                    .map(|g| g.conversation_id)
                    .collect();
                (direct, groups)
            });
            // Group history isn't stored: search what this session holds.
            core.hub.read(|s| {
                for id in &groups {
                    if let Some(t) = s.timelines.get(id) {
                        let loaded: Vec<_> = t.visible().collect();
                        matches(*id, loaded.into_iter(), &needle, &mut hits);
                    }
                }
            });
            for conversation in direct {
                if groups.contains(&conversation) {
                    continue;
                }
                let mut before = None;
                for page_number in 0.. {
                    if stale() {
                        return;
                    }
                    if hits.len() >= MAX_HITS || page_number == MAX_PAGES_PER_CHAT {
                        partial = true;
                        break;
                    }
                    let Some(page) = core.load_history(conversation, before).await else {
                        break;
                    };
                    matches(conversation, page.entries.iter(), &needle, &mut hits);
                    if page.exhausted || page.next_before.is_none() {
                        break;
                    }
                    before = page.next_before;
                }
            }
            if !stale() {
                core.hub.update(|s| {
                    s.search = SearchState {
                        query,
                        hits,
                        searching: false,
                        partial,
                    };
                });
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snippets_match_any_case_and_survive_multibyte_text() {
        assert_eq!(
            snippet("Meet at NOON\ntoday", "noon").as_deref(),
            Some("Meet at NOON today")
        );
        assert!(snippet("nothing here", "noon").is_none());
        let long = format!("{}İstanbul", "é".repeat(100));
        let s = snippet(&long, "stanbul").unwrap();
        assert!(s.starts_with('…') && s.ends_with("stanbul"));
    }
}
