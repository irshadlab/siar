use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use siar_call_core::testkit::caps_video;
use siar_call_core::DeviceDirectory as _;
use siar_call_core::*;
use siar_call_protocol::*;
use siar_call_security::{DeviceCallSecurity, DeviceKeyDirectory, HistoryVault};
use siar_crypto::{DeviceIdentity, PeerTrustState};
use siar_domain::{AccountId, DeviceId};
use siar_identity_multidevice::{
    DeviceCapabilitySet, DeviceCertificate, DeviceDirectory, DeviceDirectoryEntry, DeviceStatus, IdentityError, RootIdentityKey,
};
use siar_storage::{CallRecordRepository, StoolapCallRecordRepository, KIND_HISTORY};

use crate::{CallDirectory, CallStore};

struct Dev {
    id: DeviceId,
    ident: Arc<DeviceIdentity>,
}

struct Account {
    root: RootIdentityKey,
    id: AccountId,
    devs: Vec<Dev>,
}

impl Account {
    fn new(n: usize) -> Self {
        Self { root: RootIdentityKey::generate(), id: AccountId::new(), devs: (0..n).map(|_| Dev { id: DeviceId::new(), ident: Arc::new(DeviceIdentity::generate()) }).collect() }
    }

    fn entry(&self, i: usize, generation: u64, status: DeviceStatus, caps: DeviceCapabilitySet, expires: Option<u64>) -> DeviceDirectoryEntry {
        let d = &self.devs[i];
        DeviceDirectoryEntry {
            device_id: d.id,
            certificate: DeviceCertificate::issue(&self.root, self.id, d.id, d.ident.verifying_key().to_bytes(), 1_000, expires, caps, generation),
            status,
            transport_endpoints: vec![],
        }
    }

    fn directory(&self, generation: u64, entries: Vec<DeviceDirectoryEntry>) -> DeviceDirectory {
        DeviceDirectory::sign(&self.root, self.id, generation, entries)
    }

    fn all_active(&self, generation: u64) -> DeviceDirectory {
        let e = (0..self.devs.len()).map(|i| self.entry(i, generation, DeviceStatus::Active, DeviceCapabilitySet::ALL, None)).collect();
        self.directory(generation, e)
    }
}

fn clock(start: u64) -> (Arc<AtomicU64>, Arc<dyn Fn() -> u64 + Send + Sync>) {
    let t = Arc::new(AtomicU64::new(start));
    let t2 = t.clone();
    (t, Arc::new(move || t2.load(Ordering::SeqCst)))
}

// ───────────────────────────────────────────────────────────────── directory

#[test]
fn only_active_certified_unexpired_realtime_devices_are_offered_calls() {
    let a = Account::new(5);
    let (now, clk) = clock(10_000);
    let dir = CallDirectory::new(clk);
    let entries = vec![
        a.entry(0, 1, DeviceStatus::Active, DeviceCapabilitySet::ALL, None),
        a.entry(1, 1, DeviceStatus::Revoked, DeviceCapabilitySet::ALL, None),
        a.entry(2, 1, DeviceStatus::Active, DeviceCapabilitySet::SEND_MESSAGE, None), // no realtime media: a headless relay
        a.entry(3, 1, DeviceStatus::Active, DeviceCapabilitySet::ALL, Some(20_000)),
        a.entry(4, 1, DeviceStatus::Expired, DeviceCapabilitySet::ALL, None),
    ];
    dir.accept_directory(a.directory(1, entries), &a.root.root_public_key()).unwrap();
    assert_eq!(dir.devices_of(a.id), vec![a.devs[0].id, a.devs[3].id]);
    now.store(25_000, Ordering::SeqCst); // device 3's certificate expires
    assert_eq!(dir.devices_of(a.id), vec![a.devs[0].id], "expiry is checked at lookup time, not only at acceptance");
    assert!(dir.devices_of(AccountId::new()).is_empty());
}

