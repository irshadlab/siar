# Node Configuration & Operational Guide

> Back to [README](../README.md) · [Documentation Hub](README.md) · [Testing Guide](TESTING.md)

---

## Node Configuration & Operational Guide

SIAR provides specialized executables tailored for interactive terminals, desktop environments, background services, emergency field repeaters, and root security ceremonies:
- **`siar`**: Fast, thin command-line client communicating with `siar-daemon` over local IPC.
- **`siar-desktop`**: Slint 1.19.1 native GUI with persistent history, contact SAS numbers, MLS groups, and encrypted backups.
- **`siar-daemon`**: Headless core service daemon owning durable state, local control socket (`ctl`), and remote administration (`admin`).
- **`siar-emergency-node`**: Headless DTN store-carry-forward repeater with thermal/power monitoring and abuse filtering.
- **`siar-root`**: Air-gapped FROST threshold ceremony CLI for decentralized account root authority.
- **`apps/android`**: Android messenger with Jetpack Compose.

<details>
<summary><strong>Expand Interactive Guides & Operational Instructions</strong></summary>

### 1. Command-Line Client (`siar`)

`siar` is a thin client for `siar-daemon`. It sends requests over the local control socket and can run side-by-side with a desktop GUI without file contention:

```bash
# General status, identities & tickets
siar status                              # Daemon state and connectivity
siar ticket                              # Show Base64 connection PeerTicket
siar identity                            # Show account & device IDs
siar key-package                         # Show MLS key package

# 1:1 Messaging & File Transfers
siar pair <ticket>                       # Pair with peer ticket (returns conversation id)
siar send <conv-id|ticket> "Hello!"      # Send encrypted message (auto-pairs if given ticket)
siar send-file <conv-id|ticket> <path>   # Send encrypted file attachment
siar messages <conv-id>                  # View conversation message history
siar listen <conv-id>                    # Live follow incoming conversation messages

# Mutual Device Linking (Pairwise Account Expansion)
siar link-offer                          # Generate 80-bit one-time pairing code & ticket
siar link-join <ticket> <code>           # Execute on fresh device to request linking
siar link-pending                        # View pending link requests on root device
siar link-approve <device-id>            # Issue signed DeviceCertificate and link device
siar devices                             # List authorized linked devices of this account

# Anonymous Relay Mailboxes
siar send-anon <conv-id|ticket> <relay-ticket> "Secret note" # Deposit to relay mailbox
siar check-mailbox-anon <conv-id|ticket> <relay-ticket>      # Poll & retrieve messages

# MLS Group Chats
siar group-create                        # Initialize new MLS group session
siar group-add <conv> <ticket> <dev-id> <acct-id> <key-pkg> # Invite member
siar group-send <conv> "Hello group!"    # Broadcast encrypted message to group

# Daemon Spawn & Socket Flags
siar --spawn status                      # Automatically launch daemon if not running
siar --socket /tmp/custom.sock status    # Target specific daemon socket
```

### 2. Desktop Application (`siar-desktop`)

`siar-desktop` is a native Slint 1.19.1 desktop application acting as a client to `siar-daemon` via domain-level state synchronization (`siar-ui-sync`):

```bash
# Launch GUI application (connects to daemon, or starts one if absent)
cargo run --bin siar-desktop

# Connect to a daemon on a custom control socket
cargo run --bin siar-desktop -- --socket /tmp/siar-daemon.sock

# Create an encrypted backup of your account, keys, and database
cargo run --bin siar-desktop -- backup ~/siar-backup.bin

# Inspect backup metadata without entering a passphrase
cargo run --bin siar-desktop -- backup-info ~/siar-backup.bin

# Restore from encrypted backup into an empty folder
cargo run --bin siar-desktop -- restore ~/siar-backup.bin
```

> 🖼️ **Visual Design Reference**: See [`docs/screenshots/README.md`](screenshots/README.md) for full UI references across dark/light themes, contact verification, groups, and settings.

Features:
- **Adaptive 3-Pane Shell** (`ui-ux-02`, `ui-ux-22`) — Navigation rail, conversation list, responsive timeline with light/dark/high-contrast themes.
- **Domain State Sync** (`crates/siar-ui-sync`) — Connects to `siar-daemon` without holding database locks; synced timelines, groups, invites, security events, and previews.
- **Encrypted Account Backups** (`crates/siar-backup`) — Argon2id + XChaCha20-Poly1305 with AAD header validation and single-instance lock protection (`siar.lock`).
- **Persistent Conversation History & Read Marks** — 1:1 messages survive restarts with scroll-anchored pagination; unread marks strictly track incoming sequences.
- **Contact Security & SAS Verification** (`ui-ux-15`) — 60-digit numeric safety numbers computed from `siar-identity-multidevice`; persistent `device=<key>` pinning; key-change alerts.
- **MLS Group Chat, Roster Sync & Seamless Invites** (`ui-ux-09`) — Multi-member MLS group states persist in `siar-storage` (Stoolap); one-step invites via `WelcomeBundle` v2 and atomic `CommitBundle` sync.

