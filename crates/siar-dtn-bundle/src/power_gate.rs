//! §176 "Low battery: reduced scanning, critical bundles still forwarded, bulk
//! delayed" — the DTN side of Part 25's power advice.
//!
//! `siar_power::PowerAdvisor::dtn()` already says *how much* to scan and *how
//! intensely* to relay for the current battery, thermal and profile state. This
//! module turns that into per-bundle answers, so the scheduler never has to
//! know about batteries:
//!
//! * **Critical traffic is never power-gated.** An SOS outlives every saver
//!   mode — even when relaying is otherwise `Off`.
//! * **`Off`**: critical only; everything else waits.
//! * **`Light`** (saver): critical, acknowledgements (small, and they let
//!   others drop their copies), text and small emergency media; voice,
//!   thumbnails and bulk chunks wait.
//! * **`Normal` / `Heavy`**: everything.
//!
//! "Waits" means *delay, not drop*: the bundle stays stored and goes out when
//! the device is charging or the saver ends (§176 "bulk delayed").
//!
//! Scanning is not reduced here — that is the advice's own `scan` plan, which
//! the discovery layer follows; the tests below assert the two move together.

use siar_power::domains::{DtnPowerAdvice, RelayIntensity};

use crate::scheduler::{EncounterCapacity, SchedulableItem, TrafficClass};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelayVerdict {
    Relay,
    /// Keep it stored; try again when power allows.
    Delay,
}

pub fn relay_verdict(advice: &DtnPowerAdvice, class: TrafficClass) -> RelayVerdict {
    use TrafficClass as T;
    let allowed = match (advice.relay_intensity, class) {
        (_, T::Critical) => true,
        (RelayIntensity::Off, _) => false,
        (RelayIntensity::Light, T::ControlAck | T::Text | T::SmallEmergencyMedia) => true,
        (RelayIntensity::Light, T::Voice | T::Thumbnail | T::BulkChunk) => false,
        (RelayIntensity::Normal | RelayIntensity::Heavy, _) => true,
    };
    if allowed {
        RelayVerdict::Relay
    } else {
        RelayVerdict::Delay
    }
}

/// Splits `items` into what may go out now (order preserved, so the scheduler's
/// own priority order survives) and how many were delayed for power.
pub fn filter_for_power(
    advice: &DtnPowerAdvice,
    items: &[SchedulableItem],
) -> (Vec<SchedulableItem>, usize) {
    let now: Vec<_> = items
        .iter()
        .filter(|i| relay_verdict(advice, i.class) == RelayVerdict::Relay)
        .cloned()
        .collect();
    let delayed = items.len() - now.len();
    (now, delayed)
}

