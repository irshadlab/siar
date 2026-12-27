# Empirical Evaluation & Distributed Telemetry Report

> Back to [README](../README.md) · [Documentation Hub](README.md) · [Testing Guide](TESTING.md)

---

## Empirical Evaluation & Distributed Telemetry Report

> *Note: The telemetry and benchmark numbers below are from **reported earlier internal test runs** (not independently audited or reproduced across diverse consumer hardware). They should be treated as developer-testbed observations rather than production SLAs.*

Empirical evaluation, system benchmarks, and network telemetry collected across test deployments of multi-account, multi-device setups, the headless daemon (`siar-daemon`), desktop UI (`siar-desktop`), and emergency node (`siar-emergency-node`):

- 🆔 **Multi-Device Cryptographic Invariant**: All physical devices belonging to the same user share the exact same root **`Account ID`**, while maintaining unique **`Device ID`**s and independent cryptographic seeds.
- 🌐 **Distributed Multi-Node Testing**: Evaluated across 500 simulated users (1,100 simulated devices) across test pods on Kiri, observing ~55 MiB RAM total across test worker processes during synthetic message delivery tests.
- 📉 **Resource Efficiency**: In benchmarks, the headless daemon consumes **82.9 MB VmRSS** (a **55.4% physical RAM reduction** vs desktop GUI at 186.0 MB), cutting thread usage by 62.5%.
- ⚡ **P2P Wire Performance**: Sequential encrypted messages routed over Iroh QUIC across test pods recorded **99.3 ms/msg** end-to-end latency during automated delivery runs.
- 🔒 **Deterministic Packaging**: A 35-byte plaintext message produces exactly **136 bytes** on the wire, including AEAD MAC tag, nonces, and Postcard envelope framing.

<details>
<summary><strong>Expand Full Empirical Telemetry Report & Forensic Tables</strong></summary>

### 1. Multi-Device & Multi-Account Cryptographic Topology

The multi-device architecture establishes a strict hierarchy separating the **User/Account Principal** from the **Physical Device Node**.

```mermaid
graph TD
    subgraph AliceAccount ["Alice's Account (2814c4c7-782f-4379-80f7-8305847e3413)"]
        AP["Alice Phone<br/>Device ID: 49e1c2c7-6ec8-4cfe-b453-1ba36bfadb05<br/>Ticket: e0beab1a41b08a12c7ba..."]
        AL["Alice Laptop<br/>Device ID: b86389f7-6de6-4a44-832f-79f6739e4db8<br/>Ticket: 76e2e708c8ef31a4548a..."]
    end

    subgraph BobAccount ["Bob's Account (a1b3248c-bc4d-4980-9bf8-dc91c47c710a)"]
        BD["Bob Desktop<br/>Device ID: ac4a066b-2e0e-470f-9731-607fb98a8ae2<br/>Ticket: 631856869a144aedaf00..."]
        BT["Bob Tablet<br/>Device ID: 3379f139-a687-4a94-8970-a8ec33a49db3<br/>Ticket: d61876daee19aeb732e1..."]
    end

    subgraph CharlieAccount ["Charlie's Account (8e8bcf38-75c0-480a-a064-542079785598)"]
        CM["Charlie Mobile<br/>Device ID: 66c6a999-6ae0-4d00-bb1f-7ff6f66f35b3<br/>Ticket: 444c723fe2e86443eb20..."]
    end

    AP <-->|Iroh ALPN: messenger/msg/1| BD
    AL <-->|Iroh ALPN: messenger/msg/1| BT
    CM <-->|Iroh ALPN: messenger/msg/1| AP
```

#### Forensic Identity & Storage Table

