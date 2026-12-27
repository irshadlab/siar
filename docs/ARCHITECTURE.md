# SIAR Architecture & Workspace Crate Map

> Back to [README](../README.md) · [Documentation Hub](README.md) · [Roadmap](../ROADMAP.md)

Detailed architectural design rules, five-layer stack, subsystem breakdowns, and the full map of all **66 domain crates** and **6 applications**.

---

## Core Design Rules

SIAR enforces immutable foundational invariants derived directly from the [`sys-arch/`](../sys-arch/) specification corpus across every crate in the workspace:

<details>
<summary><strong>Expand Core Design Rules Table</strong></summary>

These rules appear directly in the sys-arch specifications and govern every crate in the workspace:

| Rule | Specification Source |
| :--- | :--- |
| Feature code must never implement transport selection | `sys-arch/03` §2 |
| The daemon owns durable state; UI is a client of the runtime | `sys-arch/16` §1 |
| Transport security protects the path; application E2EE protects the conversation regardless of path | `sys-arch/28` §1 |
| A person is an account, not a device — routing must address accounts, not device keys | `sys-arch/02` §2 |
| DTN is not Bluetooth forwarding logic or emergency-only forwarding — it is a transport-neutral persistence layer | `sys-arch/06` §2 |
| Protocol extensions are a versioned capability architecture, not a dynamic plugin system for arbitrary untrusted code | `sys-arch/01` §2 |
| SIAR must treat anonymity as an explicit routing/security property, not a side effect of encryption | `sys-arch/34` §1 |
| The call is a logical secure session; network paths, codecs, devices, and surfaces are replaceable implementation resources inside that session | `sys-arch/29` §1 |

</details>

---

## Specification Governance: sys-arch for Core, ui-ux for UI

All engineering and implementation in SIAR follows a dual-specification authority model (note: the individual `sys-arch/` and `ui-ux/` markdown files are **not checked into this working tree**; Core Specs 01–33 are archived in `sys-arch-01-33.tar.gz`, UI/UX specs in `ui-ux.tar.gz`, and active implementation records live in [`docs/implementation/`](implementation/README.md)):
- 📐 **Core Engine, Protocols & Daemons**: Governed by `sys-arch/` (archived).
- 🎨 **Frontends, UI/UX & State Machines**: Governed by `ui-ux/` (archived).
- 🔒 **Core Invariant**: The daemon owns all durable state; UI is strictly a decoupled client of runtime and never owns transport or crypto state.

<details>
<summary><strong>Expand Governance Architecture & Specification Chapters</strong></summary>

```
┌──────────────────────────────────────────────────────────────────────────────────────────────────────────┐
│                                   SIAR SPECIFICATION GOVERNANCE ARCHITECTURE                            │
├────────────────────────────────────────────────────┬─────────────────────────────────────────────────────┤
│ 📐 Core Engine, Protocols & Daemons: sys-arch/     │ 🎨 Frontends, UI/UX & State Machines: ui-ux/        │
├────────────────────────────────────────────────────┼─────────────────────────────────────────────────────┤
│ • Authority Corpus: sys-arch/ (50 Specs in-tree)   │ • Authority Corpus: ui-ux/ (27 Specifications)      │
│   - Parts 01–33: Core Mesh, Local-First Engine,    │   - ui-ux-01..03: App Shells & Platform Navigation  │
│     DTN, Multi-Transport, Security & Codecs        │   - ui-ux-04..06: Timelines, Composer & Attachments │
│   - Parts 34+: Anonymous Mixnet, Private           │   - ui-ux-07..10: Realtime Calls, Groups & Files    │
│     Mailboxes, Cloud Ecosystem & Resilient Ops     │   - ui-ux-11..17: Security Center, SOS & Pairing    │
│                                                    │   - ui-ux-18..27: Tokens, Motion, A11y & Gates      │
│ • Target Codebases:                                │ • Target Codebases:                                 │
│   - Pure-Rust domain crates: crates/siar-* (66)    │   - apps/desktop (Slint 1.19.1 Native Desktop GUI)     │
│   - apps/emergency-node (Headless Solar Daemon)    │   - apps/android (Jetpack Compose + JNI UI layer)   │
│   - apps/cli (Interactive Terminal & Diagnostics)  │   - crates/siar-ui-state / siar-ui-slint            │
│ • Core Invariants:                                 │ • UI Invariants:                                    │
│   - Zero external infrastructure dependency        │   - UI is strictly a decoupled client of runtime    │
│   - Feature code never implements transport choice │   - UI never owns durable transport or crypto state │
│   - Pure Rust, memory-safe, panic-free paths       │   - Reactive state machines isolate UI from events  │
└────────────────────────────────────────────────────┴─────────────────────────────────────────────────────┘
```

### 1. Core Development Follows `sys-arch/`
All backend runtime engines, protocol framing, cryptographic handshakes, transport drivers, and storage subsystems must strictly follow the **[`sys-arch/`](../sys-arch/)** specification corpus:
- **Wire Protocols & Handshakes**: Binary wire framing, extension negotiation, and capability schemas follow [`sys-arch/01`](../sys-arch/01-protocol-extension-system-architecture.md) and [`sys-arch/07`](../sys-arch/07-capability-negotiation-architecture.md).
- **Identity & Cryptography**: Root Ed25519 account sovereignty, device certificates, OpenMLS trees, and SAS out-of-band verification follow [`sys-arch/02`](../sys-arch/02-multi-device-identity-architecture.md) and [`sys-arch/28`](../sys-arch/28-production-security-e2ee-key-management-privacy-architecture.md).
- **Transport & Multi-Metric Routing**: Candidate discovery, link-state scoring, adaptive transport selection, and battery-aware scheduling follow [`sys-arch/03`](../sys-arch/03-transport-routing-policy-engine-architecture.md) and [`sys-arch/13`](../sys-arch/13-battery-aware-scheduling-architecture.md).
- **DTN & Emergency Survivability**: Delay-tolerant bundle store-carry-forward and life-safety priority queues follow [`sys-arch/06`](../sys-arch/06-dtn-store-carry-forward-architecture.md) and [`sys-arch/17`](../sys-arch/17-emergency-priority-classes-architecture.md).
- **Daemon Lifecycle & Headless Services**: Headless unattended operation, crash recovery, and WAL replay follow [`sys-arch/09`](../sys-arch/09-crash-recovery-architecture.md), [`sys-arch/16`](../sys-arch/16-daemon-headless-runtime-architecture.md), and [`sys-arch/20`](../sys-arch/20-embedded-linux-node-architecture.md).

