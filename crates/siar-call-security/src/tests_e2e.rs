//! Real identities, real signatures, real keys, running inside the real call controller on the
//! simulated network (Part 29 §245: security revocation; §27–30, §103, §217–218).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use ed25519_dalek::VerifyingKey;
use siar_call_core::testkit::*;
use siar_call_core::*;
use siar_call_protocol::*;
use siar_crypto::DeviceIdentity;
use siar_domain::DeviceId;

use crate::*;

#[derive(Default)]
pub(crate) struct Registry {
    pub(crate) keys: Mutex<HashMap<DeviceId, VerifyingKey>>,
    pub(crate) revoked: Mutex<HashSet<DeviceId>>,
}

impl DeviceKeyDirectory for Registry {
    fn verifying_key(&self, d: DeviceId) -> Option<VerifyingKey> {
        self.keys.lock().unwrap().get(&d).copied()
    }
    fn is_revoked(&self, d: DeviceId) -> bool {
        self.revoked.lock().unwrap().contains(&d)
    }
}

pub(crate) struct World {
    pub(crate) net: Net,
    pub(crate) reg: Arc<Registry>,
    pub(crate) sec: HashMap<DeviceId, Arc<DeviceCallSecurity>>,
    pub(crate) keys: Vec<HashMap<CallId, CallKeys>>,
    cursor: Vec<usize>,
}

fn binding(call: CallId) -> [u8; 32] {
    *blake3::hash(call.as_bytes()).as_bytes()
}

impl World {
    pub(crate) fn new(seed: u64) -> Self {
        Self { net: Net::new(seed), reg: Arc::new(Registry::default()), sec: HashMap::new(), keys: Vec::new(), cursor: Vec::new() }
    }

    pub(crate) fn account(&mut self, devices: usize) -> Vec<usize> {
        let reg = self.reg.clone();
        let mut made: Vec<(DeviceId, Arc<DeviceCallSecurity>)> = Vec::new();
        let idx = self.net.account_custom(devices, PeerClass::Contact, caps_video(), &mut |d| {
            let id = Arc::new(DeviceIdentity::generate());
            reg.keys.lock().unwrap().insert(d, id.verifying_key());
            let s = Arc::new(DeviceCallSecurity::new(id, d, reg.clone(), 1));
            made.push((d, s.clone()));
            s
        });
        for (d, s) in made {
            self.sec.insert(d, s);
        }
        for _ in &idx {
            self.keys.push(HashMap::new());
            self.cursor.push(0);
        }
        idx
    }

    /// Apply the controller's security instructions the way the media layer would.
    fn process(&mut self, peer_of: &dyn Fn(usize) -> usize) {
        for n in 0..self.net.nodes.len() {
            let new: Vec<Effect> = self.net.nodes[n].log[self.cursor[n]..].iter().map(|(_, e)| e.clone()).collect();
            self.cursor[n] = self.net.nodes[n].log.len();
            for e in new {
                let Effect::Security(call, action) = e else { continue };
                let me = self.net.nodes[n].device;
                let peer = self.net.nodes[peer_of(n)].device;
                match action {
                    SecurityAction::DeriveKeys { session } => {
                        if let Some(k) = self.keys[n].get_mut(&call) {
                            k.rebind(session, binding(call)); // reconnect: same call, new session
                        } else {
                            let k = self.sec[&me].derive_keys(call, peer, session, binding(call)).expect("handshake completed");
                            self.keys[n].insert(call, k);
                        }
                    }
                    SecurityAction::Rekey { epoch } => {
                        if let Some(k) = self.keys[n].get_mut(&call) {
                            k.ratchet_to(epoch).expect("plausible epoch");
                        }
                    }
                    SecurityAction::Revalidate => {}
                }
            }
        }
    }

    pub(crate) fn run(&mut self, ms: u64, peer_of: &dyn Fn(usize) -> usize) {
        let mut left = ms;
        while left > 0 {
            let step = left.min(1_000);
            self.net.run(step);
            self.process(peer_of);
            left -= step;
        }
    }
}

pub(crate) fn two() -> (World, usize, usize) {
    let mut w = World::new(7);
    let a = w.account(1)[0];
    let b = w.account(1)[0];
    (w, a, b)
}

pub(crate) fn peer2(a: usize, b: usize) -> impl Fn(usize) -> usize {
    move |n| if n == a { b } else { a }
}

