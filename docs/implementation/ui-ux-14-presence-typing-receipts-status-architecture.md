# UI/UX Part 14 — Presence, Typing, Receipts & Status UX Architecture

Source spec: `sys-arch/ui-ux-14-presence-typing-receipts-status-architecture.md` — 197 numbered sections (verified via `grep -c '^# [0-9]*\.'`).

## Implementation status

**🟡 Partial — per-device delivery receipts & on-demand Message Info panel implemented.**
Typing indicators and ephemeral presence remain unbuilt.

## Implementing crate(s)

- `siar-ui-state` (`crates/siar-ui-state/src/message_info.rs`, `command.rs`) — `MessageInfoState`, `DeviceDeliveryView`, `AppCommand::LoadMessageInfo` / `CloseMessageInfo`.
- `siar-ui-sync` (`crates/siar-ui-sync/src/message_info.rs`, `wire.rs`, `commands.rs`, `engine.rs`, `apply.rs`) — on-demand `SectionKey::MessageInfo` (appended at index 8 so existing indices are unchanged) and `MessageInfoDto` (bounded to `MAX_DEVICES = 16`, `MAX_OPEN_INFOS = 4`).
- `siar-ui-slint` (`crates/siar-ui-slint/src/bridge.rs`, `tests/interactions.rs`) — tapping the status under an outgoing message opens the **Delivery** panel with one row per device (`First device`, `Device 2`, …).
- `siar-app-core` (`crates/siar-app-core/src/core.rs`, `e2e_test.rs`) — refreshes watched message info from the 1.5 s delivery poller while open; forgets on close.

---

## Implemented Behavior

- **Per-device delivery tracking (text & attachments)**: copies of a file sent to a contact's other devices are tracked per device, like text. Both devices report `Delivered` for the file in the extended two-device e2e test.
- **On-demand wire sync**: the window requests one message's breakdown on demand (`LoadMessageInfo` / `CloseMessageInfo`), so nothing extra is sent per message. `SectionKey::MessageInfo` is appended so existing section indices stay stable.
- **Resync safety**: `MessageInfoState::clear_synced()` drops daemon-sent rows on full resync while keeping the window's own `open` selection.
- **Delivery panel**: tapping the status under one of your own messages opens the "Delivery" panel with one row per device; the core refreshes it from the 1,500 ms delivery poller (`core.rs:1096`) while open so it tracks acks.

## Verification (tests passing)

- **Core e2e** (`siar-app-core/src/e2e_test.rs`): `a_message_to_a_contact_with_two_devices_shows_each_devices_own_delivery` — checks per-device delivery for both text and file copies, opens the panel for a two-device contact, verifies two rows attributed to the right devices, closes it, and confirms `watched_info` is cleared.
- **Sync round-trips** (`siar-ui-sync/src/tests.rs`, `message_info.rs`): `message_info_commands_are_wire_commands_that_round_trip`, `it_round_trips_through_the_wire_encoding_and_is_bounded`, plus update, removal, and open selection surviving a resync.
- **UI harness** (`siar-ui-slint/tests/interactions.rs`): tap opens panel and emits `LoadMessageInfo`, rows labelled `"First device"` (`Delivered`) and `"Device 2"` (`Sent`), close emits `CloseMessageInfo` and clears panel.

## Known Gaps / Open Items

- Typing indicators and ephemeral presence/status remain unbuilt.
- Full spec reconciliation pass against `sys-arch/ui-ux-14-presence-typing-receipts-status-architecture.md` has not yet been performed.
