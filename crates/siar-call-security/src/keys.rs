//! Per-call key schedule and authenticated media frames (§29, §103, §217–218).
//!
//! ```text
//! master  = KDF("siar/call/v1/master",  dh ‖ transcript_hash)           once per call
//! gen(e)  = KDF("siar/call/v1/key/<stream>/<dir>", master_e ‖ session ‖ transport ‖ e)
//! master_{e+1} = KDF("siar/call/v1/rekey", master_e ‖ e+1)              forward ratchet
//! ```
//!
//! * **Separate keys** for audio, video, screen share and control, and for each direction, so no
//!   key is ever used for two purposes or by both peers (nonce uniqueness is per key).
//! * **Independent of the route** (§30): these keys sit above QUIC/relays.
//! * **Frame identity** (§218): stream, sender device, epoch, sequence and timestamp are in the
//!   AAD, so a frame cannot be replayed into another stream, call, session or direction.
//! * **Rekey without interruption** (§103): the previous generation stays readable briefly, and
//!   a frame from epoch+1 that *authenticates* ratchets us forward even if the control message
//!   announcing it is still in flight.
//! * The replay window moves **only after authentication**.

use chacha20poly1305::{aead::{Aead, KeyInit, Payload}, ChaCha20Poly1305, Key, Nonce};
use siar_call_protocol::{CallId, CallSessionId, StreamKind};
use siar_domain::DeviceId;
use zeroize::{Zeroize, Zeroizing};

use crate::window::{ReplayWindow, WindowVerdict};

pub const FRAME_VERSION: u8 = 1;
/// version(1) stream(1) epoch(8) seq(8) timestamp(4)
pub const HEADER_LEN: usize = 22;
pub const TAG_LEN: usize = 16;
/// A rekey announcement further ahead than this is not a plausible reliable sequence.
pub const MAX_EPOCH_GAP: u64 = 4;
/// Keys of one epoch are good for at most this many frames per stream (far below the AEAD limit).
pub const MAX_FRAMES_PER_EPOCH: u64 = 1 << 40;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum KeyError {
    #[error("frame is shorter than the header and tag")]
    Truncated,
    #[error("unsupported frame version")]
    BadVersion,
    #[error("unknown stream")]
    BadStream,
    #[error("authentication failed")]
    AuthFailed,
    #[error("frame replayed")]
    Replay,
    #[error("frame older than the replay window")]
    TooOld,
    #[error("epoch not available (too old, or too far ahead)")]
    EpochUnavailable,
    #[error("key epoch exhausted: rekey before sending more")]
    EpochExhausted,
    #[error("epoch counter exhausted")]
    EpochCounterExhausted,
    #[error("the keys of this call were revoked")]
    Revoked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Caller,
    Callee,
}

const STREAMS: [StreamKind; 4] = [StreamKind::Audio, StreamKind::Video, StreamKind::ScreenShare, StreamKind::Control];

fn stream_index(s: StreamKind) -> usize {
    match s {
        StreamKind::Audio => 0,
        StreamKind::Video => 1,
        StreamKind::ScreenShare => 2,
        StreamKind::Control => 3,
    }
}

fn stream_byte(s: StreamKind) -> u8 {
    stream_index(s) as u8
}

fn stream_from_byte(b: u8) -> Option<StreamKind> {
    STREAMS.get(usize::from(b)).copied()
}

fn stream_label(s: StreamKind) -> &'static str {
    match s {
        StreamKind::Audio => "audio",
        StreamKind::Video => "video",
        StreamKind::ScreenShare => "screen",
        StreamKind::Control => "control",
    }
}

type Key32 = Zeroizing<[u8; 32]>;

struct Generation {
    epoch: u64,
    /// `[stream][0 = caller→callee, 1 = callee→caller]`
    keys: [[Key32; 2]; 4],
    windows: [ReplayWindow; 4],
    sent: [u64; 4],
}

