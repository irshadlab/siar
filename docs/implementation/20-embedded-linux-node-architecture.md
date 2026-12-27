# Part 20 — Embedded Linux Node Architecture

Source spec: `sys-arch/20-embedded-linux-node-architecture.md` — 230 numbered sections (verified via `grep -c '^# [0-9]*\.'`).

## Implementation status

**🟡 Partial — pure decision rules implemented in `siar-embedded` (31 tests, 1,288 lines).**
Covers **§3, §13–23** (resource profiles) and **§106–115** (signed, staged, rollback-safe updates).
Tests and `clippy -D warnings` pass. All work is bundled in `siar-fixes.patch` and applied in the workspace.

## Implementing crate(s)

- `siar-embedded` — pure, decidable rules for embedded Linux node resource profiles and signed, rollback-safe updates (no network, distro disk layout, or bootloader coupling).

---

## Architecture & Subsystems

### 1. Resource Profiles (§3, §13–23 — `siar-embedded/src/profile.rs`, 6 tests)
- Four profiles: `Tiny`, `Small`, `Standard`, and `EdgeServer` (`EmbeddedResourceProfile`).
- `EmbeddedResourceProfile::select(&HardwareFacts)` chooses a profile from RAM, storage speed (`fast_storage`), and NIC count (`network_interfaces`), refusing anything under 256 MiB (`ProfileError::BelowMinimum`).
- Feature gating via `allows(EmbeddedFeature)`: video encode/decode (`SoftwareVideoCodec`) and `HeavyIndexing` are never on by default and never on `Tiny`. Relaying encrypted media (`MediaRelay`) is always allowed (§23).
- Hard budgets (`EmbeddedBudgets`) cover every resource listed in §18 and validate against the same `siar-resource-limits::policy_layers::HardLimits` validator used by the rest of the node.
- Validation caught two initial sizing issues: a 512 MiB DTN quota exceeded the Embedded ceiling, and a queue budget was larger than its memory pool. Only `Tiny` is held to the Embedded ceilings; the larger profiles validate against the larger ceilings.
- The spec gives only `Tiny`'s illustrative numbers (§19); `Small`, `Standard`, and `EdgeServer` values are reasoned defaults to tune from benchmarks (and noted as such in the roadmap and module docs).

### 2. Updates (§106–115 — `update.rs` 11 tests, `rollout.rs` 4 tests, `transaction.rs` 10 tests)
- **Signed Manifest & Trust (`update.rs`)**: `UpdateManifest` is verified against `TrustedReleaseKeys` before anything is trusted. Key rotation is supported, and any tampering returns a single non-revealing error.
- **Downgrade & Schema Checks (`update.rs`)**: A validly signed older release is refused as an update (blocking downgrade attacks). Target triple (`TargetTriple`) and database schema checks apply; rollback is allowed only if the previous release can still open the database.
- **Streaming Digest Verification (`update.rs`)**: `ArtifactHasher` hashes the update artifact in a stream (BLAKE3) and compares it to the signed digest.
- **Rollback-Safe Transactions (`transaction.rs`)**: `UpdateTransaction` gives a new release `MAX_UNCONFIRMED_BOOTS` (3) boots to confirm health. The boot count is persisted via `UpdateStore` *before* the release runs, so a crash loop ends in `BootDecision::RollBack`. A failed release is recorded in `last_failed` and not retried automatically.
- **Staged Rollout & Emergency Mode (`rollout.rs`, `update.rs`)**: `RolloutPlan` assigns nodes to `Canary`, `SmallBatch`, and `Full` stages via a stable BLAKE3 hash of node ID and release digest. Emergency mode defers routine updates but never a signed `security_critical` one.
- **Spec Extensions (both covered by the signature)**:
  - `max_schema` — upper database schema bound needed to decide rollback safety (§112).
  - `security_critical` — signed flag allowing emergency-mode override (§115) without trusting unsigned metadata.

---

## Known Gaps / Open Items

- **Deployment & OS concerns**: Packaging (§99–105), A/B partitions (§108), and secure boot (§123) remain deployment concerns outside this crate.
- **Benchmark tuning**: Non-`Tiny` profile budgets are reasoned defaults and need hardware benchmark tuning.
- **Remaining spec sections**: Sections outside §3, §13–23, and §106–115 have not yet been reconciled against the codebase.