### 2. User Interface Development Follows `ui-ux/`
All user-facing graphical applications, mobile experiences, layout systems, visual states, and reactive UI state machines must strictly follow the **[`ui-ux/`](../ui-ux/)** specification corpus:
- **Application Shells & Navigation**: Multi-pane desktop navigation, mobile tab bars, window state restoration, and back-stack handling follow [`ui-ux-01`](../ui-ux/ui-ux-01-product-foundation-cross-platform-interaction-architecture.md), [`ui-ux-02`](../ui-ux/ui-ux-02-desktop-dioxus-app-shell-navigation-window-architecture.md) (implemented natively in Slint via [`siar-ui-slint`](../crates/siar-ui-slint)), and [`ui-ux-03`](../ui-ux/ui-ux-03-android-jetpack-compose-app-shell-navigation-lifecycle-architecture.md).
- **Conversations & Message Timeline**: Message bubbles, delivery checkmarks (Pending, DTN Relayed, Delivered, Read), media carousels, and composer attachments follow [`ui-ux-04`](../ui-ux/ui-ux-04-conversation-list-inbox-architecture.md), [`ui-ux-05`](../ui-ux/ui-ux-05-conversation-message-timeline-architecture.md), and [`ui-ux-06`](../ui-ux/ui-ux-06-message-composer-attachments-voice-notes-drafts-architecture.md).
- **Security Center & Trust Flows**: Cryptographic identity management, key rotation warnings, device revocation ceremonies, recovery phrase verification, and SAS visual comparisons follow [`ui-ux-15`](../ui-ux/ui-ux-15-security-center-devices-keys-recovery-architecture.md).
- **Emergency SOS & Offline Degraded States**: High-contrast offline mesh indicators, zero-connection SOS banners, transport fallback indicators, and battery-saver modes follow [`ui-ux-17`](../ui-ux/ui-ux-17-emergency-sos-offline-mesh-architecture.md) and [`ui-ux-24`](../ui-ux/ui-ux-24-error-loading-empty-offline-degraded-state-architecture.md).
- **Design Tokens, Typography & Inclusive Access**: Color tokens, typography scales, touch targets, screen reader semantic labels, and motion curves follow [`ui-ux-21`](../ui-ux/ui-ux-21-accessibility-inclusive-interaction-architecture%20.md) and [`ui-ux-22`](../ui-ux/ui-ux-22-design-system-tokens-typography-icons-motion-architecture.md).

### 3. Core-to-UI Separation Invariant
In accordance with [`sys-arch/16`](../sys-arch/16-daemon-headless-runtime-architecture.md) and [`ui-ux-01`](../ui-ux/ui-ux-01-product-foundation-cross-platform-interaction-architecture.md):
1. **The Daemon Owns State**: The pure-Rust core runtime manages durable database storage, active network sockets, cryptographic ratchet states, and routing decisions.
2. **The UI is a Stateless Client**: Frontend applications (`apps/desktop`, `apps/android`) observe reactive state streams exposed by [`siar-ui-state`](../crates/siar-ui-state) and emit user intent commands.
3. **No Direct Socket or Crypto Manipulation in UI**: UI code must never open raw network sockets, attempt ad-hoc cryptographic operations, or implement private transport failover logic.

</details>

---

## Architecture: Five Layers

SIAR is structured into five distinct, decoupled architectural layers ensuring complete isolation from raw physical radio drivers up to frontend application shells:
1. **Layer 5: Applications & UI/UX** (`apps/desktop`, `apps/android`, `apps/daemon`, `apps/emergency-node`, `apps/cli`, `apps/root-ceremony`)
2. **Layer 4: High-Level Services & Decoupled App Core** (`siar-app-core`, `siar-ui-model`, `siar-ui-state`, `siar-ui-slint`, `siar-ui-sync`, `siar-admin`, `siar-messaging`, `siar-calls`, `siar-files`, `siar-dtn-bundle-service`)
3. **Layer 3: Routing, Policy, Power & DTN Engine** (`siar-routing-policy`, `siar-power`, `siar-connectivity`, `siar-dtn-bundle`, `siar-emergency`, `siar-emergency-service`)
4. **Layer 2: Storage, Crypto, Runtime & Reliability** (`siar-crypto`, `siar-crypto-mls`, `siar-crypto-advanced`, `siar-abuse`, `siar-storage`, `siar-runtime`, `siar-backup`, `siar-blob-manifest`, `siar-resource-limits`, `siar-crash-recovery`, `siar-event-log`)
5. **Layer 1: Transport & Wire Protocols** (`siar-protocol`, `siar-protocol-ext`, `siar-capability`, `siar-transport`, `siar-transport-*`)

<details>
<summary><strong>Expand Five Layers Architectural Diagram</strong></summary>