pub(crate) fn start(w: &mut World, a: usize, b: usize, kind: CallKind) -> CallId {
    let peer_account = w.net.account_of(b);
    let now = w.net.now;
    let id = w.net.nodes[a].mgr.start_call(now, peer_account, kind).unwrap();
    w.net.pump(a);
    let p = peer2(a, b);
    assert!(w.net.run_until(5_000, |n| n.state(b, id) == Some(CallState::RingingIncoming)));
    let now = w.net.now;
    w.net.nodes[b].mgr.command(now, id, CallCommand::Accept).unwrap();
    w.net.pump(b);
    for _ in 0..200 {
        w.run(50, &p);
        if w.net.state(a, id) == Some(CallState::Active) && w.net.state(b, id) == Some(CallState::Active) {
            return id;
        }
    }
    panic!("call did not become active");
}

#[test]
fn a_real_signed_call_connects_and_media_frames_flow_both_ways_for_every_stream() {
    let (mut w, a, b) = two();
    let id = start(&mut w, a, b, CallKind::Video);
    let (ka, kb) = {
        let (x, y) = w.keys.split_at_mut(b.max(a));
        let (lo, hi) = (&mut x[a.min(b)], &mut y[0]);
        if a < b { (lo, hi) } else { (hi, lo) }
    };
    let (ka, kb) = (ka.get_mut(&id).expect("caller keys"), kb.get_mut(&id).expect("callee keys"));
    for s in [StreamKind::Audio, StreamKind::Video, StreamKind::ScreenShare, StreamKind::Control] {
        let w1 = ka.seal(s, 1, b"caller says hi").unwrap();
        assert_eq!(kb.open(&w1).unwrap().plaintext, b"caller says hi");
        let w2 = kb.seal(s, 2, b"callee says hi").unwrap();
        assert_eq!(ka.open(&w2).unwrap().plaintext, b"callee says hi");
    }
    assert_eq!(ka.session(), kb.session(), "both sides agreed on the media session");
    assert_eq!(w.sec[&w.net.nodes[a].device].tracked_handshakes(), 0, "no handshake material left behind");
    assert_eq!(w.sec[&w.net.nodes[b].device].tracked_handshakes(), 0);
}

#[test]
fn two_calls_between_the_same_devices_have_unrelated_keys() {
    let (mut w, a, b) = two();
    let id1 = start(&mut w, a, b, CallKind::Audio);
    let f1 = w.keys[a].get_mut(&id1).unwrap().seal(StreamKind::Audio, 0, b"call one").unwrap();
    let p = peer2(a, b);
    let now = w.net.now;
    w.net.nodes[a].mgr.command(now, id1, CallCommand::Hangup).unwrap();
    w.net.pump(a);
    w.run(30_000, &p);
    let id2 = start(&mut w, a, b, CallKind::Audio);
    assert_ne!(id1, id2);
    assert!(w.keys[b].get_mut(&id2).unwrap().open(&f1).is_err(), "a frame from call 1 must not open under call 2's keys");
}

#[test]
fn an_attacker_in_the_middle_who_swaps_the_ephemeral_key_breaks_the_signature() {
    let (w, a, b) = two();
    let (da, db) = (w.net.nodes[a].device, w.net.nodes[b].device);
    let sa = w.sec[&da].clone();
    let sb = w.sec[&db].clone();
    let call = CallId::random();
    let caps = caps_video();
    let (c, e) = (Timestamp(1_000), Timestamp(61_000));
    let so = sa.sign_offer(call, da, db, CallKind::Video, &caps, c, e).unwrap();
    let offer = CallOffer { call_id: call, caller: da, callee: db, kind: CallKind::Video, media_caps: caps, security: so, created_at: c, expires_at: e };
    sb.verify_offer(&offer).expect("the honest offer verifies");

    let mut tampered = offer.clone();
    tampered.security.ephemeral[0] ^= 1; // MITM substitutes its own DH key
    assert!(sb.verify_offer(&tampered).is_err());
    let mut kind_changed = offer.clone();
    kind_changed.kind = CallKind::Audio;
    assert!(sb.verify_offer(&kind_changed).is_err(), "call kind is signed");
    let mut caps_changed = offer.clone();
    caps_changed.media_caps.video.pop();
    assert!(sb.verify_offer(&caps_changed).is_err(), "offered media is signed");
    let mut expiry = offer.clone();
    expiry.expires_at = Timestamp(e.0 + 1);
    assert!(sb.verify_offer(&expiry).is_err(), "expiry is signed: an offer cannot be revived");
    let mut other_callee = offer.clone();
    other_callee.callee = DeviceId::new();
    assert!(sb.verify_offer(&other_callee).is_err(), "wrong callee");
    let mut other_call = offer.clone();
    other_call.call_id = CallId::random();
    assert!(sb.verify_offer(&other_call).is_err(), "call id is signed");
    let mut short_sig = offer.clone();
    short_sig.security.auth.truncate(63);
    assert!(sb.verify_offer(&short_sig).is_err());
}