impl Generation {
    fn derive(master: &[u8; 32], session: CallSessionId, transport: &[u8; 32], epoch: u64) -> Self {
        let mut ikm = Zeroizing::new([0u8; 32 + 16 + 32 + 8]);
        ikm[..32].copy_from_slice(master);
        ikm[32..48].copy_from_slice(session.as_bytes());
        ikm[48..80].copy_from_slice(transport);
        ikm[80..].copy_from_slice(&epoch.to_le_bytes());
        let key = |s: StreamKind, dir: &str| -> Key32 {
            let ctx = format!("siar/call/v1/key/{}/{dir}", stream_label(s));
            Zeroizing::new(blake3::derive_key(&ctx, &ikm[..]))
        };
        let pair = |s| [key(s, "c2s"), key(s, "s2c")];
        Self {
            epoch,
            keys: [pair(StreamKind::Audio), pair(StreamKind::Video), pair(StreamKind::ScreenShare), pair(StreamKind::Control)],
            windows: Default::default(),
            sent: [0; 4],
        }
    }
}

pub struct CallKeys {
    call: CallId,
    session: CallSessionId,
    transport: [u8; 32],
    local: DeviceId,
    peer: DeviceId,
    role: Role,
    master: Key32,
    cur: Generation,
    prev: Option<Generation>,
    revoked: bool,
}

impl Drop for CallKeys {
    fn drop(&mut self) {
        self.transport.zeroize();
    }
}

fn next_master(master: &[u8; 32], epoch: u64) -> Key32 {
    let mut ikm = Zeroizing::new([0u8; 40]);
    ikm[..32].copy_from_slice(master);
    ikm[32..].copy_from_slice(&epoch.to_le_bytes());
    Zeroizing::new(blake3::derive_key("siar/call/v1/rekey", &ikm[..]))
}

/// What `open` returns for an authentic frame.
#[derive(Debug, PartialEq, Eq)]
pub struct OpenedFrame {
    pub stream: StreamKind,
    pub epoch: u64,
    pub seq: u64,
    pub timestamp: u32,
    pub plaintext: Vec<u8>,
}

