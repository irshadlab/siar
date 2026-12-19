//! Deterministic simulation (§264): virtual clock, seeded loss/duplication/reordering, partitions,
//! and automatic stand-ins for the media, security and teardown layers. No threads, no sockets,
//! no wall clock: a three-hour call runs in milliseconds and replays identically from its seed.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use siar_call_protocol::*;
use siar_domain::{AccountId, DeviceId};

use crate::admission::PeerClass;
use crate::manager::{CallManager, DeviceDirectory};
use crate::negotiate::test_caps;
use crate::policy::CallPolicy;
use crate::security::{CallSecurity, SecurityFailure};
use crate::types::*;

#[derive(Default)]
pub struct TestSecurity {
    pub revoked: Mutex<HashSet<DeviceId>>,
    pub fail_accept_from: Mutex<HashSet<DeviceId>>,
    pub fail_offer_verify: AtomicBool,
}

impl CallSecurity for TestSecurity {
    fn sign_offer(&self, _: CallId, _: DeviceId, _: DeviceId, _: CallKind, _: &MediaCapabilitySet, _: Timestamp, _: Timestamp) -> Result<CallSecurityOffer, SecurityFailure> {
        Ok(CallSecurityOffer { version: 1, security_epoch: 1, ephemeral: [0; 32], auth: vec![] })
    }
    fn verify_offer(&self, _: &CallOffer) -> Result<(), SecurityFailure> {
        if self.fail_offer_verify.load(Ordering::SeqCst) { Err(SecurityFailure) } else { Ok(()) }
    }
    fn sign_accept(&self, _: &CallOffer, _: CallSessionId, _: &NegotiatedMedia) -> Result<CallSecurityAccept, SecurityFailure> {
        Ok(CallSecurityOffer { version: 1, security_epoch: 1, ephemeral: [0; 32], auth: vec![] })
    }
    fn verify_accept(&self, _: &CallOffer, a: &CallAccept) -> Result<(), SecurityFailure> {
        if self.fail_accept_from.lock().unwrap().contains(&a.accepter_device) { Err(SecurityFailure) } else { Ok(()) }
    }
    fn is_revoked(&self, d: DeviceId) -> bool {
        self.revoked.lock().unwrap().contains(&d)
    }
}

#[derive(Default)]
pub struct TestDirectory {
    accounts: Mutex<Vec<(AccountId, Vec<DeviceId>)>>,
    classes: Mutex<HashMap<AccountId, PeerClass>>,
}

impl TestDirectory {
    pub fn add(&self, account: AccountId, devices: Vec<DeviceId>, class: PeerClass) {
        self.accounts.lock().unwrap().push((account, devices));
        self.classes.lock().unwrap().insert(account, class);
    }
    pub fn set_class(&self, account: AccountId, class: PeerClass) {
        self.classes.lock().unwrap().insert(account, class);
    }
}

impl DeviceDirectory for TestDirectory {
    fn devices_of(&self, account: AccountId) -> Vec<DeviceId> {
        self.accounts.lock().unwrap().iter().find(|(a, _)| *a == account).map(|(_, d)| d.clone()).unwrap_or_default()
    }
    fn account_of(&self, device: DeviceId) -> Option<AccountId> {
        self.accounts.lock().unwrap().iter().find(|(_, d)| d.contains(&device)).map(|(a, _)| *a)
    }
    fn class_of(&self, account: AccountId) -> PeerClass {
        self.classes.lock().unwrap().get(&account).copied().unwrap_or(PeerClass::Unknown)
    }
}

pub fn caps_video() -> MediaCapabilitySet {
    use WireVideoCodec::*;
    test_caps(&[(Av1, 1280, 720, 30), (H265, 1280, 720, 30), (H264, 1280, 720, 30)], true)
}
pub fn caps_h264_only() -> MediaCapabilitySet {
    test_caps(&[(WireVideoCodec::H264, 1280, 720, 30)], false)
}

pub struct Node {
    pub device: DeviceId,
    pub account: AccountId,
    pub mgr: CallManager,
    pub log: Vec<(u64, Effect)>,
}

#[derive(Debug, Clone, Copy)]
pub struct NetCfg {
    pub loss_pct: u64,
    pub dup_pct: u64,
    pub min_delay: u64,
    pub max_delay: u64,
}