#[test]
fn an_accept_is_bound_to_its_offer_media_session_and_device() {
    let (w, a, b) = two();
    let (da, db) = (w.net.nodes[a].device, w.net.nodes[b].device);
    let (sa, sb) = (w.sec[&da].clone(), w.sec[&db].clone());
    let make = |sa: &DeviceCallSecurity| {
        let call = CallId::random();
        let caps = caps_video();
        let (c, e) = (Timestamp(1_000), Timestamp(61_000));
        let so = sa.sign_offer(call, da, db, CallKind::Video, &caps, c, e).unwrap();
        CallOffer { call_id: call, caller: da, callee: db, kind: CallKind::Video, media_caps: caps, security: so, created_at: c, expires_at: e }
    };
    let media = siar_call_core::negotiate::negotiate(&caps_video(), &caps_video(), CallKind::Video, Default::default()).unwrap();
    let offer = make(&sa);
    let session = CallSessionId::random();
    let acc_sec = sb.sign_accept(&offer, session, &media).unwrap();
    let accept = CallAccept { call_id: offer.call_id, accepter_device: db, session_id: session, selected_media: media.clone(), security: acc_sec.clone() };

    // different media than what was signed
    let mut bad_media = accept.clone();
    bad_media.selected_media.video.as_mut().unwrap().max_width = 1;
    assert!(sa.verify_accept(&offer, &bad_media).is_err(), "negotiated media is signed");
    // different session id
    let mut bad_session = accept.clone();
    bad_session.session_id = CallSessionId::random();
    assert!(sa.verify_accept(&offer, &bad_session).is_err(), "session id is signed");
    // claimed from another device
    let mut bad_dev = accept.clone();
    bad_dev.accepter_device = DeviceId::new();
    assert!(sa.verify_accept(&offer, &bad_dev).is_err());
    // an accept captured from another call does not verify against this one
    let other_offer = make(&sa);
    let other_acc = sb.sign_accept(&other_offer, session, &media).unwrap();
    let replayed = CallAccept { call_id: offer.call_id, accepter_device: db, session_id: session, selected_media: media.clone(), security: other_acc };
    assert!(sa.verify_accept(&offer, &replayed).is_err(), "an accept replayed from another call");
    // the honest one verifies (once: the ephemeral secret is consumed)
    assert!(sa.verify_accept(&offer, &accept).is_ok());
    assert!(sa.verify_accept(&offer, &accept).is_err(), "no second handshake from the same offer");
}

#[test]
fn a_correctly_signed_offer_with_a_low_order_public_key_is_refused() {
    let (w, a, b) = two();
    let (da, db) = (w.net.nodes[a].device, w.net.nodes[b].device);
    let (sa, sb) = (w.sec[&da].clone(), w.sec[&db].clone());
    let caps = caps_video();
    let (c, e) = (Timestamp(1_000), Timestamp(61_000));
    // the identity-point-ish keys a malicious peer would pick to force a known shared secret
    for poison in [[0u8; 32], { let mut p = [0u8; 32]; p[0] = 1; p }] {
        let call = CallId::random();
        let so = sa.sign_offer_with_public(call, da, db, CallKind::Audio, &caps, c, e, poison);
        let offer = CallOffer { call_id: call, caller: da, callee: db, kind: CallKind::Audio, media_caps: caps.clone(), security: so, created_at: c, expires_at: e };
        assert!(sb.verify_offer(&offer).is_ok(), "the signature is valid: only the key is poison");
        assert!(sb.sign_accept(&offer, CallSessionId::random(), &NegotiatedMedia::default()).is_err(), "poison {poison:?} must not yield a handshake");
        assert_eq!(sb.tracked_handshakes(), 0, "and must leave nothing behind");
    }
}

