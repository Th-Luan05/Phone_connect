use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use phone_connect_core::config::now_ms;
use phone_connect_core::proto::{envelope, Envelope, PcTelemetryUpdate, PhoneTelemetryUpdate};
use sysinfo::{Components, Networks, System};
use tokio::sync::{broadcast, watch};

use crate::subscriptions::SubscriptionState;

/// Hysteresis-based alert tracker for phone battery notifications on Desktop.
#[derive(Debug, Default)]
pub struct BatteryAlertTracker {
    low_alerted: bool,
    full_alerted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatteryAlert {
    Low(u32),
    Full,
}

impl BatteryAlertTracker {
    pub fn evaluate(&mut self, telemetry: &PhoneTelemetryUpdate) -> Option<BatteryAlert> {
        let pct = telemetry.battery_percent;
        let charging = telemetry.is_charging;

        if pct == 0 {
            return None;
        }

        // Reset hysteresis thresholds
        if charging || pct >= 25 {
            self.low_alerted = false;
        }
        if !charging || pct <= 95 {
            self.full_alerted = false;
        }

        if !charging && pct <= 20 && !self.low_alerted {
            self.low_alerted = true;
            return Some(BatteryAlert::Low(pct));
        }

        if charging && pct >= 100 && !self.full_alerted {
            self.full_alerted = true;
            return Some(BatteryAlert::Full);
        }

        None
    }
}

/// Spawns a background task collecting PC telemetry (CPU %, RAM, temperature,
/// laptop battery, network up/down speed) **only while** Android subscribes
/// (`pc_telemetry_live == true`, i.e., foregrounded with PC card expanded).
/// Parks completely (0% CPU) whenever not subscribed.
pub fn spawn_telemetry_watcher(
    subscriptions: Arc<SubscriptionState>,
    outbound_tx: broadcast::Sender<Envelope>,
    mut shutdown: watch::Receiver<bool>,
) {
    tokio::spawn(async move {
        let next_id = AtomicU64::new(90_000);
        let mut sys = System::new_all();
        let mut components = Components::new_with_refreshed_list();
        let mut networks = Networks::new_with_refreshed_list();
        let mut last_tick = Instant::now();

        loop {
            while !subscriptions.is_pc_telemetry_live() || outbound_tx.receiver_count() == 0 {
                last_tick = Instant::now();
                tokio::select! {
                    changed = shutdown.changed() => {
                        if changed.is_err() || *shutdown.borrow() {
                            return;
                        }
                    }
                    _ = subscriptions.wait_changed() => {}
                    _ = tokio::time::sleep(Duration::from_secs(5)) => {}
                }
            }

            sys.refresh_cpu_usage();
            sys.refresh_memory();
            components.refresh(true);
            networks.refresh(true);

            let elapsed_secs = last_tick.elapsed().as_secs_f64().max(0.1);
            last_tick = Instant::now();

            let mut rx_bytes = 0u64;
            let mut tx_bytes = 0u64;
            for (iface, data) in &networks {
                if iface == "lo" {
                    continue;
                }
                rx_bytes = rx_bytes.saturating_add(data.received());
                tx_bytes = tx_bytes.saturating_add(data.transmitted());
            }

            let temp = pick_temperature_celsius(&components);
            let (bat_pct, bat_charging) = read_laptop_battery();

            let update = PcTelemetryUpdate {
                cpu_usage_percent: sys.global_cpu_usage(),
                ram_used_bytes: sys.used_memory(),
                ram_total_bytes: sys.total_memory(),
                temperature_celsius: temp,
                battery_percent: bat_pct,
                is_charging: bat_charging,
                net_rx_bytes_per_sec: (rx_bytes as f64 / elapsed_secs) as u64,
                net_tx_bytes_per_sec: (tx_bytes as f64 / elapsed_secs) as u64,
            };

            let env = Envelope {
                id: next_id.fetch_add(1, Ordering::Relaxed),
                timestamp_ms: now_ms(),
                payload: Some(envelope::Payload::PcTelemetry(update)),
            };
            let _ = outbound_tx.send(env);

            tokio::select! {
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        return;
                    }
                }
                _ = subscriptions.wait_changed() => {}
                _ = tokio::time::sleep(Duration::from_secs(2)) => {}
            }
        }
    });
}

fn pick_temperature_celsius(components: &Components) -> Option<f32> {
    let mut best_cpu: Option<f32> = None;
    let mut best_any: Option<f32> = None;

    for comp in components {
        let Some(t) = comp.temperature() else {
            continue;
        };
        if !t.is_finite() || t <= 0.0 || t > 140.0 {
            continue;
        }
        let label = comp.label().to_ascii_lowercase();
        if label.contains("cpu") || label.contains("package") || label.contains("tctl") || label.contains("core") {
            best_cpu = Some(best_cpu.map_or(t, |cur| cur.max(t)));
        }
        best_any = Some(best_any.map_or(t, |cur| cur.max(t)));
    }

    best_cpu.or(best_any)
}

#[cfg(target_os = "linux")]
fn read_laptop_battery() -> (Option<u32>, Option<bool>) {
    let power_dir = std::path::Path::new("/sys/class/power_supply");
    let Ok(entries) = std::fs::read_dir(power_dir) else {
        return (None, None);
    };

    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !name_str.starts_with("BAT") {
            continue;
        }
        let path = entry.path();
        let cap = std::fs::read_to_string(path.join("capacity"))
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok());
        let charging = std::fs::read_to_string(path.join("status"))
            .ok()
            .map(|s| {
                let st = s.trim();
                st.eq_ignore_ascii_case("Charging") || st.eq_ignore_ascii_case("Full")
            });
        if cap.is_some() {
            return (cap, charging);
        }
    }
    (None, None)
}

#[cfg(target_os = "windows")]
fn read_laptop_battery() -> (Option<u32>, Option<bool>) {
    use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    let mut status = SYSTEM_POWER_STATUS::default();
    unsafe {
        if GetSystemPowerStatus(&mut status).is_ok() && status.BatteryLifePercent <= 100 {
            let charging = status.ACLineStatus == 1;
            return (Some(status.BatteryLifePercent as u32), Some(charging));
        }
    }
    (None, None)
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn read_laptop_battery() -> (Option<u32>, Option<bool>) {
    (None, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn battery_alert_hysteresis_prevents_spam() {
        let mut tracker = BatteryAlertTracker::default();

        // 18% discharging -> fires Low once
        let low = PhoneTelemetryUpdate {
            battery_percent: 18,
            is_charging: false,
            ..Default::default()
        };
        assert_eq!(tracker.evaluate(&low), Some(BatteryAlert::Low(18)));
        assert_eq!(tracker.evaluate(&low), None);

        // Plug in charger & reach 100% -> fires Full once
        let full = PhoneTelemetryUpdate {
            battery_percent: 100,
            is_charging: true,
            ..Default::default()
        };
        assert_eq!(tracker.evaluate(&full), Some(BatteryAlert::Full));
        assert_eq!(tracker.evaluate(&full), None);

        // Unplug & drop back to 19% -> re-armed, fires Low again
        let low2 = PhoneTelemetryUpdate {
            battery_percent: 19,
            is_charging: false,
            ..Default::default()
        };
        assert_eq!(tracker.evaluate(&low2), Some(BatteryAlert::Low(19)));
    }
}