#[test]
fn account_of_key_lookup_and_revocation_agree_and_absence_is_not_trust() {
    let a = Account::new(3);
    let (_, clk) = clock(10_000);
    let dir = CallDirectory::new(clk);
    let e = vec![
        a.entry(0, 1, DeviceStatus::Active, DeviceCapabilitySet::ALL, None),
        a.entry(1, 1, DeviceStatus::Revoked, DeviceCapabilitySet::ALL, None),
        a.entry(2, 1, DeviceStatus::Active, DeviceCapabilitySet::SEND_MESSAGE, None),
    ];
    dir.accept_directory(a.directory(1, e), &a.root.root_public_key()).unwrap();
    assert_eq!(dir.account_of(a.devs[0].id), Some(a.id));
    assert_eq!(dir.account_of(DeviceId::new()), None);
    assert_eq!(dir.verifying_key(a.devs[0].id), Some(a.devs[0].ident.verifying_key()), "the certified key, nothing else");
    assert!(!dir.is_revoked(a.devs[0].id));
    for i in [1, 2] {
        assert!(dir.is_revoked(a.devs[i].id), "device {i}");
        assert!(dir.verifying_key(a.devs[i].id).is_none(), "a signature from device {i} must never be trusted");
    }
    assert!(dir.is_revoked(DeviceId::new()), "an unknown device is untrusted, not fine");
}

#[test]
fn forged_rolled_back_and_forked_directories_are_refused() {
    let a = Account::new(2);
    let (_, clk) = clock(10_000);
    let dir = CallDirectory::new(clk);
    let root = a.root.root_public_key();
    dir.accept_directory(a.all_active(5), &root).unwrap();

    // signed by someone else's root key
    let mallory = Account { root: RootIdentityKey::generate(), id: a.id, devs: vec![] };
    let forged = mallory.directory(6, vec![]);
    assert!(matches!(dir.accept_directory(forged, &root), Err(IdentityError::DirectorySignatureInvalid)));
    // a tampered body under the genuine signature
    let mut tampered = a.all_active(6);
    tampered.devices[0].status = DeviceStatus::Revoked;
    assert!(matches!(dir.accept_directory(tampered, &root), Err(IdentityError::DirectorySignatureInvalid)));
    // an *older* but genuine directory (attacker replays the time before a device was revoked)
    assert!(matches!(dir.accept_directory(a.all_active(4), &root), Err(IdentityError::RollbackRejected { .. })));
    // two different directories claiming generation 5
    let e = vec![a.entry(0, 5, DeviceStatus::Active, DeviceCapabilitySet::ALL, None)];
    assert!(matches!(dir.accept_directory(a.directory(5, e), &root), Err(IdentityError::IdentityForkDetected { .. })));
    // the same one re-sent is harmless
    dir.accept_directory(a.all_active(5), &root).ok();
    assert_eq!(dir.devices_of(a.id).len(), 2, "nothing the attacker sent changed who can ring");
}

#[test]
fn a_newer_directory_that_revokes_a_device_takes_effect_immediately() {
    let a = Account::new(2);
    let (_, clk) = clock(10_000);
    let dir = CallDirectory::new(clk);
    let root = a.root.root_public_key();
    dir.accept_directory(a.all_active(1), &root).unwrap();
    assert!(!dir.is_revoked(a.devs[1].id));
    let e = vec![
        a.entry(0, 2, DeviceStatus::Active, DeviceCapabilitySet::ALL, None),
        a.entry(1, 2, DeviceStatus::Revoked, DeviceCapabilitySet::ALL, None),
    ];
    dir.accept_directory(a.directory(2, e), &root).unwrap();
    assert!(dir.is_revoked(a.devs[1].id));
    assert_eq!(dir.devices_of(a.id), vec![a.devs[0].id]);
}

#[test]
fn trust_states_map_to_call_admission_classes() {
    let (_, clk) = clock(0);
    let dir = CallDirectory::new(clk);
    let who = AccountId::new();
    assert_eq!(dir.class_of(who), PeerClass::Unknown, "never heard of: unknown, not trusted");
    for (state, want) in [
        (PeerTrustState::Unknown, PeerClass::Unknown),
        (PeerTrustState::Seen, PeerClass::Unknown),
        (PeerTrustState::Verified, PeerClass::Contact),
        (PeerTrustState::Trusted, PeerClass::Contact),
        (PeerTrustState::Revoked, PeerClass::Blocked),
        (PeerTrustState::Blocked, PeerClass::Blocked),
    ] {
        dir.set_trust(who, state);
        assert_eq!(dir.class_of(who), want, "{state:?}");
    }
}