#[test]
fn a_revoked_caller_cannot_start_a_call_and_a_revoked_callee_cannot_win_one() {
    let (mut w, a, b) = two();
    let (da, db) = (w.net.nodes[a].device, w.net.nodes[b].device);
    w.reg.revoked.lock().unwrap().insert(da);
    let peer_account = w.net.account_of(b);
    let now = w.net.now;
    assert_eq!(w.net.nodes[a].mgr.start_call(now, peer_account, CallKind::Audio), Err(CallError::SecurityFailure), "a revoked device cannot even sign an offer");
    w.reg.revoked.lock().unwrap().remove(&da);

    let id = {
        let now = w.net.now;
        let id = w.net.nodes[a].mgr.start_call(now, peer_account, CallKind::Audio).unwrap();
        w.net.pump(a);
        id
    };
    assert!(w.net.run_until(5_000, |n| n.state(b, id) == Some(CallState::RingingIncoming)));
    w.reg.revoked.lock().unwrap().insert(db); // the callee's device is revoked while it rings
    let now = w.net.now;
    w.net.nodes[b].mgr.command(now, id, CallCommand::Accept).ok();
    w.net.pump(b);
    w.run(10_000, &peer2(a, b));
    assert_ne!(w.net.state(a, id), Some(CallState::Active), "the caller must not accept a revoked device");
}

#[test]
fn revoking_the_peer_mid_call_kills_the_keys_and_ends_the_call() {
    let (mut w, a, b) = two();
    let id = start(&mut w, a, b, CallKind::Audio);
    let db = w.net.nodes[b].device;
    let frame = w.keys[b].get_mut(&id).unwrap().seal(StreamKind::Audio, 0, b"last words").unwrap();
    w.reg.revoked.lock().unwrap().insert(db);
    let now = w.net.now;
    w.net.nodes[a].mgr.device_revoked(now, db);
    w.net.pump(a);
    w.keys[a].get_mut(&id).unwrap().revoke(); // what the media layer does on a revocation event
    w.run(30_000, &peer2(a, b));
    assert_eq!(w.net.ended_with(a, id), Some(CallEndReason::SecurityError));
    assert_eq!(w.keys[a].get_mut(&id).unwrap().open(&frame), Err(KeyError::Revoked), "no media from a revoked device after revocation");
}

#[test]
fn a_long_call_rekeys_every_ten_minutes_without_dropping_a_single_frame() {
    let (mut w, a, b) = two();
    let id = start(&mut w, a, b, CallKind::Video);
    let p = peer2(a, b);
    let mut delivered = 0u64;
    let mut ts = 0u32;
    for _minute in 0..60 {
        for _sec in 0..60 {
            w.run(1_000, &p);
            ts = ts.wrapping_add(1);
            // 50 audio packets/s and a video frame every second, both directions
            for _ in 0..50 {
                let f = w.keys[a].get_mut(&id).unwrap().seal(StreamKind::Audio, ts, b"opus").unwrap();
                w.keys[b].get_mut(&id).unwrap().open(&f).expect("audio frame must open across rekeys");
                delivered += 1;
            }
            let f = w.keys[b].get_mut(&id).unwrap().seal(StreamKind::Video, ts, &[7u8; 1200]).unwrap();
            w.keys[a].get_mut(&id).unwrap().open(&f).expect("video frame must open across rekeys");
            delivered += 1;
        }
    }
    assert_eq!(delivered, 60 * 60 * 51);
    let epoch_a = w.keys[a][&id].epoch();
    assert!((6..=8).contains(&epoch_a), "one hour ≈ 6 rekeys on top of epoch 1: epoch {epoch_a}");
    assert_eq!(w.keys[a][&id].epoch(), w.keys[b][&id].epoch(), "both sides converged on the same epoch");
}

#[test]
fn after_a_reconnect_the_media_keys_are_rebound_to_the_new_session() {
    let (mut w, a, b) = two();
    let id = start(&mut w, a, b, CallKind::Audio);
    let p = peer2(a, b);
    let old_frame = w.keys[a].get_mut(&id).unwrap().seal(StreamKind::Audio, 0, b"before outage").unwrap();
    let old_session = w.keys[a][&id].session();
    let now = w.net.now;
    for n in [a, b] {
        w.net.nodes[n].mgr.transport_event(now, id, TransportEvent::PathLost);
        w.net.pump(n);
    }
    w.run(3_000, &p);
    let now = w.net.now;
    for n in [a, b] {
        w.net.nodes[n].mgr.transport_event(now, id, TransportEvent::PathRestored);
        w.net.pump(n);
    }
    w.run(5_000, &p);
    assert_eq!(w.net.state(a, id), Some(CallState::Active));
    assert_ne!(w.keys[a][&id].session(), old_session, "new CallSessionId");
    assert_eq!(w.keys[a][&id].session(), w.keys[b][&id].session(), "both sides rebound to the same session");
    let f = w.keys[a].get_mut(&id).unwrap().seal(StreamKind::Audio, 1, b"after outage").unwrap();
    assert_eq!(w.keys[b].get_mut(&id).unwrap().open(&f).unwrap().plaintext, b"after outage");
    assert!(w.keys[b].get_mut(&id).unwrap().open(&old_frame).is_err(), "pre-outage frames are not valid in the new session");
}