```
+---------------------------------------------------------------------------------------+
|                                5. Applications & UI/UX                                |
|  - apps/android (Jetpack Compose + JNI)   - apps/desktop (Slint 1.19.1 Native GUI Shell)|
|  - apps/daemon (Headless Core Daemon)     - apps/emergency-node (Solar Repeater Node) |
|  - apps/cli (siar Daemon CLI Client)      - apps/root-ceremony (siar-root FROST DKG)  |
+---------------------------------------------------------------------------------------+
|                       4. High-Level Services & Decoupled App Core                     |
|  - siar-app-core (Decoupled Core Facade)  - siar-ui-model (Renderer-Free StateHub)    |
|  - siar-ui-state (FSM State Machines)     - siar-ui-slint (Slint 1.19.1 View Library)   |
|  - siar-ui-sync (Snapshot+Delta Sync)     - siar-admin (Authenticated Remote Admin)   |
|  - siar-messaging (Message & Group Engine)- siar-calls (Realtime AV1 / Opus Sessions) |
|  - siar-identity-multidevice (Certs, SAS) - siar-files (Blob Transfer Service)        |
|  - siar-dtn-bundle-service (DTN Sync)     - siar-file-transfer-service (Swarm Blobs)  |
+---------------------------------------------------------------------------------------+
|                       3. Routing, Policy, Power & DTN Engine                          |
|  - siar-routing-policy (Multi-Metric)     - siar-power (Battery & Thermal Throttle)   |
|  - siar-connectivity (Link State Probes)  - siar-dtn-bundle (Spray-and-Wait Forward)  |
|  - siar-emergency (Priority Classes P0–P4)- siar-emergency-service (SOS Beacons)      |
+---------------------------------------------------------------------------------------+
|                      2. Storage, Crypto, Runtime & Reliability                        |
|  - siar-crypto (Ed25519/X25519 AEAD)      - siar-crypto-mls (RFC 9420 & 1:1 Pairwise) |
|  - siar-crypto-advanced (FROST, ML-DSA)   - siar-abuse (Ingress Gate & Quotas)        |
|  - siar-storage (Stoolap Relational SQL)  - siar-runtime (Supervisor, IPC & Audit Log)|
|  - siar-backup (Argon2id Encrypted Backup)- siar-blob-manifest (BLAKE3 Merkle DAG)    |
|  - siar-resource-limits (Backpressure)    - siar-crash-recovery (WAL & Checkpoints)   |
|  - siar-event-log (Monotonic Sequence Log)- siar-startup-recovery (Consistency Fix)   |
+---------------------------------------------------------------------------------------+
|                              1. Transport & Wire Protocols                            |
|  - siar-protocol (Postcard Wire Codec)    - siar-protocol-ext (CapNeg & Scheduler)    |
|  - siar-capability (2-Phase Confirmation) - siar-transport (Pooled Connection Socket) |
|  - siar-transport-ble / -ble-android      - siar-transport-bluetooth-classic (RFCOMM) |
|  - siar-transport-wifi-direct (P2P)       - siar-transport-wifi-aware (NAN Proximity) |
+---------------------------------------------------------------------------------------+
```

</details>

---

## Transport & Routing Policy Engine

*Specification: [`sys-arch/03`](../sys-arch/03-transport-routing-policy-engine-architecture.md) · Crate: [`siar-routing-policy`](../crates/siar-routing-policy)*

Rather than hardcoding transport selection, applications publish **`DeliveryRequirements`** (priority, latency ceiling, battery limit). The policy engine dynamically evaluates candidate links and shifts between operational modes:

| Mode | Available Networks | Delivery Mechanism |
| :--- | :--- | :--- |
| **Connected Online** | Internet / LAN / Wi-Fi | Iroh QUIC, direct end-to-end streams |
| **Local Tactical Mesh** | Wi-Fi Direct, Wi-Fi Aware, LAN | Hop-by-hop mesh forwarding (sub-10 ms) |
| **Air-Gapped / Off-Grid** | BLE GATT, Bluetooth Classic | Physical mule DTN with Spray-and-Wait |

<details>
<summary><strong>Expand Routing Policy Engine Pipeline & Profiles</strong></summary>

The platform is **designed** to support all of the following physical paths simultaneously (currently, `iroh` QUIC over Internet/LAN is the primary working end-to-end transport; the local radio crates below are pure-logic framing or Android JNI boundaries/lifecycle reporters that still require app-level wiring and real multi-device hardware verification):

```
Iroh QUIC (direct / relay)   Wi-Fi Direct (P2P)
Local LAN (multicast)        Wi-Fi Aware (NAN)
Bluetooth Classic (RFCOMM)   Bluetooth LE (GATT)
DTN / store-carry-forward    future transports
```

Rather than letting application code pick a transport, each operation publishes **`DeliveryRequirements`** (priority class, deadline, bandwidth floor, metered/roaming policy, relay allowance, DTN opt-in). The routing policy engine:

1. Resolves candidate paths for the destination account across all of its devices.
2. Scores each candidate with a **multi-metric weighted formula** (RTT, bandwidth, setup cost, stability, energy cost, congestion, candidate state).
3. Applies hard constraint elimination (metered, roaming, background restriction, scope, revoked device, deadline).
4. Applies layered policy checks (system → application → user → operation → network context).
5. Returns a `RoutePlan` (`Direct` / `Redundant` / `Hedged` / `Dtn`) with per-device routing for multi-device accounts.

Policy profiles include: `RealTime`, `Interactive`, `Bulk`, `Background`, `Emergency`, `LowPower`, `OffGrid`. The engine also enforces stickiness hysteresis to prevent oscillation under measurement jitter.

</details>

---

## Multi-Device Identity & Trust

*Specification: [`sys-arch/02`](../sys-arch/02-multi-device-identity-architecture.md) · Crates: [`siar-identity-multidevice`](../crates/siar-identity-multidevice), [`siar-crypto-advanced`](../crates/siar-crypto-advanced) · App: [`apps/root-ceremony`](../apps/root-ceremony)*

