//! Part 07 §122-§130 as executable tests: compatibility matrix, golden cases,
//! downgrade simulation, malformed sets and large sets. (Property tests, §124,
//! live in `properties.rs`; fuzz targets are tracked in the DoD audit.)

use siar_capability::descriptor::{
    BoundedBytes, CapabilityDescriptor, CapabilityParameters as P, CapabilityRequirement as R,
};
use siar_capability::dtn_extension::{self as dtn, DtnExtensionNegotiator};
use siar_capability::error::CapabilityNegotiationError as E;
use siar_capability::extension::ExtensionNegotiator;
use siar_capability::fallback::plan_dtn;
use siar_capability::hash::CapabilitySetHash;
use siar_capability::id::{CapabilityId, CapabilityNamespace as N, NamespaceId};
use siar_capability::negotiate::negotiate;
use siar_capability::policy::CapabilityPolicy;
use siar_capability::preference::choose_by_preference;
use siar_capability::registry::{
    CapabilityDefinition, CapabilityDependency, CapabilityRegistry, ParameterSchema, SecurityClass,
};
use siar_capability::set::{CapabilitySet, CapabilitySetError, MAX_CAPABILITIES_PER_SET};
use siar_capability::transcript::{confirm, HandshakeNonce, NegotiationHash};
use siar_capability::version::CapabilityVersion;

const V1: CapabilityVersion = CapabilityVersion::new(1, 0);
const MESSAGING: CapabilityId = CapabilityId::new(N::Messaging, 1);
const FILES: CapabilityId = CapabilityId::new(N::Files, 1);
const SECURITY: CapabilityId = CapabilityId::new(N::Security, 1);

fn d(id: CapabilityId, req: R, p: P) -> CapabilityDescriptor {
    CapabilityDescriptor::new(id, V1, req, p)
}

fn set(items: &[CapabilityDescriptor]) -> CapabilitySet {
    CapabilitySet::from_descriptors(items.iter().cloned()).unwrap()
}

fn registry_defining(ids: &[CapabilityId]) -> CapabilityRegistry {
    let mut r = CapabilityRegistry::new();
    for id in ids {
        r.register(CapabilityDefinition {
            id: *id,
            name: "test",
            max_version: V1,
            parameter_schema: ParameterSchema::None,
            security_class: SecurityClass::Functional,
        });
    }
    r
}

fn run(l: &CapabilitySet, r: &CapabilitySet) -> Result<CapabilitySet, E> {
    negotiate(l, r, &CapabilityRegistry::new(), &CapabilityPolicy::new())
}

// ------------------------------------------------------------- §122

#[test]
fn compatibility_matrix() {
    // messaging/1 + messaging/1 → works
    let m = set(&[d(MESSAGING, R::Optional, P::None)]);
    assert!(run(&m, &m).unwrap().contains(&MESSAGING));

    // files/1 + none → messaging only
    let with_files = set(&[
        d(MESSAGING, R::Optional, P::None),
        d(FILES, R::Optional, P::None),
    ]);
    let got = run(&with_files, &m).unwrap();
    assert!(got.contains(&MESSAGING) && !got.contains(&FILES));

    // AV1 HW + H264 HW vs H264 HW only → H264
    assert_eq!(
        choose_by_preference(&["av1-hw", "h264-hw"], &["h264-hw"], |_| true),
        Some("h264-hw")
    );

    // DTN spray + DTN direct-only → direct-only DTN
    let spray = DtnExtensionNegotiator::new(1 << 20);
    let direct_only = set(&[
        d(
            CapabilityId::new(N::Dtn, dtn::DIRECT_ONLY),
            R::Required,
            P::None,
        ),
        d(
            CapabilityId::new(N::Dtn, dtn::MAX_BUNDLE_SIZE),
            R::Required,
            P::U32(1 << 20),
        ),
    ]);
    let plan = plan_dtn(
        &spray
            .negotiate(&direct_only, &CapabilityPolicy::new())
            .unwrap(),
    )
    .unwrap();
    assert!(!plan.spray_wait && !plan.blob_chunks && !plan.gateway_handoff);
}

