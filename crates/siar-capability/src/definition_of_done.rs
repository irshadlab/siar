//! §162 Definition of Done as an executable audit, in the style of the other
//! Part crates: each criterion names its evidence (modules in this crate) and
//! says plainly what is *not* done. A test checks every piece of evidence is a
//! real module, so the table cannot drift from the code.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Done,
    /// Built and tested here; `missing` says what is still open.
    Partial,
}

#[derive(Debug, Clone, Copy)]
pub struct Criterion {
    pub text: &'static str,
    pub status: Status,
    /// Modules of this crate that implement/prove it.
    pub evidence: &'static [&'static str],
    /// Empty when `Done`.
    pub missing: &'static str,
}

const fn done(text: &'static str, evidence: &'static [&'static str]) -> Criterion {
    Criterion {
        text,
        status: Status::Done,
        evidence,
        missing: "",
    }
}

const fn partial(
    text: &'static str,
    evidence: &'static [&'static str],
    missing: &'static str,
) -> Criterion {
    Criterion {
        text,
        status: Status::Partial,
        evidence,
        missing,
    }
}

/// §162's twenty bullets, in the spec's order.
pub const CRITERIA: [Criterion; 20] = [
    done("peers do not rely on app version to infer feature support", &["negotiate", "advertisement"]),
    done("capability advertisements are authenticated", &["advertisement"]),
    done("required and optional capabilities behave differently", &["negotiate", "failure"]),
    done("unknown optional capabilities do not break compatibility", &["negotiate"]),
    done("unknown required capabilities fail safely", &["registry", "negotiate"]),
    done("version ranges negotiate deterministically", &["version", "negotiate", "direction"]),
    done("security capabilities respect a minimum local security floor", &["security"]),
    done("downgrade attempts are detectable", &["security", "transcript"]),
    done("file transfer negotiates chunk/resume/parallel limits", &["files_extension", "fallback"]),
    done("DTN negotiates relay/bundle capabilities", &["dtn_extension", "fallback"]),
    done("media negotiates codec direction and implementation", &["media_extension", "direction"]),
    done("device-specific capability differences are preserved", &["device_view"]),
    partial(
        "routing can filter paths by required capabilities",
        &["route_filter"],
        "the filter exists; Part 03's route engine does not call it yet",
    ),
    done("capability cache is treated only as a hint", &["cache", "trust", "snapshot"]),
    done("dynamic capability updates are versioned", &["epoch"]),
    done("capability payload sizes are bounded", &["descriptor", "set", "snapshot", "lazy"]),
    done("canonical transcript hashing exists", &["transcript", "hash"]),
    partial(
        "the desktop UI consumes simplified derived capability state",
        &["ui_adapter"],
        "the adapter exists (the spec says Dioxus; the desktop is now Slint); no UI calls it yet",
    ),
    partial(
        "custom third-party namespaces can register capabilities safely",
        &["registry"],
        "`try_register` refuses an existing id (§119) but nothing yet gates third-party registration behind a plugin permission (Part 24)",
    ),
    partial(
        "property/fuzz/golden/interoperability tests exist",
        &["fuzz_entry"],
        "property, golden, downgrade, malformed and large-set tests exist and a cargo-fuzz target is wired (`fuzz/capability_decode`, not run here: it needs nightly); no cross-implementation interoperability suite (Part 23)",
    ),
];

pub fn counts() -> (usize, usize) {
    let done = CRITERIA.iter().filter(|c| c.status == Status::Done).count();
    (done, CRITERIA.len() - done)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_piece_of_evidence_is_a_real_public_module() {
        let lib = include_str!("lib.rs");
        for c in CRITERIA {
            assert!(!c.evidence.is_empty(), "{}", c.text);
            for m in c.evidence {
                assert!(
                    lib.contains(&format!("pub mod {m};")),
                    "`{m}` is not a module ({})",
                    c.text
                );
            }
        }
    }

    #[test]
    fn partial_items_say_what_is_missing_and_done_items_do_not() {
        for c in CRITERIA {
            assert_eq!(
                c.status == Status::Partial,
                !c.missing.is_empty(),
                "{}",
                c.text
            );
        }
    }

    #[test]
    fn the_audit_reports_16_done_and_4_partial() {
        assert_eq!(counts(), (16, 4));
    }
}