A person is an **Account**, not a device. All devices belonging to a user share the exact same canonical **Account ID**, while each physical hardware device generates an independent **Device ID**, cryptographic key pairs (Ed25519/X25519), and unique peer tickets.

<details>
<summary><strong>Expand Multi-Device Trust Hierarchy, Device Linking & FROST Ceremonies</strong></summary>

SIAR distinguishes five identity layers:

```
Account Identity  →  Device Identity  →  Transport Identity  →  Session Identity  →  Application Profile
```

Each device generates an independent Ed25519 key pair and obtains a **`DeviceCertificate`** signed by the account's root authority. The trust model supports:

- **Mutual Device Linking Ceremony**: Fresh devices link to an existing account via one-time pairing codes (`siar link-offer`, `siar link-join`, `siar link-pending`, `siar link-approve`). An 80-bit single-use pairing code (5-minute expiration, 5-failure lockout) securely routes the join request. Approval signs a `DeviceCertificate` with the account root key, persisting linked devices locally (`linked_devices.bin`).
- **FROST Threshold Root Ceremonies** (`siar-root`, RFC 9591): Supports multi-party Distributed Key Generation (DKG) and threshold signing (`dkg1/2/3`, `sign1/2`, `aggregate`, `verify`). An account root authority can be sharded across M-of-N operators/nodes so no single hardware compromise exposes root sovereignty.
- **Multiple active devices** (phone, laptop, headless node, secondary phone).
- **Independent per-device keys** with device-specific transport addresses derived via domain-separated KDF (`DeviceIdentity::derive_secret`).
- **Monotonic revocation** — a revoked device cannot forge retroactive authority.
- **SAS (Short Authentication String) out-of-band verification** for secure peer contact verification (60-digit numeric safety fingerprint, persistent `device=<key>` pinning, key change alerts).
- **Per-device capability sets** — a headless relay or DTN repeater advertises only its valid forwarding capabilities.
- **Account recovery** with encrypted key backups (`siar-backup`) and import validation before any local state is touched.
- **Algorithm agility (designed / partially implemented)** — Ed25519 is the core identity scheme; hybrid ML-DSA-65 (`ml-dsa` 0.1, unaudited) and FROST (`frost-ed25519` 3.0) exist in `siar-crypto-advanced` as experimental/unaudited building blocks.

</details>

---

## End-to-End Security & Ingress Abuse Resistance

*Specification: [`sys-arch/28`](../sys-arch/28-production-security-e2ee-key-management-privacy-architecture.md) · Crates: [`siar-crypto`](../crates/siar-crypto), [`siar-crypto-mls`](../crates/siar-crypto-mls), [`siar-abuse`](../crates/siar-abuse)*

SIAR enforces a strict zero-trust model: all conversation payloads are end-to-end encrypted using MLS (RFC 9420) and authenticated device sessions (Ed25519 + X25519 + ChaCha20-Poly1305). Intermediate relay nodes, DTN carriers, and physical mules never hold decryption keys.

<details>
<summary><strong>Expand Layered Threat Model, OpenMLS Pairwise & Ingress Abuse Resistance</strong></summary>

```
Application E2EE (OpenMLS RFC 9420 & 1:1 Pairwise Post-Quantum)
      ↓
Conversation / Group Security (OpenMLS tree ratchet, WelcomeBundle v2, CommitBundle)
      ↓
Authenticated Device Sessions (Ed25519 + X25519 / ALPN messenger/msg/1)
      ↓
Ingress Abuse Gate (siar-abuse: cheap-validation-first, rate-limiting & quotas)
      ↓
Iroh / QUIC Transport Security
      ↓
Internet / LAN / BLE / Relay / DTN
```

**Threat model**: any relay server, DTN carrier, public network, nearby Bluetooth peer, server database, third-party plugin, external FFI caller, stolen device, or old backup can be hostile or compromised. The design trusts only: the current unlocked local device, explicitly authorized devices, verified contacts, and explicit organization/authority keys.

Required security properties:
- **1:1 Pairwise OpenMLS with Post-Quantum Protection *(implemented, opt-in — default migration open per `ROADMAP.md`)*:** 1:1 direct sessions can upgrade to two-member OpenMLS groups (`siar-crypto-mls::pairwise`) with alternating commit turns for DTN tolerance. Migrating the default messaging path to OpenMLS pairwise is still open work.
- **Group Security & Roster Sync *(implemented, in-tree tested)*:** OpenMLS group state persists locally via `siar-storage` (`GroupService::new_persistent`). `WelcomeBundle` v2 distributes member transport addresses across joins, and `CommitBundle` applies atomic roster updates. Note: group message history reload after restart is not yet implemented (`ROADMAP.md`).
- **Ingress Abuse Gate (`siar-abuse::Gate`) *(implemented, limits untuned)*:** Protects the core receive loop (`siar-messaging::IngressGuard`) and headless relays (`apps/emergency-node`). Enforces a strict pipeline: cheap structural check → frame length → version check → blocklist filter → rate limiter → duplicate check → cryptographic authorization. Default production limits remain untuned for high-volume relays.
- **End-to-end confidentiality & forward secrecy**: Ciphertext is unreadable by relays, carriers, or infrastructure operators; compromise of today's keys does not expose past messages.
- **Metadata minimization**: Routing decisions carry no content; `RouteMetricEvent` has no peer-identity or IP fields by construction.

</details>

---

## DTN: Store-Carry-Forward

*Specification: [`sys-arch/06`](../sys-arch/06-dtn-store-carry-forward-architecture.md) · Crate: [`siar-dtn-bundle`](../crates/siar-dtn-bundle)*

Delay-Tolerant Networking (DTN) enables reliable communication across air-gapped zones and complete network blackouts by persisting encrypted bundles locally and forwarding them through physical peer encounters via Spray-and-Wait replication.

