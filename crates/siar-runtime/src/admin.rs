//! §67–§71: the remote admin plane.
//!
//! Administration is about the *node*, never about people's messages: health, status, logs,
//! configuration and maintenance (§67). So there is no command to read message plaintext and none
//! to open a shell: both exist only to be **refused**, for every role including Owner, unless the
//! node's own local configuration has turned them on (§71). That policy is never changed by a
//! remote command.
//!
//! Every remote command goes through [`AdminGate`], in this order (§70):
//!
//! 1. **authenticated**: a signed challenge from an admin key registered on this node, separate
//!    from any messaging identity (§68). The signature is bound to this node, and each challenge
//!    nonce works once, so it cannot be replayed here or on another node;
//! 2. **authorized**: the admin's *current* role must be at least what the command needs (§69), so
//!    removing an admin takes effect on their very next command;
//! 3. **rate-limited**: reads and mutating commands have separate per-admin budgets, and repeated
//!    failed authentication locks the key out for a while;
//! 4. **audited**: the decision is recorded *before* the command may run. If the audit trail cannot
//!    be written, commands are refused (health checks excepted so liveness probes keep working).
//!
//! Time is passed in, never read, so all of this is testable. Randomness (challenge nonces) is
//! supplied by the caller for the same reason.

use std::collections::HashMap;

use ed25519_dalek::{Signature, VerifyingKey};

const AUTH_DOMAIN: &[u8] = b"siar/admin-auth/v1";
/// How long an issued challenge may be answered.
pub const CHALLENGE_TTL_MS: u64 = 30_000;
const MAX_OUTSTANDING_CHALLENGES: usize = 64;
/// Failed authentications from one key before it is locked out for the rest of the window.
pub const MAX_AUTH_FAILURES: u32 = 5;
const WINDOW_MS: u64 = 60_000;
const MAX_TRACKED_KEYS: usize = 1024;

/// Who an admin is: the hash of their public key. Unrelated to any messaging account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AdminId(pub [u8; 32]);

impl AdminId {
    #[must_use]
    pub fn from_public_key(pk: &[u8; 32]) -> Self {
        Self(*blake3::hash(pk).as_bytes())
    }
}