impl CallKeys {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        master: [u8; 32], call: CallId, session: CallSessionId, transport: [u8; 32],
        local: DeviceId, peer: DeviceId, role: Role, epoch: u64,
    ) -> Self {
        let master = Zeroizing::new(master);
        let cur = Generation::derive(&master, session, &transport, epoch);
        Self { call, session, transport, local, peer, role, master, cur, prev: None, revoked: false }
    }

    pub fn epoch(&self) -> u64 {
        self.cur.epoch
    }
    pub fn session(&self) -> CallSessionId {
        self.session
    }

    fn dirs(&self) -> (usize, usize) {
        match self.role {
            Role::Caller => (0, 1), // (send, recv)
            Role::Callee => (1, 0),
        }
    }

    /// Who produced a frame in direction `dir`: bound into the AAD.
    fn sender_of(&self, send: bool) -> DeviceId {
        if send { self.local } else { self.peer }
    }

    fn aad(&self, header: &[u8], sender: DeviceId) -> Vec<u8> {
        let mut a = Vec::with_capacity(HEADER_LEN + 16 + 16 + 16);
        a.extend_from_slice(header);
        a.extend_from_slice(self.call.as_bytes());
        a.extend_from_slice(self.session.as_bytes());
        a.extend_from_slice(sender.as_uuid().as_bytes());
        a
    }

    fn nonce(seq: u64) -> Nonce {
        let mut n = [0u8; 12];
        n[4..].copy_from_slice(&seq.to_be_bytes());
        Nonce::try_from(AsRef::<[u8]>::as_ref(&n)).expect("fixed-length AEAD input")
    }

    pub fn seal(&mut self, stream: StreamKind, timestamp: u32, plaintext: &[u8]) -> Result<Vec<u8>, KeyError> {
        if self.revoked {
            return Err(KeyError::Revoked);
        }
        let (send_dir, _) = self.dirs();
        let si = stream_index(stream);
        let seq = self.cur.sent[si];
        if seq >= MAX_FRAMES_PER_EPOCH {
            return Err(KeyError::EpochExhausted);
        }
        self.cur.sent[si] = seq + 1;
        let mut header = [0u8; HEADER_LEN];
        header[0] = FRAME_VERSION;
        header[1] = stream_byte(stream);
        header[2..10].copy_from_slice(&self.cur.epoch.to_be_bytes());
        header[10..18].copy_from_slice(&seq.to_be_bytes());
        header[18..22].copy_from_slice(&timestamp.to_be_bytes());
        let aad = self.aad(&header, self.sender_of(true));
        let cipher = ChaCha20Poly1305::new(&Key::try_from(AsRef::<[u8]>::as_ref(&self.cur.keys[si][send_dir][..])).expect("fixed-length AEAD input"));
        let ct = cipher.encrypt(&Self::nonce(seq), Payload { msg: plaintext, aad: &aad }).map_err(|_| KeyError::AuthFailed)?;
        let mut out = Vec::with_capacity(HEADER_LEN + ct.len());
        out.extend_from_slice(&header);
        out.extend_from_slice(&ct);
        Ok(out)
    }

    pub fn open(&mut self, wire: &[u8]) -> Result<OpenedFrame, KeyError> {
        if self.revoked {
            return Err(KeyError::Revoked);
        }
        if wire.len() < HEADER_LEN + TAG_LEN {
            return Err(KeyError::Truncated);
        }
        let (header, body) = wire.split_at(HEADER_LEN);
        if header[0] != FRAME_VERSION {
            return Err(KeyError::BadVersion);
        }
        let stream = stream_from_byte(header[1]).ok_or(KeyError::BadStream)?;
        let epoch = u64::from_be_bytes(header[2..10].try_into().expect("8 bytes"));
        let seq = u64::from_be_bytes(header[10..18].try_into().expect("8 bytes"));
        let timestamp = u32::from_be_bytes(header[18..22].try_into().expect("4 bytes"));
        let si = stream_index(stream);
        let (_, recv_dir) = self.dirs();

        // Which generation can read this frame? Never mutate anything until it authenticates.
        enum Pick { Cur, Prev, Next(Box<Generation>, Key32) }
        let pick = if epoch == self.cur.epoch {
            Pick::Cur
        } else if self.prev.as_ref().is_some_and(|p| p.epoch == epoch) {
            Pick::Prev
        } else if epoch == self.cur.epoch.checked_add(1).ok_or(KeyError::EpochCounterExhausted)? {
            let m = next_master(&self.master, epoch);
            Pick::Next(Box::new(Generation::derive(&m, self.session, &self.transport, epoch)), m)
        } else {
            return Err(KeyError::EpochUnavailable);
        };
        let gen: &Generation = match &pick {
            Pick::Cur => &self.cur,
            Pick::Prev => self.prev.as_ref().expect("checked"),
            Pick::Next(g, _) => g,
        };
        if gen.windows[si].peek(seq) == WindowVerdict::TooOld {
            return Err(KeyError::TooOld);
        }
        let aad = self.aad(header, self.sender_of(false));
        let cipher = ChaCha20Poly1305::new(&Key::try_from(AsRef::<[u8]>::as_ref(&gen.keys[si][recv_dir][..])).expect("fixed-length AEAD input"));
        let plaintext = cipher.decrypt(&Self::nonce(seq), Payload { msg: body, aad: &aad }).map_err(|_| KeyError::AuthFailed)?;

        // Authenticated. Now (and only now) touch state.
        if gen.windows[si].peek(seq) == WindowVerdict::Duplicate {
            return Err(KeyError::Replay);
        }
        match pick {
            Pick::Cur => self.cur.windows[si].commit(seq),
            Pick::Prev => self.prev.as_mut().expect("checked").windows[si].commit(seq),
            Pick::Next(mut g, m) => {
                // the peer ratcheted and proved it by authenticating: follow it
                g.windows[si].commit(seq);
                self.prev = Some(std::mem::replace(&mut self.cur, *g));
                self.master = m;
            }
        }
        Ok(OpenedFrame { stream, epoch, seq, timestamp, plaintext })
    }

    /// Ratchet forward to `epoch` (the `Rekey` control message, §103). Idempotent for epochs we
    /// already reached, and refuses implausible jumps.
    pub fn ratchet_to(&mut self, epoch: u64) -> Result<(), KeyError> {
        if self.revoked {
            return Err(KeyError::Revoked);
        }
        if epoch <= self.cur.epoch {
            return Ok(());
        }
        if epoch - self.cur.epoch > MAX_EPOCH_GAP {
            return Err(KeyError::EpochUnavailable);
        }
        let mut e = self.cur.epoch;
        let mut master = Zeroizing::new(*self.master);
        while e < epoch {
            e = e.checked_add(1).ok_or(KeyError::EpochCounterExhausted)?;
            master = next_master(&master, e);
        }
        let g = Generation::derive(&master, self.session, &self.transport, epoch);
        self.prev = Some(std::mem::replace(&mut self.cur, g));
        self.master = master;
        Ok(())
    }

    /// Drop the previous epoch's keys (call a few seconds after a rekey: nothing in flight is
    /// that old). Forward secrecy: after this, epoch N−1 traffic cannot be decrypted by anyone
    /// who later compromises this device.
    pub fn retire_previous(&mut self) {
        self.prev = None;
    }

    /// Re-bind to a new media session after a reconnect (§63): same call, same master, new
    /// session id and transport binding ⇒ entirely fresh keys and counters.
    pub fn rebind(&mut self, session: CallSessionId, transport: [u8; 32]) {
        self.session = session;
        self.transport = transport;
        let epoch = self.cur.epoch;
        self.cur = Generation::derive(&self.master, session, &transport, epoch);
        self.prev = None;
    }

    /// The remote or local device was revoked mid-call (§102): the keys stop working at once.
    pub fn revoke(&mut self) {
        self.revoked = true;
        self.prev = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair() -> (CallKeys, CallKeys) {
        let (call, session) = (CallId::random(), CallSessionId::random());
        let (a, b) = (DeviceId::new(), DeviceId::new());
        let m = [7u8; 32];
        (
            CallKeys::new(m, call, session, [1; 32], a, b, Role::Caller, 1),
            CallKeys::new(m, call, session, [1; 32], b, a, Role::Callee, 1),
        )
    }

    #[test]
    fn frames_roundtrip_in_both_directions_for_every_stream() {
        let (mut a, mut b) = pair();
        for s in STREAMS {
            let w = a.seal(s, 123, b"hello from caller").unwrap();
            let o = b.open(&w).unwrap();
            assert_eq!((o.stream, o.timestamp, o.plaintext.as_slice()), (s, 123, &b"hello from caller"[..]));
            let w = b.seal(s, 9, b"hello from callee").unwrap();
            assert_eq!(a.open(&w).unwrap().plaintext, b"hello from callee");
        }
    }

    #[test]
    fn a_frame_cannot_be_reflected_back_or_moved_to_another_stream() {
        let (mut a, mut b) = pair();
        let w = a.seal(StreamKind::Audio, 0, b"x").unwrap();
        assert_eq!(a.open(&w), Err(KeyError::AuthFailed), "reflecting our own frame to us must fail: directional keys");
        // flip the stream byte: it is in the AAD *and* selects a different key
        let mut moved = w.clone();
        moved[1] = stream_byte(StreamKind::Video);
        assert_eq!(b.open(&moved), Err(KeyError::AuthFailed));
        // any bit flip anywhere is detected
        for i in 0..w.len() {
            let mut t = w.clone();
            t[i] ^= 1;
            assert!(b.open(&t).is_err(), "bit flip at byte {i} accepted");
        }
        assert!(b.open(&w).is_ok(), "and the untouched frame still opens");
    }

    #[test]
    fn replays_are_rejected_only_after_authentication_so_forgeries_cannot_poison_the_window() {
        let (mut a, mut b) = pair();
        let w0 = a.seal(StreamKind::Audio, 0, b"0").unwrap();
        // a forged frame claiming a gigantic sequence number
        let mut forged = w0.clone();
        forged[10..18].copy_from_slice(&u64::MAX.to_be_bytes());
        assert_eq!(b.open(&forged), Err(KeyError::AuthFailed));
        assert!(b.open(&w0).is_ok(), "genuine traffic unaffected by the forgery");
        assert_eq!(b.open(&w0), Err(KeyError::Replay));
        let w1 = a.seal(StreamKind::Audio, 0, b"1").unwrap();
        assert!(b.open(&w1).is_ok());
    }

    #[test]
    fn reordering_within_the_window_is_fine() {
        let (mut a, mut b) = pair();
        let frames: Vec<_> = (0..50).map(|i| a.seal(StreamKind::Video, i, &[i as u8]).unwrap()).collect();
        for f in frames.iter().rev() {
            assert!(b.open(f).is_ok());
        }
        for f in &frames {
            assert_eq!(b.open(f), Err(KeyError::Replay));
        }
    }

    #[test]
    fn streams_and_directions_use_distinct_keys() {
        let (a, _) = pair();
        let mut seen = std::collections::HashSet::new();
        for (s, per_stream) in a.cur.keys.iter().enumerate().take(4) {
            for (d, key) in per_stream.iter().enumerate().take(2) {
                assert!(seen.insert(**key), "key reused for stream {s} dir {d}");
            }
        }
    }

    #[test]
    fn different_calls_sessions_and_transports_get_different_keys() {
        let m = [3u8; 32];
        let (a, b) = (DeviceId::new(), DeviceId::new());
        let (call, s1) = (CallId::random(), CallSessionId::random());
        let base = CallKeys::new(m, call, s1, [1; 32], a, b, Role::Caller, 1);
        let other_session = CallKeys::new(m, call, CallSessionId::random(), [1; 32], a, b, Role::Caller, 1);
        let other_transport = CallKeys::new(m, call, s1, [2; 32], a, b, Role::Caller, 1);
        let other_epoch = CallKeys::new(m, call, s1, [1; 32], a, b, Role::Caller, 2);
        for o in [&other_session, &other_transport, &other_epoch] {
            assert_ne!(*base.cur.keys[0][0], *o.cur.keys[0][0]);
        }
    }

    #[test]
    fn rekey_keeps_the_call_going_and_old_epoch_frames_still_open_briefly() {
        let (mut a, mut b) = pair();
        let in_flight = a.seal(StreamKind::Audio, 0, b"old epoch").unwrap();
        a.ratchet_to(2).unwrap();
        b.ratchet_to(2).unwrap();
        assert_eq!((a.epoch(), b.epoch()), (2, 2));
        assert_eq!(b.open(&in_flight).unwrap().plaintext, b"old epoch", "a frame sent before the rekey still opens");
        let fresh = a.seal(StreamKind::Audio, 1, b"new epoch").unwrap();
        assert_eq!(b.open(&fresh).unwrap().plaintext, b"new epoch");
        assert_eq!(b.open(&in_flight), Err(KeyError::Replay), "the old-epoch frame was already delivered once");
        b.retire_previous();
        assert_eq!(b.open(&in_flight), Err(KeyError::EpochUnavailable), "retired: the old epoch is gone");
        // after retiring, an old-epoch frame is unreadable: forward secrecy
        let (mut a3, mut b3) = pair();
        let old = a3.seal(StreamKind::Audio, 0, b"secret").unwrap();
        a3.ratchet_to(2).unwrap();
        b3.ratchet_to(2).unwrap();
        b3.retire_previous();
        assert_eq!(b3.open(&old), Err(KeyError::EpochUnavailable));
    }

    #[test]
    fn a_frame_from_the_next_epoch_that_authenticates_makes_us_follow_even_before_the_rekey_message() {
        let (mut a, mut b) = pair();
        a.ratchet_to(2).unwrap(); // the Rekey control message to b is still in flight
        let w = a.seal(StreamKind::Audio, 0, b"ahead").unwrap();
        assert_eq!(b.epoch(), 1);
        assert_eq!(b.open(&w).unwrap().plaintext, b"ahead");
        assert_eq!(b.epoch(), 2, "an authenticated epoch+1 frame ratchets us forward");
        b.ratchet_to(2).unwrap(); // the late control message is then a harmless no-op
        // an unauthenticated frame claiming epoch+1 does NOT move us
        let (_, mut stranger_b) = pair();
        let mut junk = w.clone();
        junk[2..10].copy_from_slice(&3u64.to_be_bytes());
        assert!(stranger_b.open(&junk).is_err());
        assert_eq!(stranger_b.epoch(), 1);
    }

    #[test]
    fn implausible_epochs_are_refused() {
        let (mut a, mut b) = pair();
        assert_eq!(a.ratchet_to(1 + MAX_EPOCH_GAP + 1), Err(KeyError::EpochUnavailable));
        a.ratchet_to(1 + MAX_EPOCH_GAP).unwrap();
        let w = a.seal(StreamKind::Audio, 0, b"x").unwrap();
        assert_eq!(b.open(&w), Err(KeyError::EpochUnavailable), "more than one epoch ahead without the rekey message");
        let (mut a, _) = pair();
        a.ratchet_to(u64::MAX).unwrap_err();
    }

    #[test]
    fn rebind_after_reconnect_gives_fresh_keys_and_counters_and_old_session_frames_fail() {
        let (mut a, mut b) = pair();
        let old = a.seal(StreamKind::Audio, 0, b"before").unwrap();
        let (s2, t2) = (CallSessionId::random(), [9u8; 32]);
        a.rebind(s2, t2);
        b.rebind(s2, t2);
        let new = a.seal(StreamKind::Audio, 0, b"after").unwrap();
        assert_eq!(b.open(&new).unwrap().plaintext, b"after");
        assert_eq!(b.open(&old), Err(KeyError::AuthFailed), "a frame from the previous session is not valid in this one");
        assert_eq!(u64::from_be_bytes(new[10..18].try_into().unwrap()), 0, "counters restart safely under a fresh key");
    }

    #[test]
    fn revocation_stops_the_keys_immediately() {
        let (mut a, mut b) = pair();
        let w = a.seal(StreamKind::Audio, 0, b"x").unwrap();
        b.revoke();
        assert_eq!(b.open(&w), Err(KeyError::Revoked));
        assert_eq!(b.seal(StreamKind::Audio, 0, b"y"), Err(KeyError::Revoked));
        assert_eq!(b.ratchet_to(2), Err(KeyError::Revoked));
    }

    #[test]
    fn malformed_input_never_panics() {
        let (mut a, mut b) = pair();
        let good = a.seal(StreamKind::Audio, 0, b"payload").unwrap();
        for cut in 0..good.len() {
            let _ = b.open(&good[..cut]);
        }
        let mut x = 0x1357_9BDF_0246_8ACEu64;
        for len in 0..300usize {
            let junk: Vec<u8> = (0..len).map(|_| { x ^= x << 13; x ^= x >> 7; x ^= x << 17; x as u8 }).collect();
            let _ = b.open(&junk);
        }
        assert!(b.open(&good).is_ok(), "garbage did not disturb the state");
    }

    #[test]
    fn sender_device_is_bound_so_a_third_party_key_holder_cannot_impersonate() {
        // same master, same call, but the "callee" thinks the peer is a different device
        let (call, session) = (CallId::random(), CallSessionId::random());
        let (a, b, mallory) = (DeviceId::new(), DeviceId::new(), DeviceId::new());
        let m = [7u8; 32];
        let mut caller = CallKeys::new(m, call, session, [1; 32], a, b, Role::Caller, 1);
        let mut callee_expecting_mallory = CallKeys::new(m, call, session, [1; 32], b, mallory, Role::Callee, 1);
        let w = caller.seal(StreamKind::Audio, 0, b"x").unwrap();
        assert_eq!(callee_expecting_mallory.open(&w), Err(KeyError::AuthFailed), "frame identity is authenticated (§218)");
    }
}