<details>
<summary><strong>Expand DTN Topology, Custody Receipts & Routing Details</strong></summary>

```
Alice (no Internet, no Wi-Fi, no direct Bluetooth to destination)
  ↓
Bob (physical mule — encounters Alice via BLE)
  ↓
Carol (physical mule — encounters Bob via Wi-Fi Direct)
  ↓
Gateway (encounters Carol, has Internet)
  ↓
Destination
```

The DTN subsystem persists payloads locally, carries them across time, and forwards them when useful connectivity appears. It is transport-neutral and supports:

- Text messages, delivery receipts, emergency SOS, authority alerts
- Small file metadata and selected file chunks
- Custom application events for ERP and third-party integrations

**Spray-and-Wait** replication (configurable `dtn_replication_budget`) limits network flooding while maximising delivery probability. Bundle custody receipts confirm when a mule has accepted responsibility for forwarding. The routing policy engine integrates DTN as a first-class `RouteStrategy::Dtn` outcome — fallback to DTN is a policy decision, not a last-resort hack.

</details>

---

## Realtime Calls & Media

*Specification: [`sys-arch/29`](../sys-arch/29-realtime-calls-media-session-protocol-architecture.md) · Crates: [`siar-call-*`](../crates/siar-call-core), [`siar-calls`](../crates/siar-calls), [`siar-media-*`](../crates/siar-media-core), [`siar-voice-message`](../crates/siar-voice-message)*

Calls in SIAR are **logical secure sessions** decoupled from physical network paths. Under the hood, audio/video sessions seamlessly hand off across transports (e.g., Wi-Fi Direct to Internet QUIC) without dropping the call.

<details>
<summary><strong>Expand Call Controller Architecture & Codec Pipelines</strong></summary>

```
siar-call-runtime (async driver loop, CallHandle, DesktopDevices)
    ├── siar-call-coordinator (sans-I/O bridge between controller & queues)
    │     ├── siar-call-core       (deterministic, I/O-free state machine)
    │     ├── siar-call-security   (signed ephemeral-DH handshake, per-stream keys, history)
    │     ├── siar-call-protocol   (call/1 bounded wire framing)
    │     └── siar-call-adapters   (TrustedAccountStore directory adapters)
    ├── siar-call-io          (QUIC ALPN call/1 CallLink / IrohCallLink)
    ├── siar-call-platform    (OS incoming-call UI, audio session & lifetime bridge)
    └── Media & Codec Stack
          ├── siar-media-camera         (desktop V4L2 mmap, MJPEG -> I420 capture)
          ├── siar-media-audio          (Opus + AEC / NS / AGC DSP pipeline)
          ├── siar-media-av1            (desktop dav1d AV1 decoder / rav1e encoder)
          ├── siar-media-hw / -platform (hardware-first CodecBackend registry)
          ├── siar-media-vaapi          (Linux VA-API via patched cros-libva 0.0.13)
          ├── siar-media-android        (Android MediaCodec zero-copy hardware surfaces)
          └── siar-voice-message        (SVM1 container; codec-free for daemon validation)
```

*Status: **Partial / in progress** — core call architecture crates and desktop codec wrappers exist in-tree; `ui-ux-07` Calls UI is still a stub, audio DSP is not yet wired into `siar-calls`, VA-API sessions are unimplemented, VideoToolbox/MediaFoundation are shells, and Android MediaCodec is untested on real device hardware.*

The call architecture is **designed** to support:
- **P2P signaling** without a signaling server — session control messages travel over the same Iroh/mesh transport as regular messages (`ALPN call/1`)
- **Deterministic sans-I/O core** — `siar-call-core` and `siar-call-coordinator` own no sockets, cameras, or threads, enabling virtual-clock testing under simulated networks
- **Multipath resilience *(planned / not yet live-verified)*** — once wired to live routing events, the session is intended to survive a path change via codec renegotiation instead of call termination
- **Hardware-first codec registry** — `siar-media-platform` tries OS-native hardware codecs first (`siar-media-vaapi` has driver **probe only, sessions not implemented**; `siar-media-videotoolbox` and `siar-media-mediafoundation` are **shell only**, never compiled/run on macOS/Windows), with software AV1 (`siar-media-av1` using `rav1e`/`dav1d` — `dav1d` is a C dependency) registered alongside
- **Desktop camera capture** — `siar-media-camera` captures Linux V4L2 frames (MJPEG decoded directly to Y/Cb/Cr planes via `zune-jpeg`, resized via `fast_image_resize`) and hands back the newest frame as I420 at the encoder's exact size and rate
- **Android hardware codec bridge (`siar-media-android`)** — JNI boundary exists (Kotlin drives `MediaCodec` directly), **not yet verified on Snapdragon/Dimensity/Exynos/Tensor hardware**
- **Desktop audio DSP (`siar-media-audio`)** — Opus (via `libopus` C FFI) + `cpal` I/O + DSP front-end (AEC/NS/AGC); **not yet wired into `siar-calls`, no listening test yet, Android AAudio/JNI glue not written, mobile CPU unmeasured**
- **Crash-safe call history** — encrypted-at-rest call records are written to durable storage before the session is confirmed torn down

</details>

---

## Daemon-Centric Runtime & State Synchronization

*Specifications: [`sys-arch/16`](../sys-arch/16-daemon-headless-runtime-architecture.md), [`sys-arch/20`](../sys-arch/20-embedded-linux-node-architecture.md) · Crates: [`siar-runtime`](../crates/siar-runtime), [`siar-ui-sync`](../crates/siar-ui-sync), [`siar-admin`](../crates/siar-admin) · Apps: [`apps/daemon`](../apps/daemon), [`apps/emergency-node`](../apps/emergency-node)*