| Pod / Container | User | Device | Canonical Account ID | Physical Device ID | Stoolap Volumes | WAL Log Size |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| `siar-alice-phone-siar-cli` | Alice | Phone | `2814c4c7-782f-4379-80f7-8305847e3413` | `49e1c2c7-6ec8-4cfe-b453-1ba36bfadb05` | 7,824 B | 4,367 B |
| `siar-alice-laptop-siar-cli` | Alice | Laptop | `2814c4c7-782f-4379-80f7-8305847e3413` | `b86389f7-6de6-4a44-832f-79f6739e4db8` | 3,428 B | 4,367 B |
| `siar-bob-desktop-siar-cli` | Bob | Desktop | `a1b3248c-bc4d-4980-9bf8-dc91c47c710a` | `ac4a066b-2e0e-470f-9731-607fb98a8ae2` | 1,926 B | 4,367 B |
| `siar-bob-tablet-siar-cli` | Bob | Tablet | `a1b3248c-bc4d-4980-9bf8-dc91c47c710a` | `3379f139-a687-4a94-8970-a8ec33a49db3` | 1,931 B | 4,366 B |
| `siar-charlie-mobile-siar-cli` | Charlie | Mobile | `8e8bcf38-75c0-480a-a064-542079785598` | `66c6a999-6ae0-4d00-bb1f-7ff6f66f35b3` | 3,390 B | 4,367 B |

> [!NOTE]
> All devices of the same user share the exact same `account_id.txt` content (identical SHA-256 hash). Each device maintains an independent 64-byte `identity.bin` seed for its Ed25519 signing key and X25519 Diffie-Hellman transport key pair.

---

### 2. Headless Daemon vs Desktop UI: Process Profiling

System resource consumption of the headless daemon (`siar-daemon`) against the GUI application (`siar-desktop`) in the same execution environment:

| Resource Metric | Headless Daemon (`siar-daemon`) | Desktop GUI (`siar-desktop`) | Difference |
| :--- | :--- | :--- | :--- |
| **Virtual Memory (`VmSize`)** | 504.4 MB (504,480 kB) | 973.1 MB (973,160 kB) | -48.1% footprint |
| **Resident Memory (`VmRSS`)** | **82.9 MB** (82,988 kB) | **186.0 MB** (186,036 kB) | **-55.4% physical RAM** |
| **Active OS Threads** | 6 threads | 16 threads | -62.5% threads |
| **Open File Descriptors** | 21 FDs | 54 FDs | -61.1% file handles |
| **GUI Toolkit Dependencies** | **0** (Slint/winit stripped) | Femtovg, OpenGL, Winit, Fontconfig | Complete separation |

#### Architectural Significance:
1. **Memory Reduction**: Extracting `siar-app-core` from `apps/desktop` saves **103.1 MB of RAM** per running node.
2. **Thread Model**:
   - `siar-daemon`: 4 Tokio multi-thread worker threads, 1 background timer/poller thread, 1 Unix domain socket listener thread.
   - `siar-desktop`: 4 Tokio threads + 1 Slint event loop + 2 font/asset rasterizers + 9 GPU/OpenGL driver background helper threads.

---

### 3. Network Wire Telemetry & Frame Analysis

During P2P message exchange across Kubernetes pods, Iroh negotiated QUIC connections using the ALPN `messenger/msg/1`.

```
0                   1                   2                   3
0 1 2 3 4 5 6 7 8 9 0 1 2 3 4 5 6 7 8 9 0 1 2 3 4 5 6 7 8 9 0 1
+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
|   Magic Version (0x53, 0x31)  | Envelope Kind |   Reserved    |
+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
|                                                               |
+                   Conversation ID (16 bytes)                  +
|                                                               |
+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
|                                                               |
+                     Message ID (16 bytes)                     +
|                                                               |
+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
|                                                               |
+                    Sender Device ID (16 bytes)                +
|                                                               |
+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
|                    Timestamp Millis (8 bytes)                 |
|                                                               |
+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
|                   Cryptographic Nonce (12 bytes)              |
+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
|       Ciphertext Payload (Variable length, 35 bytes text)     |
+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
|               ChaCha20-Poly1305 MAC Tag (16 bytes)            |
+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
```

