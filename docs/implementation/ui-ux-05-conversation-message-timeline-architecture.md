# UI/UX Part 05 — Conversation / Message Timeline UX Architecture

Source spec: `sys-arch/ui-ux-05-conversation-message-timeline-architecture.md` — 254 numbered sections (verified via `grep -c '^# [0-9]*\.'`).

## Implementation status

**🟡 Substantially complete in Slint desktop UI** (bottom-anchored timeline, delivery ticks, inline image previews, paging, and on-demand per-device **Delivery** message-info panel). Not yet fully reconciled section-by-section against `sys-arch/ui-ux-05-conversation-message-timeline-architecture.md`.

## Implementing crate(s)

- `siar-ui-slint` (`crates/siar-ui-slint/src/bridge.rs`, `tests/interactions.rs`)
- `siar-ui-state` (`crates/siar-ui-state/src/message_info.rs`, `command.rs`)
- `siar-ui-sync` (`crates/siar-ui-sync/src/message_info.rs`, `wire.rs`, `commands.rs`, `engine.rs`, `apply.rs`)
- `siar-app-core` (`crates/siar-app-core/src/core.rs`, `e2e_test.rs`)

---

## Recent Additions — On-Demand Message Info ("Delivery" Panel)

- Tapping the delivery status under one of your own messages opens a **Delivery** panel with one row per contact device (`First device`, `Device 2`, …), driven by `AppCommand::LoadMessageInfo` / `CloseMessageInfo`.
- Synced on demand via appended `SectionKey::MessageInfo` (preserving existing section indices) and kept live by the core's 1.5 s delivery poller while open.
- Resync keeps the window's open selection (`MessageInfoState::clear_synced()`).
- Verified by core e2e, `siar-ui-sync` round-trip tests, and the `siar-ui-slint` interaction harness. See [ui-ux-14-presence-typing-receipts-status-architecture.md](ui-ux-14-presence-typing-receipts-status-architecture.md) for full details.
