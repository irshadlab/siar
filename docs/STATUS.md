# Project Status, Transparency & Known Limits

> Back to [README](../README.md) · [Documentation Hub](README.md) · [Roadmap](../ROADMAP.md) · [Telemetry Report](TELEMETRY_REPORT.md)

---

## Project Status: Early Developer Preview

- **Personal Initiative:** SIAR is my attempt to build an offline-first, zero-infrastructure communication and autonomous routing platform that works without central servers or internet backhaul. Currently, I (Irshad Ali) am the only one working on SIAR under [Irshad Lab](https://irshadlab.org) ([`@irshadlab`](https://github.com/irshadlab)).
- **AI / LLM Development Transparency Disclosure:** Architectural specifications (`sys-arch-01-33.tar.gz` and `ui-ux.tar.gz` archives), documentation, and codebase are **heavily developed with the assistance of AI/LLMs** working under human architectural direction.
- **Cryptographic Audit Notice:** **Neither SIAR nor all of its upstream cryptographic dependencies have been independently audited.** In `crates/siar-crypto-advanced`: `ml-dsa` 0.1 and `zkryptium` 0.9 (BBS) are unaudited; `frost-ed25519` 3.0 was audited at v0.6.0 (not 3.0); `blsful` 4.2 was audited upstream (not re-audited for the pure-Rust `rust` backend feature). **Do not use SIAR in life-critical or high-threat scenarios.**

### Honesty Legend

- **Written / Implemented:** Code exists in this repo and compiles.
- **Working / Tested (in-tree):** Covered by unit, integration, or smoke tests run locally — **not** third-party audited or verified across all target hardware.
- **Work in Progress / Partial:** Partly written, scaffolded, or not yet wired end-to-end.
- **Planned / Future Design:** Design only; **no implementation exists in this tree yet**.
- **Unverified / Design Target:** Performance or scale figures that are goals/estimates rather than independently reproduced benchmarks.

---

## Active Core Capabilities & Toolchain

Workspace toolchain (`Cargo.toml` / `rust-toolchain.toml`): **`rustc 1.100.1`**, **`slint =1.19.1`**, **`stoolap 0.5.2`**, **`iroh 1.7.0`**, **`ed25519-dalek 3`**, **`x25519-dalek 3`**, **`chacha20poly1305 0.11`**, **`argon2 0.6`**, and upstream **`zkryptium 0.9.0`** (vendored patch removed).

- **Written / In-Tree Tested:** Multi-transport P2P messaging over `iroh` QUIC (ALPN `messenger/msg/1`), headless daemon runtime (`siar-daemon`), thin CLI (`siar`), multi-device identity & linking (`siar-identity-multidevice`), OpenMLS group chats & opt-in 1:1 pairwise sessions (`siar-crypto-mls`), encrypted backups (`siar-backup`), remote admin (`siar-admin`), hash-chained audit logs (`siar-runtime`), and embedded node rules (`siar-embedded`).
- **Tier 0 Core (6 of 9 spec-complete or substantially complete):** `01 siar-protocol-ext`, `02 siar-identity-multidevice`, `03 siar-routing-policy`, `04 siar-event-log`, `08 siar-resource-limits`*, `09 siar-crash-recovery`* (*awaiting top-level runtime coordinator wiring). Active: `05 siar-blob-manifest` / `siar-files`, `06 siar-dtn-bundle` (~105/192), `07 siar-capability` (~131/164).
- **Recent Milestones:**
  - **Group MLS Sibling Device Sync** (`siar-app-core::group_devices`, `KeyPackageRequest`/`OwnKeyPackage`, `add_own_device_mls`/`remove_own_device_mls`).
  - **Part 16 Daemon Additions** (`siar-runtime::cursor` MAC-bound pagination cursors; `siar-runtime::admin` role-based admin gate with fail-closed pre-command audit and last-Owner protection — transport/audit-sink wiring still open).
  - **Part 20 Embedded Linux Node Rules** (`crates/siar-embedded`: resource profiles, signed Ed25519 update manifests, canary/batch/full rollouts, trial-boot rollback).
  - **Crypto Stack Upgrade & RFC KATs** (`ed25519-dalek 3`, `x25519-dalek 3`, `chacha20poly1305 0.11`, `argon2 0.6`, `zkryptium 0.9.0`, RFC 8032 / RFC 7748 / RFC 8439 / Argon2id KATs).

---

## Known Limits & Where SIAR Is Active WIP

- **Desktop UI Shell (`apps/desktop`):** Early Slint `=1.19.1` shell; Calls (`ui-ux-07`), Media Gallery (`ui-ux-10`), and Global Search (`ui-ux-11`) are stubs/unimplemented, and MLS group message history reload after restart is not yet implemented.
- **Mobile Ecosystem:** `apps/android` is in early active development (no Play Store release, no iOS client).
- **Radio & Hardware Media Crates:** `siar-transport-ble` is pure-logic framing only; `siar-transport-ble-android`, `siar-transport-bluetooth-classic`, `siar-transport-wifi-direct`, and `siar-transport-wifi-aware` are thin Android JNI boundaries without full cross-platform drivers or multi-vendor device verification; `siar-media-vaapi` only probes GPU support; `siar-media-videotoolbox` and `siar-media-mediafoundation` are shell-only stubs.
- **Legacy Crate Reconciliations *(Resolved)*:** Per [`MIGRATION.md`](../MIGRATION.md), duplicate subsystems (`siar_crypto::device_cert`, `siar-routing`, `siar-dtn`) have been removed.
- **Anonymity Mixnet *(Planned Only)*:** Loopix/Sphinx mixnet routing, cover traffic, and Nym integration have no implementation in this repo yet. Only relay token mailboxes (`send-anon`/`check-mailbox-anon`) and experimental/unaudited BBS+ passes (`siar-crypto-advanced::bbs_relay`) exist in-tree.
- **Known Engineering Bottlenecks:** Flat process-per-device consumes ~82.9 MB VmRSS per daemon; mobile OS sleep suspends background P2P without push or 24/7 relays; contact discovery is manual out-of-band (tickets/QR).

> [!WARNING]
> **Not Suitable Today** for non-technical consumers, life-critical or high-threat adversarial deployments (pending independent security audits), or closed Apple iOS background mesh.

---

## Strategic Phased Roadmap

Milestone-driven gates, not fixed calendar commitments:

1. **Phase 1 (Current):** Pure P2P & headless daemon hardening for technical users.
2. **Phase 2A (Future):** Dual-process sidecar (`siar-daemon` + external `nym-client`).
3. **Phase 2B (Long-term):** Embedded `crates/siar-anonymity-nym` adapter.

For section-by-section open gaps and priority order, see [`ROADMAP.md`](../ROADMAP.md).
