# UI/UX Part 09 — Groups, Membership & Roles UX Architecture

Source spec: `sys-arch/ui-ux-09-groups-membership-roles-architecture.md` — 224 numbered sections (verified via `grep -c '^# [0-9]*\.'`).

## Implementation status

**🟡 Substantially complete** (MLS groups, one-step invites, roster discovery sync, and automatic linked-device join/unlink). Not yet fully reconciled section-by-section against `sys-arch/ui-ux-09-groups-membership-roles-architecture.md`.

## Implementing crate(s)

- `siar-messaging` (`crates/siar-messaging/src/group_service.rs`) — `add_own_device_mls` and `remove_own_device_mls` (any member may call for its own account only; roster untouched).
- `siar-protocol` (`crates/siar-protocol/src/link.rs`) — `LinkMessage::KeyPackageRequest` (variant 10) and `LinkMessage::OwnKeyPackage` (variant 11, capped at `MAX_LINK_KEY_PACKAGE_BYTES`).
- `siar-app-core` (`crates/siar-app-core/src/group_devices.rs`, `e2e_test.rs`) — one-group-per-fresh-key-package join loop (also run on a 60 s timer), persisted in `group_devices.bin`.

---

## Linked Devices in Groups

- Adding device (A) requests a fresh single-use key package from linked device (B) via `KeyPackageRequest`; B answers with `OwnKeyPackage` only after restarting into the account (so the Welcome is not lost).
- A calls `add_own_device_mls`, B joins silently (same account, Welcome from a linked device) and offers a fresh package for the next group until it is in every group.
- Unlinking B calls `remove_own_device_mls` on every group it was added to. A key package is never reused.
- Verified by `a_linked_device_joins_the_groups_one_at_a_time_and_leaves_them_when_unlinked` in [e2e_test.rs](file:///home/irshad/Projects/siar/crates/siar-app-core/src/e2e_test.rs#L1424) (two groups with X and Y; B joins both without a prompt, receives messages from X and A, is removed from both on unlink, and cannot read subsequent messages). See [15-qr-nfc-bootstrap-pairing-architecture.md](15-qr-nfc-bootstrap-pairing-architecture.md) for the linking protocol context.