#[test]
fn the_real_call_handshake_trusts_exactly_what_the_signed_directory_says() {
    let alice = Account::new(1);
    let bob = Account::new(1);
    let (_, clk) = clock(10_000);
    let dir = Arc::new(CallDirectory::new(clk));
    dir.accept_directory(alice.all_active(1), &alice.root.root_public_key()).unwrap();
    dir.accept_directory(bob.all_active(1), &bob.root.root_public_key()).unwrap();

    let (da, db) = (alice.devs[0].id, bob.devs[0].id);
    let sec_a = DeviceCallSecurity::new(alice.devs[0].ident.clone(), da, dir.clone(), 1);
    let sec_b = DeviceCallSecurity::new(bob.devs[0].ident.clone(), db, dir.clone(), 1);
    let caps = caps_video();
    let (c, e) = (Timestamp(1_000), Timestamp(61_000));
    let call = CallId::random();
    let so = sec_a.sign_offer(call, da, db, CallKind::Video, &caps, c, e).unwrap();
    let offer = CallOffer { call_id: call, caller: da, callee: db, kind: CallKind::Video, media_caps: caps, security: so, created_at: c, expires_at: e };
    assert!(sec_b.verify_offer(&offer).is_ok(), "a genuine, active caller is believed");

    // Alice's account owner revokes her device: the next directory generation says so
    let e2 = vec![alice.entry(0, 2, DeviceStatus::Revoked, DeviceCapabilitySet::ALL, None)];
    dir.accept_directory(alice.directory(2, e2), &alice.root.root_public_key()).unwrap();
    assert!(sec_b.verify_offer(&offer).is_err(), "the very same offer no longer verifies once its device is revoked");
    assert!(sec_a.sign_offer(CallId::random(), da, db, CallKind::Audio, &caps_video(), c, e).is_err(), "and the revoked device cannot sign new ones");
}

#[test]
fn the_call_controller_runs_on_this_directory() {
    // CallManager only needs the trait; prove the adapter satisfies it end to end for ringing
    let (alice, bob) = (Account::new(1), Account::new(2));
    let (_, clk) = clock(10_000);
    let dir = Arc::new(CallDirectory::new(clk));
    dir.accept_directory(alice.all_active(1), &alice.root.root_public_key()).unwrap();
    dir.accept_directory(bob.all_active(1), &bob.root.root_public_key()).unwrap();
    dir.set_trust(alice.id, PeerTrustState::Trusted);
    dir.set_trust(bob.id, PeerTrustState::Trusted);
    let sec = Arc::new(DeviceCallSecurity::new(alice.devs[0].ident.clone(), alice.devs[0].id, dir.clone(), 1));
    let mut mgr = CallManager::new(alice.devs[0].id, CallPolicy::default(), caps_video(), sec, dir, 10_000);
    mgr.start_call(10_000, bob.id, CallKind::Audio).unwrap();
    let offers = mgr.take_effects().into_iter().filter(|e| matches!(e, Effect::Send(_))).count();
    assert_eq!(offers, 2, "one offer per active device of Bob's account");
}

// ───────────────────────────────────────────────────────────────── history store

fn store_with(repo: Arc<dyn CallRecordRepository>, ident: &DeviceIdentity) -> CallStore {
    CallStore::new(repo, HistoryVault::from_identity(ident))
}

fn entry(n: u8, ended: u64, peer: AccountId) -> CallHistoryEntry {
    CallHistoryEntry {
        call_id: CallId::from_bytes([n; 16]), peer, direction: CallDirection::Outgoing, kind: CallKind::Video,
        started_at: Timestamp(ended - 60_000), connected_at: Some(Timestamp(ended - 55_000)), ended_at: Timestamp(ended), end_reason: CallEndReason::LocalHangup,
    }
}

fn mem_repo() -> Arc<StoolapCallRecordRepository> {
    Arc::new(StoolapCallRecordRepository::new(siar_storage::open_in_memory().unwrap()))
}

#[test]
fn history_missed_and_journal_roundtrip_and_sort_newest_first() {
    let ident = DeviceIdentity::generate();
    let s = store_with(mem_repo(), &ident);
    let peer = AccountId::new();
    for (n, t) in [(1u8, 5_000_000u64), (2, 9_000_000), (3, 7_000_000)] {
        s.record_history(&entry(n, t, peer)).unwrap();
    }
    let (h, bad) = s.history().unwrap();
    assert_eq!(bad, 0);
    assert_eq!(h.iter().map(|e| e.ended_at.0).collect::<Vec<_>>(), vec![9_000_000, 7_000_000, 5_000_000]);
    assert_eq!(h[0], entry(2, 9_000_000, peer));

    let m = MissedCallEvent { call_id: CallId::from_bytes([9; 16]), caller: peer, kind: CallKind::Audio, timestamp: Timestamp(42) };
    s.record_missed(&m).unwrap();
    assert_eq!(s.missed().unwrap(), vec![m]);

    let j = JournalEntry { call_id: CallId::from_bytes([7; 16]), peer, direction: CallDirection::Incoming, kind: CallKind::Audio, started_at: Timestamp(1), connected_at: None };
    s.journal_upsert(&j).unwrap();
    assert_eq!(s.journal().unwrap(), vec![j.clone()]);
    s.journal_remove(j.call_id).unwrap();
    assert!(s.journal().unwrap().is_empty());
    // history and journal for one call are independent records
    s.record_history(&entry(7, 8_000_000, peer)).unwrap();
    assert_eq!(s.history().unwrap().0.len(), 4);
}

