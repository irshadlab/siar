<p align="center">
  <img src="assets/branding/logo.png" alt="SIAR Logo" width="560"/>
</p>

<h1 align="center">SIAR — Survivable Identity & Autonomous Routing</h1>

<p align="center">
  <a href="https://github.com/irshadlab/siar"><img src="https://img.shields.io/badge/GitHub-irshadlab%2Fsiar-181717?style=flat-square&logo=github" alt="GitHub Repository"/></a>
  <a href="https://siar.irshadlab.org/"><img src="https://img.shields.io/badge/Site-siar.irshadlab.org-00f2fe?style=flat-square" alt="Official Website"/></a>
  <a href="docs/README.md"><img src="https://img.shields.io/badge/Docs-Hub-8b5cf6?style=flat-square" alt="Documentation"/></a>
  <a href="https://siar.irshadlab.org/guide.html"><img src="https://img.shields.io/badge/Manual-Guide%20%26%20Ops-34d399?style=flat-square" alt="User Manual"/></a>
  <a href="https://siar.irshadlab.org/packages.html"><img src="https://img.shields.io/badge/Downloads-Packages-fbbf24?style=flat-square" alt="Package Center"/></a>
  <a href="#license"><img src="https://img.shields.io/badge/License-MIT%20%2F%20Apache--2.0%20%7C%20AGPLv3-blue.svg?style=flat-square" alt="License"/></a>
</p>

> [!WARNING]
> **Early Developer Preview — Not Audited, Not Production-Ready.**
> SIAR is a solo open-source initiative under [Irshad Lab](https://irshadlab.org) by Irshad Ali, heavily developed with AI/LLM assistance under human direction. **Neither SIAR nor all upstream crypto deps (`ml-dsa` 0.1, `zkryptium` 0.9, `frost-ed25519` 3.0, `blsful` pure-Rust backend) are independently audited.** Do not use in life-critical or high-threat scenarios. See **[`docs/STATUS.md`](docs/STATUS.md)** for full disclosures, limits, and toolchain status.

**SIAR** is an offline-first, zero-infrastructure communication and autonomous routing platform built in Rust (`rustc 1.100.1`, **66 domain crates**, **6 apps**) for disconnected, censored, and disaster-affected environments.

> **The application expresses intent and constraints. The platform selects paths, manages retries, falls back to DTN, and re-establishes sessions — without the application understanding transport mechanics.**

- **Zero-Infrastructure:** Works without central servers, DNS, or Internet gateways (QUIC via `iroh 1.7.0`, LAN, Wi-Fi Direct/Aware, BLE, store-carry-forward DTN).
- **Cryptographic Sovereignty:** Root Ed25519 identities owned locally with multi-device linking and OpenMLS group encryption (`siar-crypto-mls`).
- **Daemon-Centric:** `siar-daemon` owns durable state (Stoolap `0.5.2`, keys, sockets, MLS state); `apps/desktop` (Slint `=1.19.1`), `apps/cli` (`siar`), and `apps/android` are decoupled clients.

---

## Documentation

| Document | Contents |
| :--- | :--- |
| **[`docs/STATUS.md`](docs/STATUS.md)** | Project status, AI/audit disclosures, milestones, known limits & phased roadmap |
| **[`docs/INSTALL.md`](docs/INSTALL.md)** | APT/DNF/AUR/Windows packages, Nix & Cargo builds, Android build & `cargo xtask` |
| **[`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md)** | Design rules, five-layer stack, subsystem deep dives & complete **66-crate map** |
| **[`docs/OPERATIONS.md`](docs/OPERATIONS.md)** | `siar` CLI, `siar-desktop`, `siar-daemon`, `siar-root` FROST ceremony & relay node |
| **[`docs/TESTING.md`](docs/TESTING.md)** | Unit/E2E tests, `cargo-fuzz` (5 targets), Nix checks & Kiri/K8s/Podman scale tests |
| **[`docs/TELEMETRY_REPORT.md`](docs/TELEMETRY_REPORT.md)** | Empirical profiling (`siar-daemon` ~82.9 MB vs `siar-desktop`), wire framing & power |
| **[`docs/screenshots/README.md`](docs/screenshots/README.md)** | Desktop UI gallery (themes, contact verification, MLS groups, settings) |
| **[`ROADMAP.md`](ROADMAP.md)** | Section-by-section implementation tracker and open work |
| **[`docs/SIAR_SYSTEM_CAPABILITIES_AND_COMPARISON.md`](docs/SIAR_SYSTEM_CAPABILITIES_AND_COMPARISON.md)** | Comparisons vs Signal, WhatsApp, Matrix, Session, SimpleX, Briar, Tox, Keet, etc. |
| **[`docs/SIAR_SYSTEM_ARCHITECTURE_DESIGN_RATIONALE.md`](docs/SIAR_SYSTEM_ARCHITECTURE_DESIGN_RATIONALE.md)** | Design axioms and trade-off rationales |

---

## Quick Start

```bash
# Build with Cargo (Rust 1.100.1+ pinned in rust-toolchain.toml) or enter `nix develop`
cargo build --workspace --release

# Verify with pure-Rust repo automation
cargo xtask ci
```

Binaries land in `target/release/`: `siar`, `siar-desktop`, `siar-daemon`, `siar-emergency-node`, `siar-root`.  
See **[`docs/INSTALL.md`](docs/INSTALL.md)** for packages & Nix setup, and **[`docs/OPERATIONS.md`](docs/OPERATIONS.md)** for running nodes.

---

## License

- **Core Headless Libraries (`crates/*`, excluding UI/sync/abuse):** [MIT](LICENSE-MIT) OR [Apache-2.0](LICENSE-APACHE)
- **Apps, Daemons & UI/Sync/Abuse Crates (`apps/*`, `siar-ui-*`, `siar-app-core`, `siar-abuse`):** [GNU AGPLv3](LICENSE-AGPLv3)
- **Commercial Exemption (`SIAR-CEEL-1.0`):** [`LICENSE-COMMERCIAL.md`](LICENSE-COMMERCIAL.md) (`licensing@irshadlab.org`)

## Contributing & Thanks

Read **[`CONTRIBUTING.md`](CONTRIBUTING.md)** and **[`CLA.md`](CLA.md)** before opening a PR (`cargo clippy -D warnings --workspace`, pure-Rust core policy).

Built with [Iroh](https://github.com/n0-computer/iroh), [OpenMLS](https://github.com/openmls/openmls), [Slint](https://github.com/slint-ui/slint), [Tokio](https://github.com/tokio-rs/tokio), [Dalek](https://github.com/dalek-cryptography), [RustCrypto](https://github.com/RustCrypto), [Postcard](https://github.com/jamesmunns/postcard), [BLAKE3](https://github.com/BLAKE3-team/BLAKE3), [Serde](https://github.com/serde-rs/serde), [Stoolap](https://github.com/stoolap/stoolap), and the wider Rust ecosystem.

*By [Irshad Lab](https://irshadlab.org) — Irshad Ali.*
