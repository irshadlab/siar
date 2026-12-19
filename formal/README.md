# Formal verification scope

Three tools, three jobs. Using the heaviest one only where its cost is justified is the point.

| Tool | Proves | Cost | Where |
|---|---|---|---|
| `cryptaudit` | absence of known misuse *patterns* (secrets in `Debug`, `==` on MACs, ...) | seconds, no annotations | every crypto crate, CI gate |
| **Kani** | properties over **all inputs** of a small function, in ordinary Rust | minutes, `#[kani::proof]` harness | arithmetic kernels (below) |
| **hax** | functional correctness / protocol invariants in F\* or Rocq, extracted from Rust | days per kernel, needs a verification-friendly subset | **only** the two boundaries below |

## Kani: already in tree
* `siar-crypto/src/verification.rs`: epoch advance (monotone, no wrap), nonce derivation
  (injective; refuses epochs > u32::MAX), replay window (total over u64; retention matches verdict).
* `siar-identity-multidevice/src/linking_invariants.rs`: certificate only from `Approved`,
  terminal states terminal, no self-loops.
* Not applicable yet: *Merkle consistency proofs* (no Merkle tree exists in the workspace; blob
  manifest §78 is explicitly deferred) and *bounded state ratchets* (messaging uses a static
  AEAD session; the MLS ratchet is OpenMLS's). Add harnesses when those land.

## hax: reserved for exactly these
1. **Pairing/linking handshake**: `LinkingState::advance`, `DeviceLinkInvite` expiry + one-time
   use, and the transcript the two devices sign. Property: *a device certificate is issued only for
   an invite that was unexpired, unused, and approved by a device holding link capability.*
   `linking_state_machine.rs` is already pure and dependency-free; it is the extraction target.
2. **Multi-device identity sync**: the reconciliation merge in `reconciliation.rs`. Properties:
   merge is commutative/associative/idempotent (convergence), and a revoked device never
   becomes active again through a merge.

Everything else stays on Kani + tests + fuzzing. hax needs the F\* toolchain and a restricted
Rust subset (no trait objects/most iterators), so extraction should start from a `no_std`-style
kernel crate that these modules re-export, not from the full crates.