#[test]
fn nothing_identifying_is_stored_in_the_clear() {
    let ident = DeviceIdentity::generate();
    let repo = mem_repo();
    let s = store_with(repo.clone(), &ident);
    let peer = AccountId::new();
    s.record_history(&entry(1, 5_000_000, peer)).unwrap();
    let peer_hex: String = peer.as_uuid().as_bytes().iter().map(|b| format!("{b:02x}")).collect();
    for (id, sealed) in repo.list(KIND_HISTORY).unwrap() {
        assert!(!sealed.contains(&peer_hex), "the peer account id appears in the stored record");
        assert!(!id.contains(&peer_hex));
    }
    // the same entry stored twice produces different ciphertext (random nonce)
    let first = repo.list(KIND_HISTORY).unwrap()[0].1.clone();
    s.record_history(&entry(1, 5_000_000, peer)).unwrap();
    assert_ne!(repo.list(KIND_HISTORY).unwrap()[0].1, first);
}

#[test]
fn a_corrupt_record_is_skipped_and_counted_and_another_devices_key_reads_nothing() {
    let ident = DeviceIdentity::generate();
    let repo = mem_repo();
    let s = store_with(repo.clone(), &ident);
    let peer = AccountId::new();
    for n in 1..=3u8 {
        s.record_history(&entry(n, 1_000_000 * u64::from(n) + 100_000, peer)).unwrap();
    }
    // flip one hex digit of one record in place
    let (id, sealed) = repo.list(KIND_HISTORY).unwrap().remove(0);
    let mut bytes = sealed.into_bytes();
    let mid = bytes.len() / 2;
    bytes[mid] = if bytes[mid] == b'0' { b'1' } else { b'0' };
    repo.put(&id, KIND_HISTORY, &String::from_utf8(bytes).unwrap()).unwrap();
    // and garbage that is not even hex
    repo.put("zz", KIND_HISTORY, "not-hex!").unwrap();
    let (h, bad) = s.history().unwrap();
    assert_eq!((h.len(), bad), (2, 2), "two good records survive, two bad ones are counted, no failure");

    let other = store_with(repo, &DeviceIdentity::generate());
    let (h, bad) = other.history().unwrap();
    assert!(h.is_empty() && bad >= 3, "a different device's key cannot read this history");
}

#[test]
fn deleting_a_call_clearing_history_and_reopening_a_file_database() {
    let ident = DeviceIdentity::generate();
    let dir = std::env::temp_dir().join(format!("siar-callstore-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("calls.db");
    let peer = AccountId::new();
    let j = JournalEntry { call_id: CallId::from_bytes([5; 16]), peer, direction: CallDirection::Outgoing, kind: CallKind::Video, started_at: Timestamp(9), connected_at: Some(Timestamp(10)) };
    {
        let repo = Arc::new(StoolapCallRecordRepository::new(siar_storage::open(path.to_str().unwrap()).unwrap()));
        let s = store_with(repo, &ident);
        s.record_history(&entry(1, 5_000_000, peer)).unwrap();
        s.record_history(&entry(2, 6_000_000, peer)).unwrap();
        s.journal_upsert(&j).unwrap(); // "crash": never removed
    }
    let repo = Arc::new(StoolapCallRecordRepository::new(siar_storage::open(path.to_str().unwrap()).unwrap()));
    let s = store_with(repo, &ident);
    assert_eq!(s.history().unwrap().0.len(), 2, "history survives a restart");
    assert_eq!(s.journal().unwrap(), vec![j], "so does the crash journal");
    s.delete_call(CallId::from_bytes([1; 16])).unwrap();
    assert_eq!(s.history().unwrap().0.len(), 1);
    s.clear_history().unwrap();
    assert!(s.history().unwrap().0.is_empty());
    assert_eq!(s.journal().unwrap().len(), 1, "clearing history does not erase the crash journal");
    std::fs::remove_dir_all(dir).ok();
}
