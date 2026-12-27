# Part 15 — QR / NFC Bootstrap & Secure Pairing Architecture

Source spec: `sys-arch/15-qr-nfc-bootstrap-pairing-architecture.md` — 176 numbered sections (verified via `grep -c '^# [0-9]*\.'`).

## Implementation status

**🟡 Substantially complete (Device Linking flow & Pairing protocol implemented).**
Verified live through CLI and desktop app with real multi-core integration tests.

## Implementing crate(s)

- `siar-identity-multidevice` — device certificates, root authority keys, safety fingerprints, SAS codes.
- `siar-protocol` — `WireMessage::Link` protocol framing (`siar-protocol::link`).
- `siar-app-core` — `linking` state machine (11 tests), `link_flow` orchestrator (4 tests), `contact_devices` (6 tests).
- `apps/cli` (`siar`) — `link-offer`, `link-join`, `link-pending`, `link-approve`, `link-revoke`, `devices`.
- `crates/siar-ui-slint` / `apps/desktop` — Security → Devices pairing UI screens and synchronized `Link` state section.

## Completed Architecture & Protocols

- **One-Time Secure Pairing / Linking Code**:
  - Offering device generates an 80-bit high-entropy code, valid for 5 minutes, single-use.
  - 5 incorrect attempts permanently invalidate and destroy the pending offer.
  - Paired ticket includes transport address and ephemeral bootstrap credentials.
- **Mutual Device Authentication & Certification**:
  - Joining device submits enrollment request with its public signing key and device fingerprint.
  - Approving device displays joining fingerprint in `link-pending` / UI prompt.
  - On approval, root account key signs a `DeviceCertificate` scoped strictly to the new device ID and key.
  - The new device validates that the certificate matches its own identity before adopting the account ID.
- **Persistence & Security**:
  - Linked devices list persisted in `linked_devices.bin` (0600 mode).
  - Account root key kept owner-only (`root.key`, mode 0600) exclusively on the primary authority device.
  - Fully covered by offline and live daemon backup/restore pipelines.
- **Multi-Device Contact Fan-Out & Sync**:
  - Approving device announces new device to paired contacts (`LinkMessage::DeviceAdded`, certificate chain + TOFU root key).
  - Contacts record sibling in `contact_devices.bin` without requiring schema migrations.
  - 1:1 outbound messages and file transfers are fanned out to all active sibling devices.
  - Sent text is mirrored across linked devices.
  - Device revocation (`siar link-revoke` / UI Remove) announces revocation tombstone to contacts.

- **Linked Device Group Joining & Unlinking (`siar-app-core/src/group_devices.rs`, `siar-messaging`, `siar-protocol::link`)**:
  - One group per fresh single-use MLS key package (each device holds one pending package at a time; a package is never reused).
  - Adding device (A) drives a loop: sends `LinkMessage::KeyPackageRequest` (wire variant 10) → new device (B) answers with `LinkMessage::OwnKeyPackage { key_package }` (wire variant 11, capped at `MAX_LINK_KEY_PACKAGE_BYTES`) → A calls `add_own_device_mls` → B joins automatically (same account, Welcome from a linked device) and offers a fresh package for the next group. Repeats until B is in every group, also driven on a 60 s timer.
  - B only answers once it has restarted into the account (before that, the Welcome would be lost).
  - Unlinking B calls `remove_own_device_mls` to remove it from every group it was added to. Both `add_own_device_mls` and `remove_own_device_mls` may be called by any member for its own account only, without touching the roster.
  - Verified end-to-end by `a_linked_device_joins_the_groups_one_at_a_time_and_leaves_them_when_unlinked` (`siar-app-core/src/e2e_test.rs:1424`): A admins two groups (X in one, Y in the other), B links and restarts (old B core shut down so two cores do not share one identity), B silently joins both and receives messages from X and A, unlinking removes B from both while groups continue for everyone else and B cannot read a later message (skipping removal makes the test fail).

## Known Gaps / Open Items

- NFC physical transport abstraction (currently executed over Iroh / loopback transport tickets).
- Root key sharing / threshold custody between linked devices (only the authority device currently holds `root.key`).
- History catch-up sync for newly linked devices.