/// A saver also shrinks the byte budget of an encounter (critical items are
/// small and unaffected in practice). The factor is this crate's own choice:
/// a quarter in `Light`, nothing taken away otherwise.
pub fn capacity_under_power(
    advice: &DtnPowerAdvice,
    capacity: EncounterCapacity,
) -> EncounterCapacity {
    match advice.relay_intensity {
        RelayIntensity::Light => EncounterCapacity {
            max_bytes: capacity.max_bytes / 4,
            ..capacity
        },
        _ => capacity,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scheduler::BandwidthClass;
    use crate::types::BundleId;
    use siar_power::budget::PowerBudget;
    use siar_power::profile::{select_profile, PowerPolicyConfig};
    use siar_power::state::{AppActivityState, BatteryLevelClass, ChargingState, PowerState};
    use siar_power::PowerAdvisor;

    fn advice(s: PowerState) -> DtnPowerAdvice {
        let c = PowerPolicyConfig::default();
        let p = select_profile(&s, &c, false);
        let b = PowerBudget::derive(p, &s, &c);
        PowerAdvisor::new(&s, &b, p).dtn()
    }

    fn plugged() -> PowerState {
        PowerState {
            charging: ChargingState::Full,
            activity: AppActivityState::ForegroundInteractive,
            ..Default::default()
        }
    }

    fn on_battery(level: BatteryLevelClass) -> PowerState {
        PowerState {
            charging: ChargingState::NotCharging,
            battery: level,
            activity: AppActivityState::BackgroundAllowed,
            ..Default::default()
        }
    }

    const ALL: [TrafficClass; 7] = [
        TrafficClass::Critical,
        TrafficClass::ControlAck,
        TrafficClass::Text,
        TrafficClass::SmallEmergencyMedia,
        TrafficClass::Voice,
        TrafficClass::Thumbnail,
        TrafficClass::BulkChunk,
    ];

    #[test]
    fn critical_bundles_are_forwarded_in_every_power_state() {
        for s in [
            plugged(),
            on_battery(BatteryLevelClass::Low),
            on_battery(BatteryLevelClass::Critical),
            PowerState {
                saver_enabled: true,
                ..on_battery(BatteryLevelClass::Low)
            },
            PowerState {
                // The OS's own background-network block is Part 25's to enforce and cannot be
                // overridden; this gate only decides *policy*, and an SOS's policy is "relay".
                os_background_network_blocked: true,
                ..on_battery(BatteryLevelClass::Critical)
            },
        ] {
            assert_eq!(
                relay_verdict(&advice(s), TrafficClass::Critical),
                RelayVerdict::Relay,
                "{s:?}"
            );
        }
    }

    #[test]
    fn low_battery_scans_less_and_delays_bulk_but_a_charger_relays_everything() {
        let (plug, low) = (
            advice(plugged()),
            advice(on_battery(BatteryLevelClass::Low)),
        );
        // §176: reduced scanning — the same advice that gates relaying also scans less.
        assert!(
            low.scan.duty_percent() < plug.scan.duty_percent() || !low.scan.enabled,
            "low {:?} vs plugged {:?}",
            low.scan,
            plug.scan
        );
        assert!(low.relay_intensity < plug.relay_intensity);
        // …and bulk waits on battery while a charging device relays it.
        assert_eq!(
            relay_verdict(&low, TrafficClass::BulkChunk),
            RelayVerdict::Delay
        );
        assert_eq!(
            relay_verdict(&plug, TrafficClass::BulkChunk),
            RelayVerdict::Relay
        );
        for c in ALL {
            assert_eq!(
                relay_verdict(&plug, c),
                RelayVerdict::Relay,
                "{c:?} on a charger"
            );
        }
    }

    #[test]
    fn the_verdict_never_gets_more_generous_as_relaying_gets_less_intense() {
        use RelayIntensity::{Heavy, Light, Normal, Off};
        let allowed = |i: RelayIntensity| {
            let a = DtnPowerAdvice {
                relay_intensity: i,
                ..advice(plugged())
            };
            ALL.iter()
                .filter(|c| relay_verdict(&a, **c) == RelayVerdict::Relay)
                .count()
        };
        assert!(
            allowed(Off) <= allowed(Light)
                && allowed(Light) <= allowed(Normal)
                && allowed(Normal) <= allowed(Heavy)
        );
        assert_eq!(
            allowed(Off),
            1,
            "relay off still carries exactly the critical class"
        );
        assert_eq!(allowed(Heavy), ALL.len());
    }

    fn item(class: TrafficClass, size: u64) -> SchedulableItem {
        SchedulableItem {
            id: BundleId::new(),
            class,
            size_bytes: size,
        }
    }

    #[test]
    fn filtering_keeps_the_schedulers_order_and_counts_what_was_delayed() {
        let light = DtnPowerAdvice {
            relay_intensity: RelayIntensity::Light,
            ..advice(plugged())
        };
        let items = [
            item(TrafficClass::Critical, 100),
            item(TrafficClass::BulkChunk, 4096),
            item(TrafficClass::Text, 300),
            item(TrafficClass::Voice, 2000),
            item(TrafficClass::ControlAck, 50),
        ];
        let (now, delayed) = filter_for_power(&light, &items);
        assert_eq!(delayed, 2);
        assert_eq!(
            now.iter().map(|i| i.class).collect::<Vec<_>>(),
            [
                TrafficClass::Critical,
                TrafficClass::Text,
                TrafficClass::ControlAck
            ]
        );
    }

    #[test]
    fn a_saver_shrinks_the_encounter_budget_and_a_charger_does_not() {
        let cap = EncounterCapacity {
            max_bytes: 8 << 20,
            estimated_duration: None,
            bandwidth_class: BandwidthClass::Medium,
        };
        let light = DtnPowerAdvice {
            relay_intensity: RelayIntensity::Light,
            ..advice(plugged())
        };
        let heavy = DtnPowerAdvice {
            relay_intensity: RelayIntensity::Heavy,
            ..advice(plugged())
        };
        assert_eq!(capacity_under_power(&light, cap).max_bytes, 2 << 20);
        assert_eq!(capacity_under_power(&heavy, cap), cap);
    }
}