#[test]
fn multi_device_offer_derives_keys_only_for_the_winner_and_wipes_the_rest() {
    let mut w = World::new(9);
    let a = w.account(1)[0];
    let devs = w.account(3);
    let peer_account = w.net.account_of(devs[0]);
    let now = w.net.now;
    let id = w.net.nodes[a].mgr.start_call(now, peer_account, CallKind::Audio).unwrap();
    w.net.pump(a);
    let da = w.net.nodes[a].device;
    assert_eq!(w.sec[&da].tracked_handshakes(), 3, "one ephemeral secret per offered device");
    assert!(w.net.run_until(5_000, |n| devs.iter().all(|d| n.state(*d, id) == Some(CallState::RingingIncoming))));
    let now = w.net.now;
    w.net.nodes[devs[2]].mgr.command(now, id, CallCommand::Accept).unwrap();
    w.net.pump(devs[2]);
    let winner = devs[2];
    let peer_of = move |n: usize| if n == a { winner } else { a };
    for _ in 0..100 {
        w.run(50, &peer_of);
        if w.net.state(a, id) == Some(CallState::Active) {
            break;
        }
    }
    assert_eq!(w.net.state(a, id), Some(CallState::Active));
    assert_eq!(w.sec[&da].tracked_handshakes(), 0, "the other two devices' secrets are gone");
    let (ka, kw) = (w.keys[a].remove(&id).unwrap(), w.keys[winner].remove(&id).unwrap());
    let (mut ka, mut kw) = (ka, kw);
    let f = ka.seal(StreamKind::Audio, 0, b"to the winner").unwrap();
    assert_eq!(kw.open(&f).unwrap().plaintext, b"to the winner");
}

#[test]
fn unanswered_calls_do_not_accumulate_handshake_state() {
    let (mut w, a, b) = two();
    let da = w.net.nodes[a].device;
    for _ in 0..100 {
        let pa = w.net.account_of(b);
        let now = w.net.now;
        if let Ok(id) = w.net.nodes[a].mgr.start_call(now, pa, CallKind::Audio) {
            w.net.pump(a);
            w.net.nodes[a].mgr.command(now, id, CallCommand::Cancel).ok();
            w.net.pump(a);
            w.run(2_000, &peer2(a, b));
        }
    }
    assert!(w.sec[&da].tracked_handshakes() <= 64, "bounded: {}", w.sec[&da].tracked_handshakes());
}

#[test]
fn call_history_is_encrypted_at_rest_authenticated_and_indexable_by_call_id() {
    let ident = DeviceIdentity::generate();
    let vault = HistoryVault::from_identity(&ident);
    let e = CallHistoryEntry {
        call_id: CallId::random(), peer: siar_domain::AccountId::new(), direction: CallDirection::Incoming, kind: CallKind::Video,
        started_at: Timestamp(1), connected_at: Some(Timestamp(5)), ended_at: Timestamp(65), end_reason: CallEndReason::RemoteHangup,
    };
    let rec = vault.seal_entry(&e);
    assert_eq!(vault.open_entry(&rec).unwrap(), e);
    assert_eq!(&rec[1..17], e.call_id.as_bytes(), "record is indexable by call id without decrypting");
    let peer_bytes = *e.peer.as_uuid().as_bytes();
    assert!(!rec.windows(16).any(|w| w == peer_bytes), "the peer account id must not appear in cleartext");
    // tampering anywhere is detected, including the cleartext call id and the record kind
    for i in 0..rec.len() {
        let mut t = rec.clone();
        t[i] ^= 1;
        assert!(vault.open_entry(&t).is_err(), "bit flip at {i}");
    }
    // another device's vault cannot read it
    assert!(HistoryVault::from_identity(&DeviceIdentity::generate()).open_entry(&rec).is_err());
    // a missed-call record is a different kind: cannot be passed off as a history entry
    let m = MissedCallEvent { call_id: e.call_id, caller: e.peer, kind: CallKind::Audio, timestamp: Timestamp(9) };
    let mrec = vault.seal_missed(&m);
    assert_eq!(vault.open_missed(&mrec).unwrap(), m);
    assert!(vault.open_entry(&mrec).is_err() && vault.open_missed(&rec).is_err());
    // same entry sealed twice differs (random nonce)
    assert_ne!(vault.seal_entry(&e), rec);
    assert!(vault.open_entry(&rec[..10]).is_err());
}
