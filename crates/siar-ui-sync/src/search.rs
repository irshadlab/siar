//! Search results on the wire.

use serde::{Deserialize, Serialize};
use siar_domain::{ConversationId, MessageId};
use siar_ui_state::{SearchHit, SearchState};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchDto {
    pub query: String,
    pub hits: Vec<(ConversationId, MessageId, String, bool)>,
    pub searching: bool,
    pub partial: bool,
}

impl From<&SearchState> for SearchDto {
    fn from(s: &SearchState) -> Self {
        Self {
            query: s.query.clone(),
            hits: s
                .hits
                .iter()
                .map(|h| (h.conversation, h.message_id, h.snippet.clone(), h.from_me))
                .collect(),
            searching: s.searching,
            partial: s.partial,
        }
    }
}

impl From<&SearchDto> for SearchState {
    fn from(d: &SearchDto) -> Self {
        Self {
            query: d.query.clone(),
            hits: d
                .hits
                .iter()
                .map(|(conversation, message_id, snippet, from_me)| SearchHit {
                    conversation: *conversation,
                    message_id: *message_id,
                    snippet: snippet.clone(),
                    from_me: *from_me,
                })
                .collect(),
            searching: d.searching,
            partial: d.partial,
        }
    }
}
