# UI/UX Part 06 — Message Composer, Attachments, Voice Notes & Drafts UX Architecture

Source spec: `sys-arch/ui-ux-06-message-composer-attachments-voice-notes-drafts-architecture.md` — 309 numbered sections (verified via `grep -c '^# [0-9]*\.'`).

## Implementation status

**🟡 Substantial** (multi-line composer, file attachments, and verified encrypted `SVM1` voice-message backend path). Not yet fully reconciled section-by-section against `sys-arch/ui-ux-06-message-composer-attachments-voice-notes-drafts-architecture.md`.

## Implementing crate(s)

- `siar-voice-message` — `SVM1` container (no codec/audio deps, usable by the daemon for validation).
- `siar-media-audio` — re-exports `siar-voice-message`; keeps recording and decoding (`decode_pcm`).
- `siar-blob-manifest` (`content_sniffing.rs`) — recognises `SVM1` as confirmed `AudioOpus`.
- `siar-domain` (`attachment.rs`) — `AttachmentReference` `Debug` now redacts `attachment_key` as `<redacted>`.
- `siar-app-core` (`attach.rs`, `core.rs`, `e2e_test.rs`) — sends `.svm` via `SendAttachment` as `AudioOpus`; `Core::fetch_voice_message` validates media type and size before network traffic, then fetches, decrypts, and validates `SVM1`.

---

## Voice Messages (Backend Verified)

- Loopback two-node e2e test (`#[ignore]`d by default; passed with `--ignored`): refuses broken recording on send; valid recording is delivered, decrypted, validated, and matches byte-for-byte.
- Unit tests passing: `siar-app-core` (57), `siar-blob-manifest` (8), `siar-domain` (57).
- **Not done**: UI to record and play voice messages (clients call `fetch_voice_message`, then `decode_pcm`).