#### Forensic Packet Measurements:
- **Sample Payload**: `"Rapid packet 1 payload verification"` (35 bytes plaintext).
- **Physical Wire Frame Length**: Exactly **136 bytes** (captured via `read_to_end` in `siar_transport::handler`).
- **Cryptographic Overhead**: 101 bytes total (UUIDs, timestamp, nonce, Poly1305 authentication tag, postcard envelope serialization).
- **Encrypted Attachment Frame**:
  - Sample test file: 114 bytes.
  - Wire frame length: **168 bytes** (carrying SHA-256 content address `e90aa78c92f8...` and blob reference).

---

### 4. Headless Daemon Performance Benchmark

In a rapid-burst test, 10 sequential encrypted messages were dispatched across Podman containers via the Unix domain socket IPC:

```
[IPC Client] --(AF_UNIX socket)--> [siar-daemon Alice] --(Iroh QUIC P2P)--> [siar-daemon Bob]
```

- **Total Burst Dispatch Duration**: 993 ms.
- **Average Throughput**: **99.3 ms per message** (including IPC serialization, transactional outbox disk write, Iroh QUIC stream opening, network transit, ChaCha20-Poly1305 decryption, and Stoolap insertion).
- **Delivery Rate**: **10 / 10 messages successfully delivered and verified** in Bob's timeline.

#### Command Deduplication (`siar-runtime::dedup`):
When re-sending identical command tokens (`CommandId`), `CommandLedger` verified:
- In-flight commands are deduplicated to avoid duplicate execution.
- Completed outcomes are served from the ledger cache without secondary network or storage side effects.

---

### 5. Storage Engine Inspection: Stoolap Append-Only Architecture

Each device's storage directory (`siar.db`) uses Stoolap, structured into five entity volume sets:

1. **`volumes/messages/`**:
   - Holds segment files (`vol_*.vol`) and checkpoint manifests (`manifest.bin`).
   - Append-only sequence: incoming and outgoing messages are ordered by monotonic sequence numbers.
2. **`volumes/outbox/`**:
   - Manages transactional outbox records. Unacknowledged items persist across reboots and back off exponentially when peers are offline.
3. **`volumes/blobs/`**:
   - Stores encrypted file attachments addressed by BLAKE3/SHA-256 digests.
4. **`volumes/group_state/` & `volumes/group_members/`**:
   - Maintains MLS group epoch ratchets, group rosters, and member capabilities.
5. **`wal/`**:
   - Write-Ahead Log recording mutations (`wal-*.log`) and checkpoint metadata (`checkpoint.meta`) before committing to immutable volume segments.

---

### 6. Power Policy & Thermal Throttling Verification

Empirical results from `siar-power` policy engine evaluation:

```mermaid
flowchart TD
    Platform["Platform Adapter (/sys reader)"] --> Tracker["PowerTracker (Coalesced 30s epoch)"]
    Tracker --> Policy["Layered Policy Engine (101 verified tests)"]
    
    Policy -->|Mains / Normal Battery| ModeFull["Full Speed: Continuous Discovery, Concurrency = 4, AV1 Enabled"]
    Policy -->|Battery Saver < 20%| ModeSaver["Saver: Discovery interval x4, Multipath Collapsed, Previews Gated"]
    Policy -->|Critical Battery < 5%| ModeCritical["Critical Reserve: Bulk Transfers Paused, Previews Blocked, Small Text Active"]
    Policy -->|Thermal Critical| ModeHalt["Thermal Cutoff: DTN Forwarding Halted, Relay Off, Audio-Only Allowed"]
```

#### Safety Priorities:
- **Interactive Chat Priority**: Text messages, delivery receipts (ACKs), and emergency SOS messages are prioritized to avoid being gated or paused under constrained battery conditions.
- **Relay Forwarding Throttle**: In `apps/emergency-node`, when `PowerAdvisor` detects thermal or critical battery constraints, forwarding pauses automatically while storage remains active (durable work is deferred, never lost).
- **Single-Instance Protection**: Verified that `InstanceLock` prevents data folder collisions between `siar-desktop` and `siar-daemon`, eliminating risk of database lock corruption.

</details>

---