### 3. Headless Core Daemon (`siar-daemon`)

`siar-daemon` runs the core engine headless under `siar-runtime`:

```bash
# Start background daemon
cargo run --bin siar-daemon -- run

# Local IPC Control & Diagnostics (siar-daemon ctl)
cargo run --bin siar-daemon -- ctl status        # Runtime state, version & uptime
cargo run --bin siar-daemon -- ctl health        # Subsystem health breakdown
cargo run --bin siar-daemon -- ctl power         # Battery/thermal metrics & throttling
cargo run --bin siar-daemon -- ctl metrics       # Redacted telemetry counters
cargo run --bin siar-daemon -- ctl diagnostics   # Redacted diagnostic bundle (<=256 KiB)
cargo run --bin siar-daemon -- ctl audit         # Recent admin action entries

# Node Maintenance & Backups
cargo run --bin siar-daemon -- ctl maintenance on       # Quiesce mutations (for restore)
cargo run --bin siar-daemon -- ctl backup /backup/dir   # Live snapshot backup while serving
cargo run --bin siar-daemon -- ctl restore /backup/dir  # Stage restore (applies on restart)

# Node Provisioning (Part 16 §72-76)
cargo run --bin siar-daemon -- ctl provision-status     # Challenge & enrolment state
cargo run --bin siar-daemon -- ctl provision <file> <sig> # Enrol node with signed payload

# Remote Node Administration (comm-admin/1 over Iroh QUIC)
cargo run --bin siar-daemon -- admin-keygen --out operator.key
cargo run --bin siar-daemon -- admin --key-file operator.key --addr 192.168.1.50:7447 <node-id> status
cargo run --bin siar-daemon -- admin --key-file operator.key --addr 192.168.1.50:7447 <node-id> backup /remote/backup

# Offline Audit Verification
cargo run --bin siar-daemon -- audit-verify /var/lib/siar/audit

# Systemd & Windows Service
cargo run --bin siar-daemon -- unit             # Output hardened systemd --user unit
cargo run --bin siar-daemon -- install          # Install and enable service
```

### 4. Root Authority Ceremony Node (`siar-root`)

`siar-root` executes decentralized FROST threshold ceremonies (RFC 9591) for account root sovereignty:

```bash
# Distributed Key Generation (DKG) rounds across operators
cargo run --bin siar-root -- dkg1 --min-signers 2 --max-signers 3 --out round1.bin
cargo run --bin siar-root -- dkg2 --round1-packages p1.bin p2.bin p3.bin --out round2.bin
cargo run --bin siar-root -- dkg3 --round2-packages r1.bin r2.bin --out key-share.bin

# Threshold Signing of Node Provisioning Payload
cargo run --bin siar-root -- payload --role relay-gateway --admin-key <pubkey> --out payload.bin
cargo run --bin siar-root -- sign1 --key-share key-share.bin --out commitment.bin
cargo run --bin siar-root -- package --commitments c1.bin c2.bin --file payload.bin --out sig-package.bin
cargo run --bin siar-root -- sign2 --key-share key-share.bin --sig-package sig-package.bin --out share-sig.bin
cargo run --bin siar-root -- aggregate --sig-package sig-package.bin --shares s1.bin s2.bin --out payload.sig
cargo run --bin siar-root -- verify --root-key root.key --file payload.bin --sig payload.sig
```

### 5. Headless Emergency Relay Node (`siar-emergency-node`)

```bash
# Run relay node with default 1 GiB DTN cache
cargo run --bin siar-emergency-node

# Run with custom quota, admin socket, and stranger rate bounds
cargo run --bin siar-emergency-node -- --quota-bytes 5368709120 --admin-socket /tmp/siar-emergency.sock
```

### 6. Android Messenger App (`apps/android`)

Grant permissions on launch:
- **Bluetooth & Nearby Devices** — `BLUETOOTH_SCAN`, `BLUETOOTH_CONNECT`, `NEARBY_WIFI_DEVICES`
- **Location** — required on Android 12 and below for physical proximity discovery (`ACCESS_FINE_LOCATION`)

Features:
- **Chats Tab** — 1:1 conversations, contact import via Peer Tickets, text + media attachments
- **Groups Tab** — MLS group creation, group invites, multi-device encrypted threads

</details>

---
