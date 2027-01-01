//! Emergency alerts to saved contacts.
//!
//! Delivery is the ordinary end-to-end encrypted text path, so an alert gets
//! the outbox, retries and multi-device fan-out that messages already have.
//! Recipients see a clearly labelled message; there is no separate siren or
//! broadcast to strangers.

use std::collections::HashSet;

use siar_domain::{ConversationId, MessageText};
use siar_emergency::kind::EmergencyMessageKind;
use siar_emergency::report::{GeoPoint, LocationSharing, MAX_SHORT_NOTE_BYTES};
use siar_emergency::ReportId;
use siar_event_log::envelope::EventOrigin;
use siar_messaging::PeerTicket;
use siar_ui_model::NoticeLevel;
use siar_ui_state::EmergencyKind;

use crate::core::Core;
use crate::peers::conversation_for;

fn describe(kind: EmergencyKind) -> (&'static str, EmergencyMessageKind) {
    use EmergencyKind as K;
    use EmergencyMessageKind as M;
    match kind {
        K::Sos => ("SOS — I need help", M::Sos),
        K::Safe => ("I am safe", M::Safe),
        K::Medical => ("I need medical help", M::NeedMedicalHelp),
        K::Trapped => ("I am trapped", M::Trapped),
        K::Food => ("I need food", M::NeedFood),
        K::Water => ("I need water", M::NeedWater),
        K::Shelter => ("I need shelter", M::NeedShelter),
        K::Evacuate => ("Evacuation notice", M::EvacuationNotice),
        K::Hazard => ("Hazard warning", M::HazardAlert),
    }
}

/// `location` is (latitude, longitude) in millionths of a degree.
fn compose(
    label: &str,
    note: &str,
    location: Option<(i32, i32)>,
) -> Result<(String, LocationSharing), &'static str> {
    let mut text = format!("🆘 {label}");
    let note = note.trim();
    if note.len() > MAX_SHORT_NOTE_BYTES {
        return Err("The note is too long.");
    }
    if !note.is_empty() {
        text.push('\n');
        text.push_str(note);
    }
    let sharing = match location {
        None => LocationSharing::None,
        Some((lat, lon)) => {
            if lat.unsigned_abs() > 90_000_000 || lon.unsigned_abs() > 180_000_000 {
                return Err("That location isn’t valid.");
            }
            let point = GeoPoint {
                latitude: f64::from(lat) / 1e6,
                longitude: f64::from(lon) / 1e6,
            };
            text.push_str(&format!(
                "\nLocation: {:.6}, {:.6}",
                point.latitude, point.longitude
            ));
            LocationSharing::PreciseOneTime(point)
        }
    };
    Ok((text, sharing))
}

impl Core {
    pub(crate) async fn send_emergency(
        &self,
        kind: EmergencyKind,
        note: String,
        location: Option<(i32, i32)>,
    ) {
        let (label, wire_kind) = describe(kind);
        let composed = compose(label, &note, location).and_then(|(text, sharing)| {
            MessageText::parse(text)
                .map(|t| (t, sharing))
                .map_err(|_| "That alert couldn’t be composed.")
        });
        let (text, sharing) = match composed {
            Ok(c) => c,
            Err(why) => {
                self.hub.notify(NoticeLevel::Warning, why);
                return;
            }
        };

        // One conversation per person; fan-out covers their other devices.
        let mut seen = HashSet::new();
        let recipients: Vec<(ConversationId, String, PeerTicket)> = self.hub.read(|s| {
            s.contacts
                .ordered()
                .iter()
                .filter(|c| seen.insert(c.account_id))
                .filter_map(|c| {
                    let t = PeerTicket::decode(&c.ticket_text).ok()?;
                    Some((conversation_for(&t), c.display_name.clone(), t))
                })
                .collect()
        });
        if recipients.is_empty() {
            self.hub.notify(
                NoticeLevel::Warning,
                "Save at least one contact to send alerts to.",
            );
            return;
        }

        if let Some(audit) = &self.audit {
            let note = (!note.trim().is_empty()).then(|| note.trim().to_owned());
            if let Err(e) = siar_emergency_service::EmergencyReportService::new()
                .with_event_log(audit.store().clone())
                .create_report(
                    ReportId::new(),
                    wire_kind,
                    self.local_account,
                    sharing,
                    None,
                    note,
                    EventOrigin::LocalDevice(self.my_device),
                )
                .await
            {
                tracing::warn!(error = %e, "couldn’t record the alert");
            }
        }

        let total = recipients.len();
        let mut queued = 0;
        for (conversation, name, peer) in recipients {
            debug_assert_eq!(conversation, conversation_for(&peer));
            self.peers().register(peer.clone());
            self.hub.update(|s| {
                s.ensure_conversation(conversation, name, siar_ui_state::ConversationKind::Direct);
                s.sendable.insert(conversation);
            });
            if self.send_text_to(conversation, &peer, text.clone()).await {
                queued += 1;
            }
        }
        let level = if queued == total {
            NoticeLevel::Success
        } else {
            NoticeLevel::Warning
        };
        self.hub.notify(
            level,
            format!("Alert queued for {queued} of {total} contacts."),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alert_text_carries_note_and_location_and_rejects_bad_input() {
        let (text, sharing) =
            compose("SOS", " 3rd floor ", Some((12_500_000, -7_250_000))).unwrap();
        assert_eq!(text, "🆘 SOS\n3rd floor\nLocation: 12.500000, -7.250000");
        assert!(matches!(sharing, LocationSharing::PreciseOneTime(_)));
        assert!(compose("SOS", "", Some((91_000_000, 0))).is_err());
        assert!(compose("SOS", &"x".repeat(281), None).is_err());
    }
}
