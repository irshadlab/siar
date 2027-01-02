//! Message search results (ui-ux-11). Search runs where the keys are.

use siar_domain::{ConversationId, MessageId};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHit {
    pub conversation: ConversationId,
    pub message_id: MessageId,
    pub snippet: String,
    pub from_me: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchState {
    /// What `hits` answers; a window ignores results for an older query.
    pub query: String,
    pub hits: Vec<SearchHit>,
    pub searching: bool,
    /// Older history or further matches were not looked at.
    pub partial: bool,
}