impl Default for NetCfg {
    fn default() -> Self {
        Self { loss_pct: 0, dup_pct: 0, min_delay: 10, max_delay: 10 }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Auto {
    /// On StartAudio: report LocalReady and (after the same delay) transport Connected.
    pub media: bool,
    /// On Security::Revalidate: report Revalidated.
    pub revalidate: bool,
    /// On the last pre-persist teardown step: report teardown_complete.
    pub teardown: bool,
}

enum Item {
    Frame { to: usize, from_dev: DeviceId, bytes: Vec<u8> },
    Local { node: usize, call: CallId, what: Local },
}

#[derive(Clone, Copy)]
enum Local {
    Ready,
    Connected,
    Revalidated,
    TeardownDone,
}

pub struct Net {
    pub now: u64,
    pub nodes: Vec<Node>,
    pub dir: Arc<TestDirectory>,
    pub sec: Arc<TestSecurity>,
    pub cfg: NetCfg,
    pub auto: Auto,
    pub frames: Vec<(u64, usize, usize, CallFrame)>, // (time, from node, to node, frame) as *sent*
    queue: Vec<(u64, u64, Item)>,
    order: u64,
    rng: u64,
    blocked: HashSet<(usize, usize)>,
    policy: CallPolicy,
}

impl Net {
    pub fn new(seed: u64) -> Self {
        Self::with_policy(seed, CallPolicy::default())
    }

    pub fn with_policy(seed: u64, policy: CallPolicy) -> Self {
        Self {
            now: 1_000_000,
            nodes: Vec::new(),
            dir: Arc::new(TestDirectory::default()),
            sec: Arc::new(TestSecurity::default()),
            cfg: NetCfg::default(),
            auto: Auto { media: true, revalidate: true, teardown: true },
            frames: Vec::new(),
            queue: Vec::new(),
            order: 0,
            rng: seed | 1,
            blocked: HashSet::new(),
            policy,
        }
    }

    /// One account with `devices` devices, all contacts of everyone. Returns their node indexes.
    pub fn account(&mut self, devices: usize) -> Vec<usize> {
        self.account_with(devices, PeerClass::Contact, caps_video())
    }

    pub fn account_with(&mut self, devices: usize, class: PeerClass, caps: MediaCapabilitySet) -> Vec<usize> {
        let sec: Arc<dyn CallSecurity> = self.sec.clone();
        self.account_custom(devices, class, caps, &mut |_| sec.clone())
    }

    /// Like [`Self::account_with`], but each device gets the security implementation `make`
    /// returns for it (real identities and signatures instead of the scripted one).
    pub fn account_custom(
        &mut self,
        devices: usize,
        class: PeerClass,
        caps: MediaCapabilitySet,
        make: &mut dyn FnMut(DeviceId) -> Arc<dyn CallSecurity>,
    ) -> Vec<usize> {
        let account = AccountId::new();
        let ids: Vec<DeviceId> = (0..devices).map(|_| DeviceId::new()).collect();
        self.dir.add(account, ids.clone(), class);
        let mut idx = Vec::new();
        for d in ids {
            let mgr = CallManager::new(d, self.policy.clone(), caps.clone(), make(d), self.dir.clone(), self.now);
            self.nodes.push(Node { device: d, account, mgr, log: Vec::new() });
            idx.push(self.nodes.len() - 1);
        }
        idx
    }

    fn rand(&mut self) -> u64 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        self.rng
    }

    pub fn partition(&mut self, a: usize, b: usize) {
        self.blocked.insert((a, b));
        self.blocked.insert((b, a));
    }
    pub fn heal(&mut self, a: usize, b: usize) {
        self.blocked.remove(&(a, b));
        self.blocked.remove(&(b, a));
    }

    fn node_of(&self, d: DeviceId) -> Option<usize> {
        self.nodes.iter().position(|n| n.device == d)
    }

    fn push(&mut self, at: u64, item: Item) {
        self.order += 1;
        self.queue.push((at, self.order, item));
    }

    /// Drain a node's effects: route frames, run the automatic media/security/teardown stand-ins,
    /// and keep everything else in the node's log for assertions.
    pub fn pump(&mut self, n: usize) {
        let effects = self.nodes[n].mgr.take_effects();
        for e in effects {
            match &e {
                Effect::Send(frame) => {
                    if let Some(to) = self.node_of(frame.to) {
                        self.frames.push((self.now, n, to, frame.clone()));
                        self.send_frame(n, to, frame);
                    }
                }
                Effect::Media(c, MediaAction::StartAudio(_)) if self.auto.media => {
                    let at = self.now + 20;
                    self.push(at, Item::Local { node: n, call: *c, what: Local::Ready });
                    self.push(at, Item::Local { node: n, call: *c, what: Local::Connected });
                }
                Effect::Security(c, SecurityAction::Revalidate) if self.auto.revalidate => {
                    let at = self.now + 30;
                    self.push(at, Item::Local { node: n, call: *c, what: Local::Revalidated });
                }
                Effect::Teardown(c, TeardownStep::CloseMediaStreams) if self.auto.teardown => {
                    let at = self.now + 5;
                    self.push(at, Item::Local { node: n, call: *c, what: Local::TeardownDone });
                }
                _ => {}
            }
            self.nodes[n].log.push((self.now, e));
        }
    }

    fn send_frame(&mut self, from: usize, to: usize, frame: &CallFrame) {
        if self.blocked.contains(&(from, to)) {
            return;
        }
        let bytes = frame.encode().expect("frames encode");
        let copies = if self.rand() % 100 < self.cfg.dup_pct { 2 } else { 1 };
        for _ in 0..copies {
            if self.rand() % 100 < self.cfg.loss_pct {
                continue;
            }
            let span = self.cfg.max_delay.saturating_sub(self.cfg.min_delay);
            let delay = self.cfg.min_delay + if span == 0 { 0 } else { self.rand() % (span + 1) };
            let from_dev = self.nodes[from].device;
            self.push(self.now + delay, Item::Frame { to, from_dev, bytes: bytes.clone() });
        }
    }

    pub fn pump_all(&mut self) {
        for n in 0..self.nodes.len() {
            self.pump(n);
        }
    }

    fn next_time(&self) -> Option<u64> {
        let q = self.queue.iter().map(|(t, _, _)| *t).min();
        let d = self.nodes.iter().filter_map(|n| n.mgr.next_deadline()).min();
        match (q, d) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Advance virtual time by `ms`, delivering messages and firing timers in order.
    pub fn run(&mut self, ms: u64) {
        let end = self.now + ms;
        self.pump_all();
        let mut guard = 0u64;
        loop {
            guard += 1;
            assert!(guard < 5_000_000, "simulation did not terminate");
            let Some(t) = self.next_time() else { break };
            if t > end {
                break;
            }
            self.now = self.now.max(t);
            self.deliver_due();
            for n in 0..self.nodes.len() {
                self.nodes[n].mgr.poll(self.now);
            }
            self.pump_all();
        }
        self.now = end;
        for n in 0..self.nodes.len() {
            self.nodes[n].mgr.poll(self.now);
        }
        self.pump_all();
    }

    pub fn run_until(&mut self, max_ms: u64, mut cond: impl FnMut(&Net) -> bool) -> bool {
        let end = self.now + max_ms;
        while self.now < end {
            if cond(self) {
                return true;
            }
            self.run(10);
        }
        cond(self)
    }

    fn deliver_due(&mut self) {
        loop {
            let now = self.now;
            let Some(pos) = self.queue.iter().enumerate().filter(|(_, (t, _, _))| *t <= now).min_by_key(|(_, (t, o, _))| (*t, *o)).map(|(i, _)| i) else { break };
            let (_, _, item) = self.queue.remove(pos);
            match item {
                Item::Frame { to, from_dev, bytes } => {
                    self.nodes[to].mgr.handle_bytes(now, from_dev, &bytes);
                    self.pump(to);
                }
                Item::Local { node, call, what } => {
                    let m = &mut self.nodes[node].mgr;
                    match what {
                        Local::Ready => m.media_event(now, call, MediaEvent::LocalReady),
                        Local::Connected => m.transport_event(now, call, TransportEvent::Connected),
                        Local::Revalidated => m.security_event(now, call, SecurityEvent::Revalidated),
                        Local::TeardownDone => m.teardown_complete(now, call),
                    }
                    self.pump(node);
                }
            }
        }
    }

    // ───────────────────────────────────────────────────────── assertions' helpers

    pub fn account_of(&self, n: usize) -> AccountId {
        self.nodes[n].account
    }

    pub fn log(&self, n: usize) -> Vec<&Effect> {
        self.nodes[n].log.iter().map(|(_, e)| e).collect()
    }

    pub fn events(&self, n: usize, call: CallId) -> Vec<CallEvent> {
        self.nodes[n].log.iter().filter_map(|(_, e)| match e { Effect::Event(c, ev) if *c == call => Some(*ev), _ => None }).collect()
    }

    pub fn media_actions(&self, n: usize, call: CallId) -> Vec<MediaAction> {
        self.nodes[n].log.iter().filter_map(|(_, e)| match e { Effect::Media(c, a) if *c == call => Some(a.clone()), _ => None }).collect()
    }

    pub fn history(&self, n: usize) -> Vec<CallHistoryEntry> {
        self.nodes[n].log.iter().filter_map(|(_, e)| match e { Effect::History(h) => Some(h.clone()), _ => None }).collect()
    }

    pub fn missed(&self, n: usize) -> Vec<MissedCallEvent> {
        self.nodes[n].log.iter().filter_map(|(_, e)| match e { Effect::Missed(m) => Some(m.clone()), _ => None }).collect()
    }

    pub fn state(&self, n: usize, call: CallId) -> Option<CallState> {
        self.nodes[n].mgr.view(call).map(|v| v.state)
    }

    pub fn ended_with(&self, n: usize, call: CallId) -> Option<CallEndReason> {
        self.events(n, call).into_iter().find_map(|e| match e { CallEvent::Ended(r) => Some(r), _ => None })
    }

    pub fn sent_kinds(&self, from: usize, call: CallId) -> Vec<u16> {
        self.frames.iter().filter(|(_, f, _, fr)| *f == from && fr.call_id == call).map(|(_, _, _, fr)| fr.kind).collect()
    }
}
