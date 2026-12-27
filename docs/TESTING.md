# Testing, Fuzzing & Distributed Verification

> Back to [README](../README.md) · [Documentation Hub](README.md) · [Telemetry Report](TELEMETRY_REPORT.md)

---

## Testing, Fuzzing & E2E Verification

SIAR is verified through workspace unit tests, pure-Rust repository automation (`xtask`), multi-node end-to-end integration tests, mesh network simulations (`siar-testkit`), Nix automated flake checks, deterministic mutation fuzzing, and Cargo fuzzing.

<details>
<summary><strong>Expand Test Suites, Automation & Fuzzing Commands</strong></summary>

### 1. Workspace Unit & Integration Tests

```bash
# Full workspace test suite (2,200+ tests)
cargo test --workspace

# End-to-end multi-node integration suite
cargo test -p siar-messaging --test end_to_end

# Mesh network simulation (siar-testkit virtual radio)
cargo test -p siar-testkit
```

### 2. xtask Smoke & E2E Test Suite

```bash
# Automated repository CI check (fmt, drift, pure audit, clippy, tests)
cargo xtask ci

# Two-daemon pairing and bi-directional message exchange
cargo xtask daemon-smoke

# UI sync protocol snapshot & delta verification
cargo xtask daemon-sync-smoke

# Daemon upgrade takeover and SIGHUP reload
cargo xtask daemon-upgrade-smoke

# Complete FROST ceremony -> enrolment -> supervised child execution
cargo xtask e2e-provision

# Remote administration over Iroh QUIC (comm-admin/1)
cargo xtask e2e-admin

# Audit log hash-chain verification and tamper detection
cargo xtask e2e-audit

# Live backup and staged restore verification
cargo xtask e2e-backup
```

### 3. Deterministic Mutation Fuzzing & Cargo Fuzz

The codebase incorporates seeded deterministic mutation tests running under `cargo test` to verify parser robustness:
- Admin frame decoder mutation (20,000 inputs: never panics, re-encodable).
- Node provisioning payload & signature mutation (6,000 inputs: fails closed, never provisions invalid payloads).
- Monotonic audit log tamper detection (exhaustive single-byte flips, insertions, and deletions).
- Configuration parser fuzzing (15,000 inputs: re-validates, never accepts invalid admin configurations).

Coverage-guided fuzzing targets (in `fuzz/fuzz_targets/`):
```bash
cargo install cargo-fuzz

# Available fuzz targets
cargo fuzz run capability_decode
cargo fuzz run decode_blob_frame
cargo fuzz run decode_frame
cargo fuzz run dtn_wire
cargo fuzz run ipc_frame
```

### Nix Automated Checks

```bash
nix flake check
```

### Distributed Verification Infrastructure: Kiri, Kubernetes & Podman

To empirically test how SIAR behaves under real-world, multi-user, multi-device distributed conditions, we deliberately chose a triad of complementary tools (**Kiri**, **Kubernetes**, and **Podman**):

#### Why This Triad Was Deliberately Chosen for SIAR:

1. **Kiri (`/usr/bin/kiri`) — Low-Overhead Micro-VM Virtualization & Fast QUIC Networking**:
   - **Host Resource Conservation**: Standard local Kubernetes clusters (Minikube, Kind) consume 1.5–2.0 GB of host RAM for the control plane alone. Kiri runs embedded `k3s` inside an optimized micro-VM with near-zero idle overhead, allowing 500+ users (1,100 devices) to run comfortably on a standard 7.5 GB laptop.
   - **High-Throughput Kernel Bridged UDP**: Rootless container bridges frequently throttle raw P2P UDP packet bursts. Kiri provides high-speed kernel network virtualization, enabling Iroh QUIC streams (`ALPN: messenger/msg/1`) to route with native-speed, sub-millisecond latencies across pod boundaries.
   - **Zero-Drift Workspace Mounting**: Seamlessly shares the host project workspace and `/target/debug/` into Kubernetes without file permission collisions or virtiofs sync lag.

2. **Kubernetes — Production Distributed Orchestration Primitives**:
   - **StatefulSet Sharding**: Overcomes the Kubernetes 110 pod-per-node kubelet ceiling. Instead of crashing the node with 1,100 raw pods, it groups 500 accounts into 5 sharded worker pods (100 users / 220 devices per pod).
   - **Headless Service DNS Discovery**: `siar-mesh` creates deterministic cluster-internal DNS endpoints (`siar-shard-*.siar-mesh`) so peer daemons can discover and pair without third-party bootstrap servers.
   - **Deterministic Lifecycle**: Standardized `requests` and `limits` enforce exact CPU/RAM budgets per shard.

3. **Podman — Fast, Daemonless OCI Builds & Lightweight Smoke Tests**:
   - **Daemonless OCI Image Builds**: Builds minimal Linux base images (`archlinux`/Debian) with zero daemon lock-in via `podman build`.
   - **Rapid 2-Node Smoke Testing**: `podman kube play` provides fast, control-plane-free verification for local 2-to-3 user scripts without spinning up an entire Kubernetes cluster.

```bash
# Run 2-user & 3-user multi-device smoke tests via Podman
bash scripts/run-multi-device-test.sh

# Run 500-user / 1,100-device distributed scale benchmark across Kiri / Kubernetes shards
bash scripts/run-500-k8s-benchmark.sh
```

</details>

---