// ------------------------------------------------------------- §123

/// Pins one negotiation end to end: inputs, policy, the exact negotiated set and
/// the hash of its canonical encoding. A change to any of these must be deliberate.
#[test]
fn golden_negotiation_case() {
    let local = set(&[
        d(MESSAGING, R::Optional, P::None),
        d(FILES, R::Optional, P::U32(4 << 20)),
        d(CapabilityId::new(N::Dtn, 1), R::Optional, P::None),
        d(CapabilityId::new(N::Presence, 1), R::Optional, P::None),
    ]);
    let remote = set(&[
        d(MESSAGING, R::Optional, P::None),
        d(FILES, R::Optional, P::U32(1 << 20)),
        d(CapabilityId::new(N::Presence, 1), R::Optional, P::None),
        d(CapabilityId::new(N::Media, 9), R::Optional, P::None),
    ]);
    let mut policy = CapabilityPolicy::new();
    policy.disable_user(CapabilityId::new(N::Presence, 1));

    let got = negotiate(&local, &remote, &CapabilityRegistry::new(), &policy).unwrap();
    let ids: Vec<_> = got.iter().map(|x| (x.id, x.parameters.clone())).collect();
    assert_eq!(ids, vec![(MESSAGING, P::None), (FILES, P::U32(1 << 20))]);
    assert_eq!(CapabilitySetHash::of(&got).to_string(), GOLDEN_HASH);
}
const GOLDEN_HASH: &str = "638b73e4f9854ba5347d8487976d75d4bb2a26c009a1cff0d067eacfb7e522b9";

// ------------------------------------------------------------- §126

#[test]
fn stripping_an_optional_security_capability_is_detected_by_the_transcript() {
    let a = set(&[
        d(MESSAGING, R::Optional, P::None),
        d(SECURITY, R::Optional, P::None),
    ]);
    let b = a.clone();
    let nonce = HandshakeNonce::from_bytes([7; 16]);

    // Honest run: both sides see the same offers and agree.
    let sel = run(&a, &b).unwrap();
    let honest_a = NegotiationHash::compute(&a, &b, &sel, nonce);
    let honest_b = NegotiationHash::compute(&b, &a, &sel, nonce);
    assert_eq!(confirm(honest_a, honest_b), Ok(()));

    // Attacker strips the security capability from A's advertisement on its way to B.
    let a_stripped = set(&[d(MESSAGING, R::Optional, P::None)]);
    let sel_b = run(&b, &a_stripped).unwrap();
    assert!(!sel_b.contains(&SECURITY));
    let b_sees = NegotiationHash::compute(&a_stripped, &b, &sel_b, nonce);
    assert_eq!(confirm(honest_a, b_sees), Err(E::TranscriptMismatch));
}

#[test]
fn stripping_a_required_security_capability_fails_negotiation_outright() {
    let registry = registry_defining(&[MESSAGING, SECURITY]);
    let b_requires = set(&[
        d(MESSAGING, R::Optional, P::None),
        d(SECURITY, R::Required, P::None),
    ]);
    let a_stripped = set(&[d(MESSAGING, R::Optional, P::None)]);
    let got = negotiate(
        &b_requires,
        &a_stripped,
        &registry,
        &CapabilityPolicy::new(),
    );
    assert_eq!(got, Err(E::MissingRequired(SECURITY)));
}

// ------------------------------------------------------------- §127

