# Desktop (Slint) coverage of the UI/UX parts

This is an inventory of what exists, not a requirement-by-requirement audit.
Only selected sections of parts 06, 07, 09 and 17 were read closely.

| Part | Area | State |
|---|---|---|
| 02 | Desktop shell | Rail and pages in Slint (the spec is written for Dioxus) |
| 04, 05 | Chat list, timeline | Present. Replies and reactions in direct chats (both ends need this version). No typing or presence yet |
| 06 | Composer, voice, drafts | Send, attach, voice record/play, per-chat drafts (kept until the window closes) |
| 07 | Calls | History, call panel, remote video, self-view. No device picker |
| 08 | Contacts, verification | Present |
| 09 | Groups | Create, add, member list, remove |
| 10 | Files, gallery | Per-chat attachments filter over loaded messages. No thumbnail grid or transfer list |
| 11 | Search | Chat names and message text (newest matches; groups: the newest 500 stored messages) |
| 12 | Pairing, linking | Present. No camera QR scan |
| 13 | Notifications | Messages, security, incoming and missed calls. No actions on the notification |
| 14 | Typing, presence | Not built (no backend) |
| 15 | Security center | Present |
| 16 | Backup, restore | Settings card. Needs `secrets.backup_passphrase` in `daemon.toml`. No export or migration flow |
| 17 | Emergency | Alert page, highlighted alert messages. No offline mesh view |
| 18, 20 | Settings, diagnostics | Basic settings and diagnostics |
| 19 | Plugins | Not built |
| 21, 22, 23 | Accessibility, design, layout | Labels, themes and density exist; not audited. No reduced-motion setting |
| 24-27 | States, onboarding, performance, testing | Empty/error states, first-run steps, render tests. Performance not measured |
| 03 | Android | Deferred |
