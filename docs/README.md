# Documentation

Welcome to the SIAR documentation hub.

## Guides & Reference

- **[`STATUS.md`](STATUS.md)**: Project status, AI/audit disclosures, milestones, known limits, and phased roadmap.
- **[`INSTALL.md`](INSTALL.md)**: Distribution packages (APT/DNF/AUR/Windows), Nix & Cargo builds, Android build, and `cargo xtask` commands.
- **[`ARCHITECTURE.md`](ARCHITECTURE.md)**: Core design rules, specification governance, five-layer stack, subsystem deep dives, and the complete **66-crate workspace map**.
- **[`OPERATIONS.md`](OPERATIONS.md)**: CLI (`siar`), desktop (`siar-desktop`), daemon (`siar-daemon`), FROST root ceremony (`siar-root`), emergency relay (`siar-emergency-node`), and Android usage.
- **[`TESTING.md`](TESTING.md)**: Workspace tests, `cargo xtask` smoke/E2E suites, mutation & Cargo fuzzing, Nix checks, and the Kiri/Kubernetes/Podman scale testbed.
- **[`TELEMETRY_REPORT.md`](TELEMETRY_REPORT.md)**: Empirical evaluation, process profiling (`siar-daemon` vs `siar-desktop`), wire framing, and storage/power telemetry.
- **[`MULTI_DEVICE_CONTACTS.md`](MULTI_DEVICE_CONTACTS.md)**: Multi-device contact linking and verification notes.
- **[`SIAR_SYSTEM_ARCHITECTURE_DESIGN_RATIONALE.md`](SIAR_SYSTEM_ARCHITECTURE_DESIGN_RATIONALE.md)**: Design axioms and trade-off rationales.
- **[`SIAR_SYSTEM_CAPABILITIES_AND_COMPARISON.md`](SIAR_SYSTEM_CAPABILITIES_AND_COMPARISON.md)**: Comparisons vs Signal, WhatsApp, Matrix, Session, SimpleX, Briar, Tox, Keet, and more.

## Structure

- **[`implementation/`](implementation/README.md)**: Implementation tracking documents and per-spec reconciliation notes mapping directly to `sys-arch/`.
- **[`screenshots/`](screenshots/README.md)**: Desktop UI visual design reference gallery and screenshots across dark/light themes.
- **[`adr/`](adr/)**: Architecture Decision Records.
