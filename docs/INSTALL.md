# Installation & Build Guide

> Back to [README](../README.md) · [Documentation Hub](README.md) · [Operations Guide](OPERATIONS.md) · [Testing Guide](TESTING.md)

---

## Distribution Packages

| Platform / Distro | Package / Source | Install Command |
| :--- | :--- | :--- |
| **Arch Linux (AUR)** | `siar-bin` / `siar-git` | `paru -S siar-bin` *(or `yay -S siar-bin`)* |
| **Debian / Ubuntu** | Official APT Repo | See below |
| **Fedora / RHEL / openSUSE** | Official DNF / RPM Repo | See below |
| **Windows** | Portable x86_64 Zip / MSVC | [GitHub Releases](https://github.com/irshadlab/siar/releases/latest) |

### Debian / Ubuntu (APT)

```bash
sudo install -m 0755 -d /etc/apt/keyrings
curl -fsSL https://irshadlab.github.io/siar/KEY.gpg | sudo gpg --dearmor --yes -o /etc/apt/keyrings/siar.gpg
sudo chmod a+r /etc/apt/keyrings/siar.gpg
echo "deb [signed-by=/etc/apt/keyrings/siar.gpg] https://irshadlab.github.io/siar stable main" | sudo tee /etc/apt/sources.list.d/siar.list
sudo apt update && sudo apt install siar
```

### Fedora / RHEL / openSUSE (DNF / RPM)

```bash
sudo curl -fsSL https://irshadlab.github.io/siar/rpm/siar.repo -o /etc/yum.repos.d/siar.repo
sudo dnf install siar
```

---

## Building from Source

Requires **Rust 1.100.1+** (pinned in [`rust-toolchain.toml`](../rust-toolchain.toml); `Cargo.toml` sets `rust-version = "1.100"`).

### Option A: Nix Flake (Linux & macOS)

Install Nix via `./install-nix.sh` (run `./install-nix.sh --help` for options, `--doctor`, and `--uninstall`), then:

```bash
nix develop                         # enter dev shell
nix build .#siar-cli                # build CLI
nix build .#siar-desktop            # build desktop GUI
nix build .#siar-emergency-node     # build DTN relay
nix flake check                     # validate flake
```

If you use `direnv`, run `direnv allow`.

### Option B: Cargo

```bash
cargo check --workspace
cargo build --workspace --release
```

Compiled binaries land in `target/release/`:
- `siar` — thin CLI client for `siar-daemon`
- `siar-desktop` — Slint `=1.19.1` native desktop GUI
- `siar-daemon` — headless core runtime daemon
- `siar-emergency-node` — headless DTN emergency relay
- `siar-root` — FROST threshold root-key ceremony CLI

### Linux Desktop Dependencies (manual setup)

```bash
sudo apt-get install -y build-essential pkg-config libssl-dev \
  libgtk-3-dev libwebkit2gtk-4.1-dev libsoup-3.0-dev libasound2-dev \
  libjavascriptcoregtk-4.1-dev cmake libopus-dev libdav1d-dev
```

### Android Build

Requires Android SDK API 34+, NDK `r25b+`, and `cargo-ndk`:

```bash
cargo xtask android-native          # cross-compile JNI .so libs
cd apps/android && ./gradlew assembleDebug
```

---

## Repository Automation (`cargo xtask`)

All repo automation lives in pure Rust under [`xtask/`](../xtask/):

```bash
cargo xtask ci                    # fmt, code drift, pure-Rust audit, clippy, tests
cargo xtask audit-pure            # Audit dependency graph for non-allowed C/C++ linkages
cargo xtask daemon-smoke          # Two-daemon pairing & messaging smoke test
cargo xtask daemon-sync-smoke     # UI state snapshot+delta sync check
cargo xtask daemon-upgrade-smoke  # Config reload, --replace takeover & SIGHUP test
cargo xtask e2e-provision         # FROST ceremony -> enrolment -> supervised child
cargo xtask e2e-admin             # Remote admin over Iroh QUIC (comm-admin/1)
cargo xtask e2e-audit             # Hash-chained audit log verification
cargo xtask e2e-backup            # Live backup and staged restore
cargo xtask check-musl            # Verify musl build prerequisites
cargo xtask build-musl            # Statically linked headless binaries
cargo xtask check-static <file>   # Verify ELF static linkage
cargo xtask gen-mls-storage --check # Check MLS persistent storage delegate drift
cargo xtask android-native --dry-run # Print cargo-ndk command for Android JNI libs
```