#[test]
fn malformed_sets_are_rejected_deterministically() {
    // duplicate ids, whether or not versions conflict
    let conflicting = [
        d(FILES, R::Optional, P::None),
        CapabilityDescriptor::new(FILES, CapabilityVersion::new(2, 0), R::Optional, P::None),
    ];
    assert_eq!(
        CapabilitySet::from_descriptors(conflicting),
        Err(CapabilitySetError::DuplicateCapability(FILES))
    );

    // too many entries
    let many = (0..=MAX_CAPABILITIES_PER_SET as u32)
        .map(|i| d(CapabilityId::new(N::Platform, i), R::Optional, P::None));
    assert!(matches!(
        CapabilitySet::from_descriptors(many),
        Err(CapabilitySetError::TooManyCapabilities { .. })
    ));

    // oversized parameter
    assert!(BoundedBytes::new(vec![0; 4096]).is_err());

    // unknown *required* capability is a failure, never silently ignored
    let unknown_required = set(&[d(CapabilityId::new(N::Platform, 77), R::Required, P::None)]);
    assert_eq!(
        negotiate(
            &unknown_required,
            &CapabilitySet::new(),
            &CapabilityRegistry::new(),
            &CapabilityPolicy::new()
        ),
        Err(E::MissingRequired(CapabilityId::new(N::Platform, 77)))
    );

    // a range that cannot overlap is dropped when optional (not a crash, not a wrong value)
    let range = |min, max| set(&[d(FILES, R::Optional, P::RangeU32 { min, max })]);
    assert!(!run(&range(1, 4), &range(9, 12)).unwrap().contains(&FILES));
}

#[test]
fn dependency_cycles_are_found_and_acyclic_graphs_are_not_flagged() {
    let (a, b, c) = (FILES, MESSAGING, SECURITY);
    let mut r = registry_defining(&[a, b, c]);
    r.register_dependency(CapabilityDependency {
        capability: a,
        requires: b,
    });
    r.register_dependency(CapabilityDependency {
        capability: b,
        requires: c,
    });
    assert_eq!(r.dependency_cycle(), None);
    r.register_dependency(CapabilityDependency {
        capability: c,
        requires: a,
    });
    assert!(r.dependency_cycle().is_some());

    // a self-dependency is a cycle too
    let mut s = registry_defining(&[a]);
    s.register_dependency(CapabilityDependency {
        capability: a,
        requires: a,
    });
    assert_eq!(s.dependency_cycle(), Some(a));
}

// ------------------------------------------------------------- §128

#[test]
fn hundreds_of_capabilities_negotiate_canonically_and_fast() {
    const N_CAPS: u32 = 400;
    let build = |rev: bool, step: u32| {
        let mut ids: Vec<u32> = (0..N_CAPS).filter(|i| i % step != 1).collect();
        if rev {
            ids.reverse();
        }
        set(&ids
            .into_iter()
            .map(|i| {
                d(
                    CapabilityId::new(N::Application(NamespaceId(42)), i),
                    R::Optional,
                    P::U32(i),
                )
            })
            .collect::<Vec<_>>())
    };
    let (l, r) = (build(false, 2), build(true, 3));
    let started = std::time::Instant::now();
    let fwd = run(&l, &r).unwrap();
    let swapped = run(&r, &l).unwrap();
    // generous: this is per session, not per packet (§129); it only has to stay far from quadratic blow-up
    assert!(
        started.elapsed() < std::time::Duration::from_millis(500),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(fwd, swapped, "symmetric");
    assert!(fwd.len() > 100 && fwd.len() <= MAX_CAPABILITIES_PER_SET);
    // canonical: insertion order of the inputs did not leak into the encoding
    assert_eq!(CapabilitySetHash::of(&fwd), CapabilitySetHash::of(&swapped));
    assert!(fwd.iter().zip(fwd.iter().skip(1)).all(|(x, y)| x.id < y.id));
}

// ------------------------------------------------------------- §119

#[test]
fn a_plugin_cannot_overwrite_an_existing_capability_definition() {
    let mut r = registry_defining(&[FILES]);
    let imposter = CapabilityDefinition {
        id: FILES,
        name: "imposter",
        max_version: V1,
        parameter_schema: ParameterSchema::U32,
        security_class: SecurityClass::Critical,
    };
    assert!(r.try_register(imposter).is_err());
    assert_eq!(
        r.definition(&FILES).unwrap().name,
        "test",
        "the original is untouched"
    );
    let fresh = CapabilityDefinition {
        id: SECURITY,
        name: "ok",
        max_version: V1,
        parameter_schema: ParameterSchema::None,
        security_class: SecurityClass::Functional,
    };
    assert!(r.try_register(fresh).is_ok());
}