SIAR enforces a strict **daemon-centric architecture**: **`siar-daemon` is the sole custodian of durable state** (active network sockets, Iroh QUIC identities, Stoolap relational databases, and OpenMLS ratchet stores). The desktop GUI (`apps/desktop`) and interactive CLI (`apps/cli` `siar`) are decoupled, thin clients communicating over local Unix domain sockets or Windows named pipes.

<details>
<summary><strong>Expand Daemon Architecture, State Sync, Remote Admin & Audit Logging</strong></summary>

```
┌─────────────────────────┐             ┌─────────────────────────┐
│ apps/desktop (Slint GUI)│             │  apps/cli (siar Client) │
└───────────┬─────────────┘             └────────────┬────────────┘
            │ Local IPC (siar-ui-sync)               │ Local IPC
            └────────────────────┬───────────────────┘
                                 ▼
┌─────────────────────────────────────────────────────────────────┐
│           siar-daemon (Headless Core Runtime Engine)            │
│  ├── siar-app-core (Decoupled Services, Messages, Contacts)     │
│  ├── siar-storage (Stoolap SQL volumes, WAL checkpoints)        │
│  ├── siar-crypto-mls (RFC 9420 SQLite MLS Group & 1:1 State)    │
│  ├── siar-routing-policy & siar-transport (Iroh QUIC / Radios)  │
│  ├── siar-power & siar-resource-limits (Duty-cycle, Throttling) │
│  ├── siar-runtime::audit_file (BLAKE3 Monotonic Hash Chain)     │
│  └── roles launcher (Supervised child daemons e.g. emergency)   │
└────────────────────────────────┬────────────────────────────────┘
                                 │
                 ┌───────────────┴───────────────┐
                 ▼                               ▼
     Physical Radio & P2P Mesh       Remote Admin: comm-admin/1
    (LAN, QUIC, BLE, Wi-Fi Direct)   (siar-admin authenticated)
```

Key runtime subsystems and operational design goals:
- **Domain-Level Reactive Sync (`siar-ui-sync`)**: Exchanges versioned, bounded, and idempotent snapshots and deltas (`SectionKey`: Core, Identity, Conversations, Contacts, Network, Power, Timelines, SecurityEvents, Groups, Invites, Devices, and Attachment Previews). UI crashes or restarts never lose connection state or corrupt the underlying database.
- **Node Enrolment & Provisioning (Part 16 §72–§76)**: Headless nodes bootstrap into an unprovisioned state running only `BootstrapListener`. Nodes enrol via signed `ProvisionPayload` bound to QR challenges (`siar-daemon ctl provision <file> <sig>`). Validated configurations trigger an exit-75 handoff into assigned `NodeRole`s (`relay-gateway`, `dtn-node`, `storage-node`, `organization-node`, `test-node`, `personal-device`).
- **Supervised Role Launcher (`apps/daemon/src/roles.rs`)**: Roles requiring DTN relaying autonomously launch `apps/emergency-node` as a supervised child binary with bounded restart policies and isolated identity files.
- **Remote Administration Plane (`crates/siar-admin`)**: Remote operators manage nodes over Iroh QUIC via ALPN `comm-admin/1` (`siar-daemon admin`). Enforces strict role-based access control (`Viewer < Operator < SecurityAdmin < Owner`) with token-bucket rate limiting. **No remote shell exists, and message content is never accessible over the admin plane.**
- **Live Backup & Staged Restore**: Create consistent encrypted backups (`ctl backup <abs-dir>`) while the daemon is actively serving. Restores (`ctl restore <abs-dir>`) stage into isolated directories and atomically verify integrity upon daemon restart.
- **Durable Hash-Chained Audit Log (`siar-runtime::audit_file`)**: Records all local and remote administrative actions in an append-only BLAKE3 cryptographic hash chain (`chain = blake3(previous_chain || body)`). Single-byte tampering or sequence gaps are immediately caught via `siar-daemon audit-verify <dir>`.

</details>

---

## Protocol Extensions & WASM

*Specifications: [`sys-arch/01`](../sys-arch/01-protocol-extension-system-architecture.md), [`sys-arch/22`](../sys-arch/22-wasm-compatible-components-architecture.md) · Crates: [`siar-protocol-ext`](../crates/siar-protocol-ext), [`siar-capability`](../crates/siar-capability)*

SIAR uses a **versioned capability architecture** with two-phase negotiation and weighted fair queuing, ensuring high-priority emergency packets are never blocked by heavy background file transfers.

<details>
<summary><strong>Expand Capability Negotiation & WASM Component Sandboxing</strong></summary>

```
Communication Session
    │
    ├── Core Control Protocol (always present)
    │
    └── Extension Negotiation (per-peer capability set)
          ├── messaging/1
          ├── files/1
          ├── dtn/1
          ├── emergency/1
          ├── calls/1
          └── custom-app/1  (third-party or ERP extensions)
```

Two-phase capability confirmation (`NegotiationHash` + `HandshakeNonce`) ensures peers agree on extension support before sending extension frames. `FairScheduler` and `BoundedQueue` in `siar-protocol-ext` enforce weighted-fair scheduling and backpressure across all extensions — a slow file transfer cannot starve an emergency SOS.

WASM-compatible components ([`sys-arch/22`](../sys-arch/22-wasm-compatible-components-architecture.md)) enable portable execution of selected logic (custom protocol handlers, routing filters, ERP integrations) across desktop, server, embedded Linux, and browser-compatible environments — while the native Rust core retains ownership of networking, hardware codecs, secure key stores, and daemon lifecycle.

</details>

---

## Anonymity Transport Plane & Relay Mailboxes