/// §69. Ordered: each role can do everything the one below can.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AdminRole {
    Viewer,
    Operator,
    SecurityAdmin,
    Owner,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaintenanceOp {
    Restart,
    CompactStorage,
    RotateLogs,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdminChange {
    Add { public_key: [u8; 32], role: AdminRole },
    Remove { target: AdminId },
    SetRole { target: AdminId, role: AdminRole },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdminCommand {
    Health,
    NodeStatus,
    ReadLogs,
    ReadConfig,
    Maintenance(MaintenanceOp),
    /// Changing a setting; `security_sensitive` ones (keys, trust, network exposure) need more.
    SetConfig { security_sensitive: bool },
    ReviewAudit,
    ManageAdmins(AdminChange),
    /// Refused unless the node's local policy enables it (§67).
    BrowseMessagePlaintext,
    /// Refused unless the node's local policy enables it (§71).
    RemoteShell,
}

/// Set from the node's **local** configuration. No remote command changes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdminPolicy {
    pub allow_plaintext_browse: bool,
    pub allow_remote_shell: bool,
    pub reads_per_minute: u32,
    pub mutations_per_minute: u32,
}

impl Default for AdminPolicy {
    fn default() -> Self {
        Self { allow_plaintext_browse: false, allow_remote_shell: false, reads_per_minute: 60, mutations_per_minute: 10 }
    }
}

impl AdminCommand {
    /// A fixed label for the audit trail: what was attempted, never its payload.
    #[must_use]
    pub fn label(&self) -> &'static str {
        match self {
            Self::Health => "health",
            Self::NodeStatus => "node_status",
            Self::ReadLogs => "read_logs",
            Self::ReadConfig => "read_config",
            Self::Maintenance(MaintenanceOp::Restart) => "maintenance_restart",
            Self::Maintenance(MaintenanceOp::CompactStorage) => "maintenance_compact_storage",
            Self::Maintenance(MaintenanceOp::RotateLogs) => "maintenance_rotate_logs",
            Self::SetConfig { security_sensitive: false } => "set_config",
            Self::SetConfig { security_sensitive: true } => "set_config_security",
            Self::ReviewAudit => "review_audit",
            Self::ManageAdmins(_) => "manage_admins",
            Self::BrowseMessagePlaintext => "browse_message_plaintext",
            Self::RemoteShell => "remote_shell",
        }
    }

    #[must_use]
    pub fn is_mutating(&self) -> bool {
        matches!(self, Self::Maintenance(_) | Self::SetConfig { .. } | Self::ManageAdmins(_) | Self::RemoteShell)
    }

    /// The least role that may run this, or `None` when the command is forbidden outright.
    #[must_use]
    pub fn required_role(&self, policy: &AdminPolicy) -> Option<AdminRole> {
        use AdminRole::*;
        match self {
            Self::Health | Self::NodeStatus | Self::ReadLogs | Self::ReadConfig => Some(Viewer),
            Self::Maintenance(_) | Self::SetConfig { security_sensitive: false } => Some(Operator),
            Self::SetConfig { security_sensitive: true } | Self::ReviewAudit => Some(SecurityAdmin),
            Self::ManageAdmins(_) => Some(Owner),
            // Even when enabled, only an Owner.
            Self::BrowseMessagePlaintext => policy.allow_plaintext_browse.then_some(Owner),
            Self::RemoteShell => policy.allow_remote_shell.then_some(Owner),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RegistryError {
    #[error("that admin already exists")]
    AlreadyExists,
    #[error("no such admin")]
    NotFound,
    #[error("a node must keep at least one Owner")]
    LastOwner,
}

/// The admins this node recognises. Provisioning (§72) seeds the first Owner.
#[derive(Debug, Clone)]
pub struct AdminRegistry {
    admins: HashMap<AdminId, ([u8; 32], AdminRole)>,
}

impl AdminRegistry {
    #[must_use]
    pub fn with_first_owner(public_key: [u8; 32]) -> Self {
        let mut admins = HashMap::new();
        admins.insert(AdminId::from_public_key(&public_key), (public_key, AdminRole::Owner));
        Self { admins }
    }

    #[must_use]
    pub fn role_of(&self, id: &AdminId) -> Option<AdminRole> {
        self.admins.get(id).map(|(_, r)| *r)
    }

    fn owners(&self) -> usize {
        self.admins.values().filter(|(_, r)| *r == AdminRole::Owner).count()
    }

    pub fn apply(&mut self, change: &AdminChange) -> Result<(), RegistryError> {
        match change {
            AdminChange::Add { public_key, role } => {
                let id = AdminId::from_public_key(public_key);
                if self.admins.contains_key(&id) {
                    return Err(RegistryError::AlreadyExists);
                }
                self.admins.insert(id, (*public_key, *role));
            }
            AdminChange::Remove { target } => {
                let (_, role) = self.admins.get(target).ok_or(RegistryError::NotFound)?;
                if *role == AdminRole::Owner && self.owners() == 1 {
                    return Err(RegistryError::LastOwner);
                }
                self.admins.remove(target);
            }
            AdminChange::SetRole { target, role } => {
                let (_, current) = *self.admins.get(target).ok_or(RegistryError::NotFound)?;
                if current == AdminRole::Owner && *role != AdminRole::Owner && self.owners() == 1 {
                    return Err(RegistryError::LastOwner);
                }
                if let Some(entry) = self.admins.get_mut(target) {
                    entry.1 = *role;
                }
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdminOutcome {
    Allowed,
    Unauthenticated,
    BadSignature,
    LockedOut,
    Forbidden,
    RateLimited,
}

/// One line of the admin audit trail. Labels and outcomes only: never a command's arguments,
/// never message content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdminAuditRecord {
    pub at_ms: u64,
    pub admin: Option<AdminId>,
    pub action: &'static str,
    pub outcome: AdminOutcome,
}

/// The audit record could not be durably written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the audit record could not be written")]
pub struct AuditWriteFailed;

pub trait AuditSink {
    /// `Err` means the record was **not** durably written.
    fn record(&mut self, rec: &AdminAuditRecord) -> Result<(), AuditWriteFailed>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AdminError {
    #[error("not authenticated")]
    Unauthenticated,
    #[error("too many failed attempts; try again later")]
    LockedOut,
    #[error("not permitted")]
    Forbidden,
    #[error("rate limit exceeded")]
    RateLimited,
    #[error("the audit trail is unavailable, so the command was refused")]
    AuditUnavailable,
}

/// Proof that a command passed the gate. Only [`AdminGate::authorize`] makes one (the type is
/// `non_exhaustive`, so no other crate can build it by hand).
#[derive(Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Authorized {
    pub admin: AdminId,
    pub action: &'static str,
}

#[derive(Default)]
struct Window {
    start_ms: u64,
    reads: u32,
    mutations: u32,
}

pub struct AdminGate<S: AuditSink> {
    registry: AdminRegistry,
    policy: AdminPolicy,
    sink: S,
    node_id: Vec<u8>,
    windows: HashMap<AdminId, Window>,
    failures: HashMap<AdminId, (u64, u32)>,
    challenges: HashMap<[u8; 32], u64>,
}

impl<S: AuditSink> AdminGate<S> {
    /// `node_id` binds signatures to this node.
    pub fn new(registry: AdminRegistry, policy: AdminPolicy, sink: S, node_id: Vec<u8>) -> Self {
        Self { registry, policy, sink, node_id, windows: HashMap::new(), failures: HashMap::new(), challenges: HashMap::new() }
    }

    #[must_use]
    pub fn registry(&self) -> &AdminRegistry {
        &self.registry
    }

    #[must_use]
    pub fn sink(&self) -> &S {
        &self.sink
    }

    fn audit(&mut self, at_ms: u64, admin: Option<AdminId>, action: &'static str, outcome: AdminOutcome) -> Result<(), AuditWriteFailed> {
        self.sink.record(&AdminAuditRecord { at_ms, admin, action, outcome })
    }

    /// Register a challenge nonce (the caller supplies fresh random bytes) for a client to sign.
    pub fn issue_challenge(&mut self, nonce: [u8; 32], now_ms: u64) -> Result<(), AdminError> {
        self.challenges.retain(|_, issued| now_ms.saturating_sub(*issued) < CHALLENGE_TTL_MS);
        if self.challenges.len() >= MAX_OUTSTANDING_CHALLENGES {
            return Err(AdminError::RateLimited); // bounded: an attacker cannot grow this
        }
        self.challenges.insert(nonce, now_ms);
        Ok(())
    }

    /// The exact bytes a client signs to answer `nonce` on this node.
    #[must_use]
    pub fn challenge_message(&self, nonce: &[u8; 32]) -> Vec<u8> {
        challenge_message(nonce, &self.node_id)
    }

    /// Check an answer to a challenge. The nonce is consumed whether or not the answer is good.
    pub fn authenticate(
        &mut self,
        public_key: &[u8; 32],
        nonce: &[u8; 32],
        signature: &[u8],
        now_ms: u64,
    ) -> Result<AdminId, AdminError> {
        let id = AdminId::from_public_key(public_key);
        if self.failures.len() >= MAX_TRACKED_KEYS {
            self.failures.retain(|_, (start, _)| now_ms.saturating_sub(*start) < WINDOW_MS);
            if self.failures.len() >= MAX_TRACKED_KEYS {
                return Err(AdminError::RateLimited); // too many distinct failing keys: fail closed
            }
        }
        let locked = self
            .failures
            .get(&id)
            .is_some_and(|(start, n)| now_ms.saturating_sub(*start) < WINDOW_MS && *n >= MAX_AUTH_FAILURES);
        if locked {
            let _ = self.audit(now_ms, Some(id), "authenticate", AdminOutcome::LockedOut);
            return Err(AdminError::LockedOut);
        }
        let fresh = self
            .challenges
            .remove(nonce)
            .is_some_and(|issued| now_ms.saturating_sub(issued) < CHALLENGE_TTL_MS);
        let known = self.registry.role_of(&id).is_some();
        let signed = fresh && known && verify(public_key, &challenge_message(nonce, &self.node_id), signature);
        if !signed {
            let entry = self.failures.entry(id).or_insert((now_ms, 0));
            if now_ms.saturating_sub(entry.0) >= WINDOW_MS {
                *entry = (now_ms, 0);
            }
            entry.1 += 1;
            // One outcome for unknown key, stale nonce and bad signature alike.
            let _ = self.audit(now_ms, Some(id), "authenticate", AdminOutcome::BadSignature);
            return Err(AdminError::Unauthenticated);
        }
        self.failures.remove(&id);
        self.audit(now_ms, Some(id), "authenticate", AdminOutcome::Allowed).map_err(|_| AdminError::AuditUnavailable)?;
        Ok(id)
    }

    /// Decide whether `who` may run `command` now. Their role is read **now**, so an admin
    /// removed a moment ago is refused on their next command.
    pub fn authorize(&mut self, who: &AdminId, command: &AdminCommand, now_ms: u64) -> Result<Authorized, AdminError> {
        let action = command.label();
        let Some(role) = self.registry.role_of(who) else {
            let _ = self.audit(now_ms, Some(*who), action, AdminOutcome::Unauthenticated);
            return Err(AdminError::Unauthenticated);
        };
        match command.required_role(&self.policy) {
            Some(needed) if role >= needed => {}
            _ => {
                let _ = self.audit(now_ms, Some(*who), action, AdminOutcome::Forbidden);
                return Err(AdminError::Forbidden);
            }
        }
        let (reads_cap, mutations_cap) = (self.policy.reads_per_minute, self.policy.mutations_per_minute);
        let w = self.windows.entry(*who).or_default();
        if now_ms.saturating_sub(w.start_ms) >= WINDOW_MS {
            *w = Window { start_ms: now_ms, reads: 0, mutations: 0 };
        }
        let over = if command.is_mutating() {
            w.mutations >= mutations_cap
        } else {
            w.reads >= reads_cap
        };
        if over {
            let _ = self.audit(now_ms, Some(*who), action, AdminOutcome::RateLimited);
            return Err(AdminError::RateLimited);
        }
        if command.is_mutating() {
            w.mutations += 1;
        } else {
            w.reads += 1;
        }
        // Recorded before the command may run; refused if it cannot be recorded.
        if self.audit(now_ms, Some(*who), action, AdminOutcome::Allowed).is_err() && !matches!(command, AdminCommand::Health) {
            return Err(AdminError::AuditUnavailable);
        }
        Ok(Authorized { admin: *who, action })
    }

    /// Run an already-authorized admin-management command against the registry.
    pub fn apply_admin_change(&mut self, auth: &Authorized, change: &AdminChange) -> Result<(), RegistryError> {
        debug_assert_eq!(auth.action, "manage_admins");
        self.registry.apply(change)
    }
}

fn challenge_message(nonce: &[u8; 32], node_id: &[u8]) -> Vec<u8> {
    let mut m = Vec::with_capacity(AUTH_DOMAIN.len() + 32 + 4 + node_id.len());
    m.extend(AUTH_DOMAIN);
    m.extend(nonce);
    m.extend((node_id.len() as u32).to_le_bytes());
    m.extend(node_id);
    m
}

fn verify(public_key: &[u8; 32], message: &[u8], signature: &[u8]) -> bool {
    let Ok(vk) = VerifyingKey::from_bytes(public_key) else { return false };
    let Ok(sig) = <[u8; 64]>::try_from(signature).map(|b| Signature::from_bytes(&b)) else { return false };
    vk.verify_strict(message, &sig).is_ok()
}

/// A trail that keeps records in memory (tests, and the default until a file-backed one is wired).
#[derive(Default)]
pub struct VecSink {
    pub records: Vec<AdminAuditRecord>,
    pub fail: bool,
}

impl AuditSink for VecSink {
    fn record(&mut self, rec: &AdminAuditRecord) -> Result<(), AuditWriteFailed> {
        if self.fail {
            return Err(AuditWriteFailed);
        }
        self.records.push(rec.clone());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use ed25519_dalek::{Signer, SigningKey};

    use super::*;
    use AdminRole::*;

    fn key(n: u8) -> SigningKey {
        SigningKey::from_bytes(&[n; 32])
    }
    fn pk(n: u8) -> [u8; 32] {
        key(n).verifying_key().to_bytes()
    }
    fn id(n: u8) -> AdminId {
        AdminId::from_public_key(&pk(n))
    }
    /// A node with admins: 1 = Owner, 2 = SecurityAdmin, 3 = Operator, 4 = Viewer.
    fn gate() -> AdminGate<VecSink> {
        let mut reg = AdminRegistry::with_first_owner(pk(1));
        for (n, role) in [(2, SecurityAdmin), (3, Operator), (4, Viewer)] {
            reg.apply(&AdminChange::Add { public_key: pk(n), role }).unwrap();
        }
        AdminGate::new(reg, AdminPolicy::default(), VecSink::default(), b"node-A".to_vec())
    }
    fn commands() -> Vec<AdminCommand> {
        vec![
            AdminCommand::Health,
            AdminCommand::NodeStatus,
            AdminCommand::ReadLogs,
            AdminCommand::ReadConfig,
            AdminCommand::Maintenance(MaintenanceOp::Restart),
            AdminCommand::SetConfig { security_sensitive: false },
            AdminCommand::SetConfig { security_sensitive: true },
            AdminCommand::ReviewAudit,
            AdminCommand::ManageAdmins(AdminChange::Remove { target: id(4) }),
            AdminCommand::BrowseMessagePlaintext,
            AdminCommand::RemoteShell,
        ]
    }

    #[test]
    fn each_role_gets_exactly_what_the_spec_gives_it_and_plaintext_and_shell_are_never_allowed() {
        // (command label, lowest role allowed, or None = forbidden for everyone)
        let expect: [(&str, Option<AdminRole>); 11] = [
            ("health", Some(Viewer)),
            ("node_status", Some(Viewer)),
            ("read_logs", Some(Viewer)),
            ("read_config", Some(Viewer)),
            ("maintenance_restart", Some(Operator)),
            ("set_config", Some(Operator)),
            ("set_config_security", Some(SecurityAdmin)),
            ("review_audit", Some(SecurityAdmin)),
            ("manage_admins", Some(Owner)),
            ("browse_message_plaintext", None),
            ("remote_shell", None),
        ];
        for (cmd, (label, lowest)) in commands().iter().zip(expect) {
            assert_eq!(cmd.label(), label);
            for (n, role) in [(4, Viewer), (3, Operator), (2, SecurityAdmin), (1, Owner)] {
                let mut g = gate(); // fresh budgets each time
                let allowed = g.authorize(&id(n), cmd, 0).is_ok();
                assert_eq!(allowed, lowest.is_some_and(|l| role >= l), "{role:?} on {label}");
            }
        }
    }

    #[test]
    fn local_policy_can_enable_plaintext_or_shell_but_only_for_an_owner() {
        let policy = AdminPolicy { allow_plaintext_browse: true, allow_remote_shell: true, ..AdminPolicy::default() };
        let reg = {
            let mut r = AdminRegistry::with_first_owner(pk(1));
            r.apply(&AdminChange::Add { public_key: pk(2), role: SecurityAdmin }).unwrap();
            r
        };
        let mut g = AdminGate::new(reg, policy, VecSink::default(), b"n".to_vec());
        assert!(g.authorize(&id(1), &AdminCommand::BrowseMessagePlaintext, 0).is_ok());
        assert!(g.authorize(&id(1), &AdminCommand::RemoteShell, 0).is_ok());
        assert_eq!(g.authorize(&id(2), &AdminCommand::BrowseMessagePlaintext, 0), Err(AdminError::Forbidden));
        assert_eq!(g.authorize(&id(2), &AdminCommand::RemoteShell, 0), Err(AdminError::Forbidden));
    }

    #[test]
    fn an_unknown_or_removed_admin_is_refused_on_the_very_next_command() {
        let mut g = gate();
        assert!(g.authorize(&id(3), &AdminCommand::NodeStatus, 0).is_ok());
        let owner = g.authorize(&id(1), &AdminCommand::ManageAdmins(AdminChange::Remove { target: id(3) }), 0).unwrap();
        g.apply_admin_change(&owner, &AdminChange::Remove { target: id(3) }).unwrap();
        assert_eq!(g.authorize(&id(3), &AdminCommand::NodeStatus, 1), Err(AdminError::Unauthenticated));
        assert_eq!(g.authorize(&id(99), &AdminCommand::Health, 1), Err(AdminError::Unauthenticated));
    }

    #[test]
    fn reads_and_mutations_have_separate_per_admin_budgets_that_refill() {
        let mut g = gate();
        let read = AdminCommand::ReadLogs;
        let write = AdminCommand::Maintenance(MaintenanceOp::RotateLogs);
        for _ in 0..60 {
            assert!(g.authorize(&id(3), &read, 100).is_ok());
        }
        assert_eq!(g.authorize(&id(3), &read, 100), Err(AdminError::RateLimited));
        // Reads being exhausted does not starve mutations, nor another admin.
        for _ in 0..10 {
            assert!(g.authorize(&id(3), &write, 100).is_ok());
        }
        assert_eq!(g.authorize(&id(3), &write, 100), Err(AdminError::RateLimited));
        assert!(g.authorize(&id(2), &read, 100).is_ok());
        // A new window restores the budget.
        assert!(g.authorize(&id(3), &read, 100 + WINDOW_MS).is_ok());
        assert!(g.authorize(&id(3), &write, 100 + WINDOW_MS).is_ok());
    }

    #[test]
    fn every_decision_is_audited_with_a_label_and_outcome_only() {
        let mut g = gate();
        let _ = g.authorize(&id(4), &AdminCommand::NodeStatus, 5);
        let _ = g.authorize(&id(4), &AdminCommand::ReviewAudit, 6);
        let _ = g.authorize(&id(99), &AdminCommand::Health, 7);
        let _ = g.authorize(&id(1), &AdminCommand::RemoteShell, 8);
        let recs = &g.sink().records;
        let got: Vec<_> = recs.iter().map(|r| (r.action, r.outcome)).collect();
        assert_eq!(
            got,
            [
                ("node_status", AdminOutcome::Allowed),
                ("review_audit", AdminOutcome::Forbidden),
                ("health", AdminOutcome::Unauthenticated),
                ("remote_shell", AdminOutcome::Forbidden),
            ]
        );
        assert_eq!((recs[0].at_ms, recs[0].admin), (5, Some(id(4))));
    }

    #[test]
    fn if_the_audit_trail_cannot_be_written_commands_are_refused_except_health() {
        let mut g = gate();
        g.sink.fail = true;
        assert_eq!(g.authorize(&id(1), &AdminCommand::ReadLogs, 0), Err(AdminError::AuditUnavailable));
        assert_eq!(
            g.authorize(&id(1), &AdminCommand::Maintenance(MaintenanceOp::Restart), 0),
            Err(AdminError::AuditUnavailable)
        );
        assert!(g.authorize(&id(1), &AdminCommand::Health, 0).is_ok(), "liveness probes keep working");
        // A denial is still a denial even when it cannot be recorded.
        assert_eq!(g.authorize(&id(4), &AdminCommand::ReviewAudit, 0), Err(AdminError::Forbidden));
    }

    #[test]
    fn a_node_always_keeps_an_owner_and_only_owners_can_change_admins() {
        let mut g = gate();
        let reg = &mut g.registry;
        assert_eq!(reg.apply(&AdminChange::Remove { target: id(1) }), Err(RegistryError::LastOwner));
        assert_eq!(
            reg.apply(&AdminChange::SetRole { target: id(1), role: Viewer }),
            Err(RegistryError::LastOwner)
        );
        reg.apply(&AdminChange::Add { public_key: pk(5), role: Owner }).unwrap();
        reg.apply(&AdminChange::SetRole { target: id(1), role: Viewer }).unwrap();
        assert_eq!(reg.role_of(&id(1)), Some(Viewer));
        assert_eq!(reg.apply(&AdminChange::Remove { target: id(5) }), Err(RegistryError::LastOwner));
        assert_eq!(reg.apply(&AdminChange::Add { public_key: pk(5), role: Viewer }), Err(RegistryError::AlreadyExists));
        assert_eq!(reg.apply(&AdminChange::Remove { target: id(77) }), Err(RegistryError::NotFound));
        // A SecurityAdmin cannot promote themselves or anyone.
        let cmd = AdminCommand::ManageAdmins(AdminChange::SetRole { target: id(2), role: Owner });
        assert_eq!(g.authorize(&id(2), &cmd, 0), Err(AdminError::Forbidden));
    }

    fn answer(g: &mut AdminGate<VecSink>, signer: &SigningKey, nonce: [u8; 32], now: u64) -> Result<AdminId, AdminError> {
        let msg = g.challenge_message(&nonce);
        let sig = signer.sign(&msg).to_bytes();
        g.authenticate(&signer.verifying_key().to_bytes(), &nonce, &sig, now)
    }

    #[test]
    fn a_signed_challenge_authenticates_once_and_only_for_this_node() {
        let mut g = gate();
        g.issue_challenge([7; 32], 0).unwrap();
        assert_eq!(answer(&mut g, &key(3), [7; 32], 100), Ok(id(3)));
        // Replaying the same nonce fails: it was consumed.
        assert_eq!(answer(&mut g, &key(3), [7; 32], 200), Err(AdminError::Unauthenticated));
        // A signature made for another node does not verify here.
        g.issue_challenge([8; 32], 0).unwrap();
        let other_node_msg = challenge_message(&[8; 32], b"node-B");
        let sig = key(3).sign(&other_node_msg).to_bytes();
        assert_eq!(g.authenticate(&pk(3), &[8; 32], &sig, 100), Err(AdminError::Unauthenticated));
    }

    #[test]
    fn unknown_keys_expired_challenges_garbage_and_never_issued_nonces_all_fail_alike() {
        let mut g = gate();
        g.issue_challenge([1; 32], 0).unwrap();
        assert_eq!(answer(&mut g, &key(50), [1; 32], 10), Err(AdminError::Unauthenticated), "unregistered key");
        g.issue_challenge([2; 32], 0).unwrap();
        assert_eq!(answer(&mut g, &key(3), [2; 32], CHALLENGE_TTL_MS + 1), Err(AdminError::Unauthenticated), "expired");
        assert_eq!(answer(&mut g, &key(3), [3; 32], 10), Err(AdminError::Unauthenticated), "never issued");
        g.issue_challenge([4; 32], 0).unwrap();
        assert_eq!(g.authenticate(&pk(3), &[4; 32], &[0; 10], 10), Err(AdminError::Unauthenticated), "short signature");
        g.issue_challenge([5; 32], 0).unwrap();
        let mut sig = key(3).sign(&g.challenge_message(&[5; 32])).to_bytes();
        sig[0] ^= 1;
        assert_eq!(g.authenticate(&pk(3), &[5; 32], &sig, 10), Err(AdminError::Unauthenticated), "tampered signature");
    }

    #[test]
    fn repeated_failures_lock_the_key_out_even_against_a_correct_answer_until_the_window_passes() {
        let mut g = gate();
        for i in 0..MAX_AUTH_FAILURES {
            g.issue_challenge([i as u8; 32], 0).unwrap();
            let _ = g.authenticate(&pk(3), &[i as u8; 32], &[0; 64], 10);
        }
        g.issue_challenge([100; 32], 0).unwrap();
        assert_eq!(answer(&mut g, &key(3), [100; 32], 20), Err(AdminError::LockedOut));
        g.issue_challenge([101; 32], WINDOW_MS).unwrap();
        assert_eq!(answer(&mut g, &key(3), [101; 32], WINDOW_MS + 10), Ok(id(3)));
        // Other admins were never affected.
        g.issue_challenge([102; 32], 0).unwrap();
        assert_eq!(answer(&mut g, &key(4), [102; 32], 20), Ok(id(4)));
    }

    #[test]
    fn outstanding_challenges_are_bounded() {
        let mut g = gate();
        for i in 0..MAX_OUTSTANDING_CHALLENGES {
            let mut n = [0u8; 32];
            n[0] = i as u8;
            g.issue_challenge(n, 0).unwrap();
        }
        assert_eq!(g.issue_challenge([255; 32], 0), Err(AdminError::RateLimited));
        assert!(g.issue_challenge([255; 32], CHALLENGE_TTL_MS + 1).is_ok(), "expired ones are reclaimed");
    }
}
