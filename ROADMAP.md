# siar — Roadmap & Uncompleted Work Tracker

Maintained alongside the code, not a substitute for it. This file tracks
**what remains to be built, known gaps, architecture remarks, notices, and priority sequencing**.

> [!NOTE]
> **Completed Implementation Details**: All round-by-round implementation histories,
> section-by-section trackers, test statistics, and completed architectural records live
> in their respective specification files under [`docs/implementation/`](file:///home/irshad/Projects/siar/docs/implementation/README.md).
> Read `docs/implementation/` when you need to know *what's actually written and how*;
> read this file when you need to know *what's left, open gaps, and where to look next*.

Legend:
- ✅ Done / substantial (detailed record in [`docs/implementation/`](file:///home/irshad/Projects/siar/docs/implementation/README.md))
- 🟡 Partial (open work tracked below)
- ⚪/⬜ Not started
- 🔒 Blocked on a prerequisite
- 📋 Reconciled (covered elsewhere, no new code needed)
- ◇ Conceptual / guidance section, no code artifact of its own

---

## Tier 0 — Foundational Core Crates (Parts 01-09)

| # | Crate | State | Uncompleted / Open Work | Detail Doc |
|---|---|---|---|---|
| 01 | siar-protocol-ext | ✅ 108/108 | Spec complete. | [`01-protocol-extension-system-architecture.md`](file:///home/irshad/Projects/siar/docs/implementation/01-protocol-extension-system-architecture.md) |
| 02 | siar-identity-multidevice | ✅ 204/204 | Spec complete. Seam integration and mobile platform hooks remaining. | [`02-multi-device-identity-architecture.md`](file:///home/irshad/Projects/siar/docs/implementation/02-multi-device-identity-architecture.md) |
| 03 | siar-routing-policy | ✅ 200/200 | Spec complete. | [`03-transport-routing-policy-engine-architecture.md`](file:///home/irshad/Projects/siar/docs/implementation/03-transport-routing-policy-engine-architecture.md) |
| 04 | siar-event-log | ✅ Substantial | Fuzz target needs nightly; no criterion benchmarks; domain `ReplicationAuthorizer`/`PayloadSealer`; outbox migration. | [`04-offline-event-log-architecture.md`](file:///home/irshad/Projects/siar/docs/implementation/04-offline-event-log-architecture.md) |
| 05 | siar-blob-manifest | 🟡 Substantial | ~38 sections open/deferred (unsolicited push, background quota sync). | [`05-robust-file-blob-subsystem-architecture.md`](file:///home/irshad/Projects/siar/docs/implementation/05-robust-file-blob-subsystem-architecture.md) |
| 06 | siar-dtn-bundle | 🟡 ~105/192 | ~87 sections remaining (transport/daemon wiring of the encounter session, `storage_gate` and `power_gate` — nothing calls them yet, routing integration, running the `dtn_wire` fuzz target (needs nightly), the rest of the §183+ phases/DoD). Done recently: §27-31 (session + offer/request), 32-35, 49/55-58 wiring (`storage_gate`), 74, 82, 123, 170-175, 179-181 (`tests/simulation.rs`), 176 (`power_gate`), 177 (service durability + `recover_from_log`), 178 (`fuzz_entry`) (`encounter`, `peer_utility`, `capability_gate`, `encounter_history`). | [`06-dtn-store-carry-forward-architecture.md`](file:///home/irshad/Projects/siar/docs/implementation/06-dtn-store-carry-forward-architecture.md) |
| 07 | siar-capability | 🟡 ~131/164 | Remaining: §1-3 overview, 77, 80-81 (DTN/files wiring in their crates), 99, 129-161 (performance/diagnostics/integration sections), and the 4 partial §162 items (see `definition_of_done`: route-engine wiring, UI adapter wiring, plugin-permission gate, interop suite). Done recently: §71, 79, 82-83, 87-88, 115-117 (plans only), 119 (`try_register`), 122-128 (matrix/golden/downgrade/malformed/large-set tests, fuzz entry), 162 audit (16/20). | [`07-capability-negotiation-architecture.md`](file:///home/irshad/Projects/siar/docs/implementation/07-capability-negotiation-architecture.md) |
| 08 | siar-resource-limits | ✅ ~192/193 | Remaining: wiring public facade (`ResourceRuntime`) into daemon runtime coordinator; prose §1-2, 186, 190, 192-193. | [`08-resource-limits-backpressure-architecture.md`](file:///home/irshad/Projects/siar/docs/implementation/08-resource-limits-backpressure-architecture.md) |
| 09 | siar-crash-recovery | ✅ 186/186 | Remaining: wiring recovery coordinator into node runtime (`siar-runtime`). | [`09-crash-recovery-architecture.md`](file:///home/irshad/Projects/siar/docs/implementation/09-crash-recovery-architecture.md) |

### Tier 0 Open Items & Gaps

- **Part 04 (Offline Event Log)**:
  - Coverage-guided fuzz target written but not run (requires nightly toolchain).
  - Criterion performance benchmarks.
  - Per-stream sync checkpoints (§53).
  - Domain implementations of `ReplicationAuthorizer` and `PayloadSealer`.
  - `MessageService` send path still relies on `siar-storage`'s `OutboxRepository` (see `siar-messaging::event_policy`).
  - Desktop projection-only reads unverified.
- **Part 05 (Robust File/Blob Subsystem)**:
  - ~38 open or deferred sections out of 210.
  - Remote PUSH without prior request / unprompted upload authorization.
  - Background quota reconciliation against physical disk usage.
- **Part 06 (DTN / Store-Carry-Forward)**:
  - ~109 sections untouched.
  - Encounter protocol (§27-31, §189 Phase 3): peer connection discovery abstraction.
  - Routing integration (§189 Phase 5): policy bridges into bundles, but no active route planning through `siar-routing-policy`.
  - File/blob chunk carriage beyond type-level references (§40-45, §189 Phase 6).
  - Quota and critical reserve enforcement against durable stores (currently caller-supplied boolean).
- **Part 07 (Capability Negotiation)**:
  - Sections §1-3 overview, 71, 77, 79-83, 87-88, 99, 115-117 open.
  - Sections §122-164 (testing matrix, formal phases, Definition of Done).
- **Part 08 (Resource Limits & Backpressure)**:
  - Integration of `ResourceRuntime` facade into the top-level daemon coordinator.
  - Prose-only sections: §1-2, 186, 190, 192-193.
- **Part 09 (Crash Recovery)**:
  - Honest wiring gap: wiring the recovery coordinator into the node runtime (`siar-runtime`).

---

## Cross-Spec Build Order (Parts 01-33) — Dependency Analysis

Notice and dependency analysis built to determine the optimal sequence for remaining core specifications, minimizing downstream rework:

### In-Degree Ranking (Excluding Self-References)

| Part | In-degree | Status | Part | In-degree | Status |
|---|---|---|---|---|---|
| 08 Resource Limits/Backpressure | **22** | ✅ Complete facade | 14 Proximity Abstraction | 8 | ⚪ |
| 10 Fuzzing/Test Suite | **19** | ⚪ Practice across crates | 15 QR/NFC Pairing | 7 | 🟡 Substantial (linking) |
| 13 Battery-Aware Scheduling | **18** | 🟡 `siar-power` (132 tests) | 11 Relay Self-Hosted Infra | 6 | ⚪ |
| 03 Transport Routing Policy | 17 | ✅ Spec complete | 22 WASM Components | 6 | ⚪ |
| 16 Daemon/Headless Runtime | 15 | 🟡 `siar-runtime` (159 tests) | 01 Protocol Extension | 5 | ✅ Spec complete |
| 19 C-ABI/FFI | **15** | ⚪ Intentionally late | 21 3rd-Party Protocol Ext | 5 | ⚪ |
| 04 Offline Event Log | 14 | ✅ Substantial | 28 Security/E2EE | 4 | 🟡 Substantial |
| 05 File/Blob Subsystem | 14 | 🟡 Substantial (27 rounds) | 29 Realtime Calls | 2 | ⚪ |
| 07 Capability Negotiation | 14 | 🟡 ~113/164 | 25 Android HW Media | 1 | ⚪ |
| 17 Emergency Priority | 13 | 🟡 Partial crates | 26 Audio DSP | 1 | 🟡 DSP front-end built and tested (`siar-media-audio::dsp`: sonora AEC/AGC, RNNoise default NS (provisional, DNSMOS evidence only), rubato, drift estimator, platform policy); NOT yet wired into `siar-calls`, Android AAudio/JNI glue not written, no listening test, mobile CPU unmeasured |
| 18 Network Diagnostics | 13 | ⚪ Diagnostics in runtime | 27 Android Build Automation | 1 | ⚪ |
| 12 Multipath Networking | 11 | ⚪ | 31 Notifications | 1 | 🟡 Desktop sink |
| 23 External Interop | 11 | ⚪ | 32 Search/Indexing | 1 | ⚪ |
| 02 Multi-Device Identity | 10 | ✅ Spec complete | 30 Presence/Typing | 0 | ⚪ |
| 09 Crash Recovery | 10 | ✅ Spec complete | 33 Backup/Restore | 0 | 🟡 `siar-backup` |
| 20 Embedded Linux Node | 10 | ⚪ | | | |
| 24 Plugin/Module Ecosystem | 10 | ⚪ Deliberately last | | | |
| 06 DTN Store-Carry-Forward | 9 | 🟡 ~105/192 | | | |

### Ranking Corrections & Ordering Notices

- **Part 10 (Fuzzing/Test Suite)**: High in-degree reflects continuous testing practices applied to each crate as it is built (e.g. mutation fuzzing in Part 28/16, property tests in Part 04/08), not a blocking standalone crate.
- **Part 19 (C-ABI/FFI)**: High in-degree, but bindings must stabilize after underlying Rust crates settle. Intentionally deferred until core APIs stop shifting.
- **Part 18 (Network Diagnostics)**: Visualizes and diagnoses paths across routing, DTN, multipath, and proximity. Sits downstream of networking layer implementations.

### Recommended Build Sequence

1. **Finish Tier 0 Core**: Complete remaining sections in 06 DTN and 07 Capability, wire 08 and 09 into `siar-runtime`.
2. **12 Multipath Networking**: Directly extends Part 03 (done).
3. **17 Emergency Priority Classes**: Consolidate `siar-emergency` and `siar-emergency-service` with event logging.
4. **14 Proximity Abstraction**: Radio abstraction for BLE/Wi-Fi Direct.
5. **15 QR/NFC Bootstrap Pairing**: Complete NFC exchange and threshold pairing.
6. **28 Security/E2EE**: Complete default OpenMLS pairwise migration and abuse gate ingress.
7. **11 Relay Self-Hosted Infra** → **18 Network Diagnostics** → **23 External Interop** → **20 Embedded Linux Node**.
8. **29 Realtime Calls** (wants stable ratchets/groups) → **30 Presence** → **31 Notifications** → **32 Search** → **33 Backup/Restore** GUI wizards.
9. **Platform Media (25/26/27)**: Android hardware surface, audio DSP, and build automation. Audio DSP: crate choices and measurements are in `crates/siar-media-audio/DSP_DECISIONS.md`; remaining work is wiring the conditioners into the encode/decode threads, drift estimation, a listening test before choosing a default NS, and Android CPU/latency measurement.
10. **19 FFI**: C-ABI bindings once APIs settle.
11. **Ecosystem & Extensibility (21/22/23/24)**: WASM components, third-party extensions, and plugin ecosystem (deliberately lowest priority).

---

## Tier 1 — Security Backbone (Part 28) Open Work

Full completed detail lives in [`28-production-security-e2ee-key-management-privacy-architecture.md`](file:///home/irshad/Projects/siar/docs/implementation/28-production-security-e2ee-key-management-privacy-architecture.md).

### Remaining Subsystems & Open Tasks

- **Default Pairwise MLS Migration**: Pairwise forward-secret messaging exists via OpenMLS (`siar-crypto-mls::pairwise`), but currently requires explicit upgrade. Migrating the default messaging path to OpenMLS pairwise (retiring static session) requires wire session upgrade and storage schema updates.
- **Ingress Gate Production Wiring**: `siar-abuse::Gate` is wrapped in `siar-messaging::IngressGuard` and emergency-node, but default production limits remain untuned for high-volume relays.
- **Security Safe Modes & Profiles**: §79-80 security safe mode and §106-110 security profiles.
- **Cross-Implementation Test Vectors**: §93 test vectors for hybrid composite signatures and BBS passes against external implementations.
- **Envelope Fuzzing**: Fuzz targets for legacy handshake and envelope parsing on nightly.
- **Audits & Reviews**: External independent review of FROST ceremony, hybrid signatures, and workspace-wide memory zeroization.

---

## Desktop UI / Slint — Known Gaps & Uncompleted Items

Full completed detail lives in [`ui-ux-02-desktop-dioxus-app-shell-navigation-window-architecture.md`](file:///home/irshad/Projects/siar/docs/implementation/ui-ux-02-desktop-dioxus-app-shell-navigation-window-architecture.md) and [`ui-ux-tracker.md`](file:///home/irshad/Projects/siar/docs/implementation/ui-ux-tracker.md).

> [!NOTE]
> Desktop toolkit migrated from Dioxus to **Slint** (`crates/siar-ui-slint` and `apps/desktop`).
> Verified live on Wayland / Niri display with 29 interaction and 10 render tests green.

### Open Gaps

- **Unimplemented UI Tabs**:
  - Realtime Calls (`ui-ux-07`): voice backend wired behind the `calls` feature (`StartCall`/`AcceptCall`/`EndCall`/`SetCallMuted`, `Slices::calls`); screen not drawn. Saved contacts only (not the signed device directory). Voice messages: `PlayVoiceMessage`/`StopVoicePlayback`/`StartVoiceRecording`/`FinishVoiceRecording`, `Slices::voice` (direct chats; same `calls` feature). Video has no frame path to the window yet. Not run on real audio hardware.
  - File Media Gallery (`ui-ux-10`): Dedicated gallery browser (currently inline chat previews only).
  - Global Search (`ui-ux-11`): Search interface pending Part 32 indexing engine.
- **MLS Group Chat Limitations**:
  - No message history reload after restart (MLS forward secrecy deletes past decryption keys; requires encrypted plaintext-at-rest store).
  - ~~Group unread counts lost on restart~~ — saved to `group-unread.txt`. Group message history itself is still not restored, so a badge can outlive the messages it counts.
  - ~~Member removal action~~ — wired (`AppCommand::RemoveGroupMember`, `GroupSummary::members`); the button itself is still to be drawn.
- **Window ⇄ Daemon Controls**:
  - ~~No in-app "Restart Now" button~~ — added (banner + Devices card; `siar-ui-sync::restart_daemon`). Verified headlessly; the live shutdown→respawn path still needs a manual run, and Windows/macOS are untested.
  - Network "Online" indicator reflects local transport endpoint binding, not probed internet/relay reachability.
- **Build / Packaging Toolchain**:
  - Slint pinned to `=1.19.1` (MSRV 1.95; workspace on rustc 1.100.1, iroh 1.7.0, stoolap 0.5.2).
  - Re-run `cargo hakari generate` locally.

---

## Device Linking & Multi-Device Contacts — Known Limits & Uncompleted Work

Full completed detail lives in [`15-qr-nfc-bootstrap-pairing-architecture.md`](file:///home/irshad/Projects/siar/docs/implementation/15-qr-nfc-bootstrap-pairing-architecture.md) and [`docs/MULTI_DEVICE_CONTACTS.md`](file:///home/irshad/Projects/siar/docs/MULTI_DEVICE_CONTACTS.md).

### Known Limits

- ~~**Primary Device Custody**~~ — **Resolved as delegated approval (option c); no UI yet.** The root key never leaves the creating device. It signs an expiring (max 30 days), revocable `ApprovalDelegation` (`siar-identity-multidevice::delegation`) that a joined device can show; the delegate signs certificates with its own key and the delegation rides in the existing opaque `certificate` bytes (`postcard(cert) ++ postcard(delegation)`), so no certificate wire format changed and an un-upgraded device safely ignores such a certificate. Limits enforced and tested: depth one (a delegate cannot mint an approver, revoker or rotator), capabilities capped at the Standard role, issue-time must fall inside the window, wrong signer/account/root refused, serial revocation. Commands `LinkGrantApproval` / `LinkRevokeApproval` exist (wire variants 8 and 9). **Still open:** buttons for them in the window; contacts do not learn revoked serials (they rely on the 30-day expiry; revoking only stops the delegate itself); devices linked by a delegate are not re-announced to offline contacts at start-up; a delegate cannot revoke devices (root holder only, unchanged).
- ~~**Identity Adoption**~~ — **Resolved by a controlled restart, not a live swap.** The running core still keeps its start-up id (swapping it live would also mean rewriting group credentials, and contacts already know the device under the old id), but the desktop window now finishes a join by itself: `siar_ui_sync::auto_restart_once` restarts the background service once, 3 s after `link.restart_needed` appears and only if it is still true, and never retries a failure (the "Restart now" button remains the fallback). Unit-tested; the desktop wiring is type-checked but not run in a GUI.
- ~~**Silent Waiting on Error**~~ — **Resolved.** A refused request (wrong/expired code or declined) shows an actionable warning on the joining device at once without revealing which, so a guesser learns nothing. A request nobody answers ends with one "No answer" notice when the 10-minute window lapses (checked by the 5 s link-state tick). A request that cannot even be sent clears its wait. Tests: `a_wrong_link_code_is_rejected_on_the_joining_device_right_away`, `an_unanswered_join_request_ends_with_one_message_not_silence`.
- **Multi-Device Sync Gaps**:
  **Group MLS** — **Resolved, one group per fresh key package.** `add_own_device_mls` / `remove_own_device_mls` (siar-messaging) add or remove another device of the caller's own account: any member may, for its own account only, the roster is untouched. `LinkMessage::KeyPackageRequest`/`OwnKeyPackage` (wire 10/11) drive it: the device already in the groups asks, the new device answers with its unused package, the group is added, the new device joins automatically (same account, from a linked device) and offers a *fresh* package for the next group. A package is never spent twice; the new device answers only after it has restarted into the account; unlinking removes it from every group it was added to. Periodic (60 s) and automatic. **Limits:** one pending key package per device (a pool in the MLS store would remove the one-by-one loop); a manually shared key package is replaced after each automatic join; the new device stays in the directory after removal (it can no longer decrypt); the commit-fan-out exclusion and the idempotent roster handling are not covered by a test; the "never reuse a package" guard is not either.
  - **History Sync / Catch-Up**: New devices do not receive historic conversations from sibling devices.
  - ~~**Dynamic Contact Pushing**~~ — **Resolved.** `LinkMessage::ContactAdded` (appended; wire index 6) pushes a contact made after linking to the account's other devices, both directions. The approver pushes only to devices the person chose to share contacts with (kept in `link_sync.bin`), a joined device pushes to its approver, and the approver relays; a receiver accepts only from a linked sibling, never adds itself or a sibling as a contact, and stops relaying once a contact is already known. Contact *removal* is not synced yet.
  - ~~**Revocation Delivery**~~ — **Resolved.** The removed device is now told directly (previously only its contacts were). The notice is persisted in `link_sync.bin`, retried at start-up and every 60 s, confirmed by `LinkMessage::RevocationAck` (wire index 7) and dropped after 30 days. The removed device obeys only the approver it knows, then deletes its membership files and asks for a restart to continue as a fresh account. A device that never reconnects keeps its old membership until it does.
  - ~~**Per-Device Delivery Status**~~ — **Resolved.** Text *and* file copies sent to a contact's other devices are remembered (`copy_tracking`, `message_copies.bin`, last 2000 messages); `Core::delivery_by_device` returns each device's own state; a message reads as Delivered once *any* device has it. Tapping the status under one of your own messages opens a "Delivery" panel (one row per device). It is on demand: `LoadMessageInfo`/`CloseMessageInfo` commands, a keyed `SectionKey::MessageInfo` sync section (appended last), refreshed by the delivery poller while open. Rows are labelled "First device" / "Device N", not by name.

---

## Tier 2 — UI/UX (27 Specs) Status Overview

Full tracking across all 27 UI/UX specifications lives in [`ui-ux-tracker.md`](file:///home/irshad/Projects/siar/docs/implementation/ui-ux-tracker.md).

### Untouched / Open UI Specs

- `ui-ux-03` Android Compose App Shell (⚪ unstarted)
- `ui-ux-07` Calls / Realtime Media (⚪ unstarted)
- `ui-ux-10` Files / Media Gallery (🟡 inline previews only)
- `ui-ux-11` Search & Retrieval (⚪ unstarted — joint gap with Part 32)
- `ui-ux-13` Notifications UI (🟡 daemon desktop notifications only)
- `ui-ux-14` Presence & Typing (🟡 delivery ticks only; typing ephemeral unstarted)
- `ui-ux-16` Backup / Restore GUI (🟡 CLI/daemon only; GUI wizard unstarted)
- `ui-ux-17` Emergency SOS UI (⚪ unstarted)
- `ui-ux-19` Plugin / Module UI (⚪ unstarted — joint gap with Part 24)
- `ui-ux-20` Network Path Diagnostics UI (🟡 card only; visual graph unstarted)

---

## Tier 3 — Toolchain / Sandbox Environment Notes

- **Toolchain Requirements**: Rustc 1.91.1 pinned (`rust-version = "1.91"`). Direct installation via `apt-get install` (`/usr/lib/rust-1.91/bin`).
- **System Dependencies**: `libgtk-3-dev libssl-dev libsoup-3.0-dev libjavascriptcoregtk-4.1-dev libwebkit2gtk-4.1-dev libasound2-dev cmake libopus-dev libdav1d-dev nasm pkg-config`.
- **Cargo Lock**: Workspace `Cargo.lock` uses v4 format. Do not delete or regenerate with older cargo.
- **Disk Space Constraint**: Workspace target builds require regular cleanup (`rm -rf target && apt-get clean`).

---

## Part 13 (`siar-power`) — Uncompleted & Open Items

Full completed detail lives in [`13-battery-aware-scheduling-architecture.md`](file:///home/irshad/Projects/siar/docs/implementation/13-battery-aware-scheduling-architecture.md).

- **Mobile Producers**: Rust interfaces (`HostReport` / `PushPowerSource`) complete; Android `BatteryManager`/Doze and iOS Kotlin/Swift producers not yet written.
- **Empirical Tuning**: Hardware parameter tuning (§99) and real-device benchmark suites (§130-136) require physical device benches.
- **Desktop Bulk Consumers**: §39-49 transfer limits have no desktop consumer beyond image attachment previews.
- **UI Event Notice Wiring**: GUI does not yet consume the semantic event outbox (§114) or thermal/battery user notices (§116).

---

## Part 16 (`siar-runtime` / `apps/daemon`) — Uncompleted & Open Items

Full completed detail lives in [`16-daemon-headless-runtime-architecture.md`](file:///home/irshad/Projects/siar/docs/implementation/16-daemon-headless-runtime-architecture.md).

- **UI Sync Optimization**: Serialization currently re-encodes sections per diff; needs dirty-tracking before scaling to thousands of conversations.
- **Windows Named Pipes**: Implemented via `interprocess` but unverified on real Windows hosts.
- **Mobile Daemon Hosting**: Android foreground service hosting and iOS background execution windows (§42-46).
- **Multi-Account inside One Daemon**: Per-account directory namespaces exist; account-scoped command ledgers inside one daemon process are not built.
- **Process Isolation**: Plugin-host sandboxing (§120).
- **IPC Enhancements**: Unix FD passing (§63).
- **Remote Restore Automation**: Remote restore stages files in maintenance mode; automated process restart is not yet built.
- **Storage Node Binary**: Provisioning supports `StorageNode`, but no storage daemon binary exists yet.

---

## Part 33 (Backup / Restore) — Uncompleted Items

Full completed detail lives in [`33-backup-restore-export-import-archival-portability-architecture.md`](file:///home/irshad/Projects/siar/docs/implementation/33-backup-restore-export-import-archival-portability-architecture.md).

- **GUI Backup & Restore Wizard**: Currently exposed through `siar-desktop backup/restore` and daemon `ctl backup/restore`.
- **Automated Scheduling**: Scheduled automated background backup jobs.
- **Selective Data Export**: Exporting individual conversations or contacts.

---

## Suggested Next Priorities

1. **Tier 0 Completion**:
   - Complete remaining sections of **06 DTN Store-Carry-Forward** and **07 Capability Negotiation**.
   - Wire **08 Resource Limits** facade (`ResourceRuntime`) and **09 Crash Recovery** into `siar-runtime`.
2. **Security & Messaging Hardening**:
   - Migrate default messaging path to forward-secret **1:1 Pairwise OpenMLS**.
   - Tune and enforce `siar-abuse` ingress gates across production traffic.
3. **Core Networking Expansion**:
   - Implement **12 Multipath Networking** (extending Part 03).
   - Implement **14 Proximity Abstraction** (BLE / Wi-Fi Direct).
4. **UI Feature Completion**:
   - Realtime media calling UI & pipeline (`ui-ux-07` / Part 29).
   - Plaintext-at-rest encrypted storage for MLS group history across restarts.
## sys-arch Part 16 (daemon) and Part 20 (embedded Linux node): what is built

Built and tested (each with mutation-checked security rules):

- **Part 20 §3, §13–§23 — resource profiles** (`siar-embedded::profile`). `EmbeddedResourceProfile` {Tiny, Small, Standard, EdgeServer}; `select(HardwareFacts)` (RAM, fast storage, NIC count; below 256 MiB is refused); per-profile feature rules (video codec work and heavy indexing never on by default, never on Tiny; relaying encrypted media always allowed); hard budgets for every §18 resource, validated through `siar-resource-limits`. Tiny matches §19's illustrative numbers. Only Tiny is held to the `Embedded` ceilings; the others use `Desktop`/`Server` (the shared validator rejected a 512 MiB DTN quota under `Embedded`). Figures other than Tiny's are reasoned defaults, to be tuned from benchmarks as the spec says.
- **Part 20 §106–§115 — updates** (`siar-embedded::update`, `rollout`, `transaction`). Signed manifest (domain-separated Ed25519, `verify_strict`, key rotation), target and *newer-version* checks (a validly signed older release is refused as an update), database-schema window both ways, streamed BLAKE3 artifact check, rollback only when the previous release can still open the database, health-confirmed trial boots with durable boot counting (a crash loop ends in rollback), failed releases not retried, deterministic per-release canary/batch/full cohorts, and emergency deferral that only a *signed* `security_critical` flag can override. The manifest carries `max_schema` and `security_critical` beyond the spec's fields, and both are signed.
- **Part 16 §59–§60 — pagination** (`siar-runtime::cursor`). Opaque, versioned, size-bounded cursors with a keyed MAC bound to query kind and subject (conversation); per-kind page ceilings; `limit + 1` page construction.
- **Part 16 §67–§71, §159–§160 — admin plane: already built, in `siar-admin`.** (An earlier revision of this section wrongly listed it as new work: I had matched on type names and missed the crate. A duplicate in `siar-runtime`/`siar-transport` was built and then removed.) `siar-admin` has its own Iroh endpoint and key on `comm-admin/1`, an operator allow-list enforced by the QUIC handshake before anything is parsed, the four ordered roles, a closed operation list with no shell or plaintext access, a per-operator token bucket, connection and frame caps, audit, daemon CLI integration and end-to-end tests.

Not built: the pagination cursors have no consumer yet (`siar-admin`'s audit operation returns a bounded tail, and the UI's `SecurityEventCursor`/`SyncCursor` are plain unauthenticated ids for local use; moving either to `QueryCursor` would be a protocol change and is not done); embedded packaging, A/B partitions and secure boot (§99–§108, §123), the gateway state machine (§50) and BLE/Wi-Fi roles; `siar-embedded`'s schema window (`min_schema`/`max_schema`) is not yet connected to `siar-crash-recovery::compat_boundaries`, which already models schema read-ahead rules. Part 16's supervisor, readiness, dedup and admin sections were already present.

## UI hooks added by the wiring pass (2027-01)

Calls, video and voice need the daemon built with `--features calls`.

| Feature | Commands (`AppCommand`) | State |
|---|---|---|
| Voice/video calls | `StartCall`, `StartVideoCall`, `AcceptCall`, `EndCall`, `SetCallMuted`, `SetCallCamera` | `Slices::calls` |
| Remote video | — | `calls.remote_frames_path`, read with `siar_ui_model::video_frames::read` |
| Voice messages | `PlayVoiceMessage`, `StopVoicePlayback`, `StartVoiceRecording`, `FinishVoiceRecording` | `Slices::voice` |
| Emergency alert | `SendEmergencyAlert` | notices |
| Group member removal | `RemoveGroupMember` | `GroupSummary::members` |

Limits: video is AV1 software only, 640x360/15 fps at most, no local self-view, one copy
per frame. Calls and alerts reach saved contacts only. An alert arrives as a labelled text.

Not wired: DTN bundle exchange (no wire protocol), BLE / Wi-Fi Aware / Bluetooth Classic
(need the Android side), remote event ingestion (no event sync protocol),
`siar-startup-recovery`, `siar-event-notify` (no subscriber yet).