*Specification: [`sys-arch/34`](../sys-arch/34-mixnet-loopix-sphinx-nym-high-anonymity-transport-architecture.md) · Crates: [`siar-crypto-advanced`](../crates/siar-crypto-advanced), [`siar-messaging`](../crates/siar-messaging)*

An independent, additive **High-Anonymity Transport Plane** based on mixnet principles (Loopix/Sphinx) and anonymous relay mailboxes provides cryptographic resistance against network timing and metadata traffic analysis.

<details>
<summary><strong>Expand Sphinx Packet Encapsulation, Anonymous Mailboxes & BBS+ Credentials</strong></summary>

SIAR's physical and direct transports optimize for reachability, latency, bandwidth, reliability, and offline operation. Here is the honest status of the anonymity primitives:

- **Anonymous Single-Use Token Mailboxes *(written / in-tree)*:** Asynchronous deposit and collection of encrypted bundles at intermediary relays (`apps/emergency-node`) without disclosing sender or recipient identities (`siar send-anon` and `siar check-mailbox-anon`).
- **Scheduled Mailbox Polling *(written / in-tree)*:** `siar-daemon` supports scheduled background mailbox polling (`[mailbox] relays = [...]`), power-gated by `siar-power` to defer polls under critical battery or thermal constraints.
- **Anonymous BBS+ Relay Passes (`siar-crypto-advanced::bbs_relay`) *(experimental, unaudited)*:** Uses upstream `zkryptium` 0.9.0 (IETF BBS draft-14; vendored patch removed). **No independent security audit of `zkryptium` was found**; treat as experimental.
- **Sphinx packet encapsulation / Loopix Poisson mixnet / Nym integration *(planned / future design only — NOT written in this tree)*:** No Sphinx, Loopix, Poisson cover-traffic, or `nym-sdk` implementation exists in `crates/` or `apps/` yet. See the [Strategic Phased Roadmap](#strategic-phased-roadmap-technical-hardening-2026--nym-mixnet-2027) below.
- **Strict downgrade prevention *(design rule)*:** Anonymity is intended to be treated as an explicit policy constraint evaluated by `siar-routing-policy`.

</details>

---

## Workspace Crate Map (66 Domain Crates & 6 Applications)

SIAR is structured as a modular Rust cargo workspace comprising **66 domain/infrastructure crates**, **6 standalone application targets**, 2 Android JNI runtime bridges, repo automation (`xtask`), and fuzz testing harnesses:

<details>
<summary><strong>Expand Complete Workspace Crate Tree & Domain Directory Map</strong></summary>

```text
siar/
├── apps/
│   ├── android/                          # Android Native App & JNI Bridges
│   │   ├── app/                          # Jetpack Compose UI (Chat, Groups, Settings, Radar)
│   │   ├── messaging-jni/                # Rust JNI cdylib surface (siar-android-messaging)
│   │   ├── rust-jni-glue/                # Shared JNI glue, memory safety, and JVM callbacks
│   │   └── build-native.sh               # Multi-ABI cargo-ndk build automation script
│   ├── cli/                              # Thin CLI client for siar-daemon (`siar`)
│   ├── daemon/                           # Headless Core Daemon, IPC & Remote Admin (`siar-daemon`)
│   ├── desktop/                          # Native Desktop GUI Shell (`siar-desktop` Slint 1.19.1)
│   ├── emergency-node/                   # Headless Emergency DTN Relay & Booster Daemon
│   └── root-ceremony/                    # FROST Threshold Root-Key Ceremony CLI (`siar-root`)
├── crates/
│   ├── [Core Domain, Identity & Advanced Cryptography]
│   │   ├── siar-domain/                  # Core entities: AccountId, DeviceId, Ticket, SafetyFingerprint
│   │   ├── siar-crypto/                  # Ed25519, X25519, ChaCha20-Poly1305, zeroize primitives
│   │   ├── siar-crypto-mls/              # IETF MLS (RFC 9420) & 1:1 pairwise post-quantum hybrid engine
│   │   ├── siar-crypto-advanced/         # FROST (RFC 9591), hybrid ML-DSA-65, BLS audit, BBS+ relay passes
│   │   ├── siar-identity-multidevice/    # Multi-device authority, device certs, trust store, SAS pairing
│   │   └── siar-identity-audit-recorder/ # Monotonic append-only audit trail for identity lifecycle & revocations
│   ├── [Protocols, Capability & Abuse Resistance]
│   │   ├── siar-protocol/                # Wire envelopes, Postcard binary codec, frame types
│   │   ├── siar-protocol-ext/            # Extensible protocol engine: FairScheduler, BoundedQueue, health
│   │   ├── siar-capability/              # Two-phase capability negotiation & codec matrices
│   │   └── siar-abuse/                   # Ingress admission gate, token-bucket quotas, stranger spend limits
│   ├── [Mesh Routing, Policy, Power & Dynamic Connectivity]
│   │   ├── siar-routing-policy/          # Multi-metric candidate scoring, hysteresis, decide_route
│   │   ├── siar-power/                   # Part 13: Battery-aware scheduling, sysfs tracker & thermal policy
│   │   └── siar-connectivity/            # Cross-transport state engine, connection pooling & link probes
│   ├── [Multi-Transport Physical Sockets]
│   │   ├── siar-transport/               # Transport manager, pooled socket multiplexer & lifecycle
│   │   ├── siar-transport-ble/           # Linux/cross-platform Bluetooth Low Energy (L2CAP CoC) driver
│   │   ├── siar-transport-ble-android/   # Android native Bluetooth Low Energy transport driver
│   │   ├── siar-transport-bluetooth-classic/ # High-throughput RFCOMM Bluetooth Classic transport
│   │   ├── siar-transport-wifi-direct/   # High-bandwidth Wi-Fi Direct P2P ad-hoc transport
│   │   └── siar-transport-wifi-aware/    # Wi-Fi Aware (NAN — Neighbor Awareness Networking) transport
│   ├── [DTN, Emergency Priority & Life-Safety Services]
│   │   ├── siar-dtn-bundle/              # Bundle framing, custody receipts & Spray-and-Wait forwarding
│   │   ├── siar-dtn-bundle-service/      # Background daemon service orchestrating DTN bundle sync
│   │   ├── siar-emergency/               # 5-tier priority class queuing (P0 Life-Safety to P4 Bulk)
│   │   └── siar-emergency-service/       # Autonomous SOS beacon broadcaster & triage packet engine
│   ├── [Storage, Blobs, Event Logging & Reliability]
│   │   ├── siar-storage/                 # Pure-Rust Stoolap embedded relational SQL (Messages, Outbox)
│   │   ├── siar-runtime/                 # Part 16: Daemon runtime, supervisor, Unix IPC, hash-chained audit, cursor & admin gate
│   │   ├── siar-embedded/                # Part 20: Embedded node profiles, signed updates, rollout cohorts & trial-boot rollback
│   │   ├── siar-admin/                   # Part 16: Remote node administration plane (Iroh comm-admin/1)
│   │   ├── siar-backup/                  # Part 33: Argon2id + XChaCha20-Poly1305 backup & InstanceLock
│   │   ├── siar-event-log/               # Monotonic append-only event log & causal gap detection
│   │   ├── siar-event-notify/            # Internal reactive pub-sub event notification dispatcher
│   │   ├── siar-event-registry/          # Global schema registry of system events and audit subscribers
│   │   ├── siar-blob-manifest/           # SIMD BLAKE3 Merkle DAG blob chunking & AEAD encryption
│   │   ├── siar-file-transfer-service/   # Peer-assisted swarm blob chunk distribution coordinator
│   │   ├── siar-files/                   # High-level file transfer service, chunked AEAD v2, stream-to-many
│   │   ├── siar-resource-limits/         # Token-bucket backpressure, ring buffers & queue drop policies
│   │   ├── siar-crash-recovery/          # WAL recovery, transactional checkpoints & corrupt state isolation
│   │   ├── siar-startup-recovery/        # Cold-boot consistency verification & orphaned ticket repair
│   │   └── siar-remote-ingestion/        # Ingestion gateway for external telemetry and bridge adapters
│   ├── [Messaging Orchestration, App Core & UI State Synchronization]
│   │   ├── siar-messaging/               # MessageService, GroupService, Ticket manager, IngressGuard
│   │   ├── siar-app-core/                # Headless application core: drains AppCommands, owns services (0 GUI)
│   │   ├── siar-ui-model/                # Renderer-independent UI state slices (`Slices`) and StateHub
│   │   ├── siar-ui-state/                # Framework-agnostic UI state machines & Security Center
│   │   ├── siar-ui-sync/                 # Domain snapshot+delta sync across IPC (daemon <-> UI client)
│   │   └── siar-ui-slint/                # Slint 1.19.1 UI component library, semantic Theme tokens & shell
│   ├── [Realtime Media, Voice & Hardware Codecs]
│   │   ├── siar-media-core/              # Media traits, raw video/audio buffers, sample clocks
│   │   ├── siar-media-audio/             # Pure-Rust lock-free audio DSP (Opus, AEC, NS, AGC, <10ms latency)
│   │   ├── siar-media-av1/               # Desktop dav1d AV1 decoder / rav1e encoder (frame-delay fixed)
│   │   ├── siar-media-camera/            # Desktop V4L2 mmap capture (MJPEG -> I420, zune-jpeg, desktop-only)
│   │   ├── siar-media-hw/                # Platform-neutral hardware video codec abstraction (CodecBackend)
│   │   ├── siar-media-vaapi/             # Linux VA-API backend (cros-libva 0.0.13 patched for libva >= 1.23)
│   │   ├── siar-media-videotoolbox/      # macOS VideoToolbox hardware codec backend (shell only)
│   │   ├── siar-media-mediafoundation/   # Windows Media Foundation hardware codec backend (shell only)
│   │   ├── siar-media-platform/          # OS codec registry selector (hardware-first)
│   │   ├── siar-media-android/           # Android MediaCodec hardware surface zero-copy pipeline
│   │   ├── siar-media-image/             # Image processing, format transcoding & responsive thumbnails
│   │   └── siar-voice-message/           # SVM1 voice-message container (Part 26; codec-free, daemon-safe)
│   ├── [Realtime P2P Calls (Part 29)]
│   │   ├── siar-calls/                   # High-level realtime P2P media call session integration
│   │   ├── siar-call-protocol/           # call/1 wire framing with bounded decoding for untrusted peers
│   │   ├── siar-call-core/               # Deterministic, sans-I/O call state machine & controller
│   │   ├── siar-call-security/           # Signed ephemeral-DH handshake, per-stream keys & call history
│   │   ├── siar-call-adapters/           # TrustedAccountStore directory adapters for call authorization
│   │   ├── siar-call-coordinator/        # Sans-I/O coordinator bridging controller, media & network queues
│   │   ├── siar-call-io/                 # Network edge (CallLink / IrohCallLink over QUIC ALPN call/1)
│   │   ├── siar-call-runtime/            # Async desktop call runtime loop (DesktopDevices + CallHandle)
│   │   └── siar-call-platform/           # OS call UI, audio session & process-lifetime bridge
│   └── [Simulation & Test Harness]
│       └── siar-testkit/                 # In-memory virtual radio mesh simulator & link impairments
├── xtask/                                # Pure-Rust repository automation (CI, smokes, e2e, musl)
├── platform/
│   └── android/                          # Android native platform bindings & permission harnesses
└── fuzz/                                 # Cargo Fuzz targets (frame & blob decoders)
```

</details>

---
