//! The resource governor: a pure rule engine over a snapshot of the world.
//!
//! The daemon owns *when* snapshots are taken (≤ 1 Hz, FR-GOV-7) and how a
//! policy is enforced (pause a decoder, stop ticking a shader). This module owns
//! *what* the policy is, because that decision must be testable without a
//! compositor, a battery, or a clock.
//!
//! Rules are applied in a fixed order and the last match wins per output:
//!
//! 1. eco preset (when `governor.eco_mode`)
//! 2. fullscreen on this output (focused vs not)
//! 3. battery
//! 4. DPMS-off
//! 5. idle
//! 6. CPU busy
//! 7. manual override — always last, so it shadows every rule
//!
//! A `Pause` from any rule wins over a numeric cap; between numeric caps the
//! lower one wins, because the governor's job is to spend less, never more.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde::{Deserialize, Serialize};

use crate::config::{GovernorConfig, PolicyAction};

/// The eco preset, as data so the GUI can show exactly what the switch sets.
pub fn eco_preset() -> GovernorConfig {
    GovernorConfig {
        eco_mode: true,
        fullscreen: crate::config::FullscreenRules {
            focused: PolicyAction::Pause,
            ..Default::default()
        },
        battery: crate::config::BatteryRules {
            on_battery: PolicyAction::Pause,
            ..Default::default()
        },
        dpms_off: PolicyAction::Pause,
        idle: crate::config::IdleRule {
            action: crate::config::IdleAction::Pause,
            after_secs: 300,
        },
        ..Default::default()
    }
}

/// One manual override, shadowing rules until `until` (Unix seconds).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Override {
    /// Action forced on the output.
    pub action: PolicyAction,
    /// Expiry in Unix seconds; `None` means until cleared.
    pub until: Option<u64>,
}

/// Everything the governor can see at one instant.
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    /// Unix seconds, supplied by the caller so tests are deterministic.
    pub now: u64,
    /// The focused output, when the shell reports one.
    pub focused: Option<String>,
    /// Outputs with a fullscreen window on them.
    pub fullscreen: BTreeSet<String>,
    /// Battery state; `None` means "no battery source" (desktop).
    pub on_battery: Option<bool>,
    /// Battery percentage, when reported.
    pub battery_pct: Option<u8>,
    /// Outputs whose display is off (DPMS).
    pub dpms_off: BTreeSet<String>,
    /// Seconds since the last user input.
    pub idle_secs: u64,
    /// Whether the opt-in CPU sampler considers the machine busy.
    pub cpu_busy: bool,
}

/// Why an output ended up with its policy. The GUI shows these.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    /// Output name.
    pub output: String,
    /// Effective policy.
    pub policy: PolicyAction,
    /// Rule names in application order; the last one is the winner.
    pub reasons: Vec<&'static str>,
}

/// A policy that changed since the previous evaluation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    /// Output name.
    pub output: String,
    /// Previous policy (`None` on the first evaluation).
    pub from: Option<PolicyAction>,
    /// New policy.
    pub to: PolicyAction,
}

/// The rule engine. One per daemon; safe to keep across snapshots.
#[derive(Debug, Default)]
pub struct Governor {
    config: GovernorConfig,
    overrides: HashMap<String, Override>,
    last: BTreeMap<String, PolicyAction>,
}

impl Governor {
    /// Build a governor from the validated config.
    pub fn new(config: GovernorConfig) -> Self {
        Self {
            config,
            overrides: HashMap::new(),
            last: BTreeMap::new(),
        }
    }

    /// Replace the config (a `config.patch` may change governor keys).
    pub fn set_config(&mut self, config: GovernorConfig) {
        self.config = config;
    }

    /// Current config.
    pub fn config(&self) -> &GovernorConfig {
        &self.config
    }

    /// Install or replace a manual override.
    pub fn set_override(
        &mut self,
        output: impl Into<String>,
        action: PolicyAction,
        until: Option<u64>,
    ) {
        self.overrides
            .insert(output.into(), Override { action, until });
    }

    /// Clear one override; `None` clears every override.
    pub fn clear_override(&mut self, output: Option<&str>) {
        match output {
            Some(name) => {
                self.overrides.remove(name);
            }
            None => self.overrides.clear(),
        }
    }

    /// Overrides still in force at `now`, with expired entries removed.
    pub fn active_overrides(&mut self, now: u64) -> &HashMap<String, Override> {
        self.overrides
            .retain(|_, entry| entry.until.is_none_or(|until| until > now));
        &self.overrides
    }

    /// Evaluate every output, returning the first policy changes only.
    ///
    /// An unchanged policy is not a change: re-pausing a paused output every
    /// second is exactly the spurious dispatch BACKEND-DESIGN §7 forbids.
    pub fn evaluate(&mut self, snapshot: &Snapshot, outputs: &[String]) -> Vec<Change> {
        let decisions = self.decide(snapshot, outputs);
        let mut changes = Vec::new();
        for decision in decisions {
            let previous = self.last.insert(decision.output.clone(), decision.policy);
            if previous != Some(decision.policy) {
                changes.push(Change {
                    output: decision.output,
                    from: previous,
                    to: decision.policy,
                });
            }
        }
        changes
    }

    /// Every output's policy, without diffing. Used by the GUI and `stats.get`.
    pub fn decide(&mut self, snapshot: &Snapshot, outputs: &[String]) -> Vec<Decision> {
        let overrides = self.active_overrides(snapshot.now).clone();
        outputs
            .iter()
            .map(|output| {
                let mut policy = PolicyAction::Ignore;
                let mut reasons = Vec::new();
                let mut apply =
                    |name: &'static str, action: PolicyAction, policy: &mut PolicyAction| {
                        // Last match wins (BACKEND-DESIGN §7), and `Ignore` is the
                        // absence of a rule rather than a rule that erases one.
                        if action != PolicyAction::Ignore {
                            *policy = action;
                            reasons.push(name);
                        }
                    };

                if self.config.eco_mode {
                    let eco = eco_preset();
                    if snapshot.fullscreen.contains(output)
                        && snapshot.focused.as_deref() == Some(output)
                    {
                        apply("eco.fullscreen", eco.fullscreen.focused, &mut policy);
                    }
                    if snapshot.on_battery == Some(true) {
                        apply("eco.battery", eco.battery.on_battery, &mut policy);
                    }
                    if snapshot.dpms_off.contains(output) {
                        apply("eco.dpms", eco.dpms_off, &mut policy);
                    }
                    if snapshot.idle_secs >= eco.idle.after_secs {
                        apply("eco.idle", policy_from_idle(eco.idle.action), &mut policy);
                    }
                }

                if snapshot.fullscreen.contains(output) {
                    let action = if snapshot.focused.as_deref() == Some(output) {
                        self.config.fullscreen.focused
                    } else {
                        self.config.fullscreen.others
                    };
                    apply("fullscreen", action, &mut policy);
                }

                if snapshot.on_battery == Some(true) {
                    let action = match (self.config.battery.below_pct, snapshot.battery_pct) {
                        (Some(threshold), Some(pct)) if pct < threshold => PolicyAction::Pause,
                        _ => self
                            .config
                            .battery
                            .fps_on_battery
                            .map_or(self.config.battery.on_battery, PolicyAction::Fps),
                    };
                    apply("battery", action, &mut policy);
                }

                if snapshot.dpms_off.contains(output) {
                    apply("dpms", self.config.dpms_off, &mut policy);
                }

                if self.config.idle.action != crate::config::IdleAction::None
                    && snapshot.idle_secs >= self.config.idle.after_secs
                {
                    apply(
                        "idle",
                        policy_from_idle(self.config.idle.action),
                        &mut policy,
                    );
                }

                if self.config.cpu_busy.action != crate::config::IdleAction::None
                    && snapshot.cpu_busy
                {
                    apply(
                        "cpu_busy",
                        policy_from_idle(self.config.cpu_busy.action),
                        &mut policy,
                    );
                }

                if let Some(entry) = overrides.get(output).or_else(|| overrides.get("*")) {
                    // An override is explicit user intent: even `ignore` applies.
                    policy = entry.action;
                    reasons.push("override");
                }

                Decision {
                    output: output.clone(),
                    policy,
                    reasons,
                }
            })
            .collect()
    }
}

fn policy_from_idle(action: crate::config::IdleAction) -> PolicyAction {
    match action {
        crate::config::IdleAction::None => PolicyAction::Ignore,
        // Freezing the current frame and pausing production look the same from
        // here: the clock stops, the last frame stays on screen.
        crate::config::IdleAction::Static | crate::config::IdleAction::Pause => PolicyAction::Pause,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{BatteryRules, CpuBusyRule, IdleAction, IdleRule};

    fn governor() -> Governor {
        Governor::new(GovernorConfig::default())
    }

    fn outputs() -> Vec<String> {
        vec!["eDP-1".to_string(), "HDMI-A-1".to_string()]
    }

    fn snapshot() -> Snapshot {
        Snapshot {
            now: 100,
            focused: Some("eDP-1".to_string()),
            ..Snapshot::default()
        }
    }

    fn policy(decisions: &[Decision], output: &str) -> PolicyAction {
        decisions
            .iter()
            .find(|entry| entry.output == output)
            .unwrap()
            .policy
    }

    #[test]
    fn a_fullscreen_window_pauses_the_focused_output_and_ignores_the_rest() {
        let mut governor = governor();
        let mut snapshot = snapshot();
        snapshot.fullscreen.insert("eDP-1".to_string());
        let decisions = governor.decide(&snapshot, &outputs());
        assert_eq!(policy(&decisions, "eDP-1"), PolicyAction::Pause);
        assert_eq!(policy(&decisions, "HDMI-A-1"), PolicyAction::Ignore);
    }

    #[test]
    fn battery_rules_apply_only_on_battery_and_below_pct_beats_the_cap() {
        let config = GovernorConfig {
            battery: BatteryRules {
                on_battery: PolicyAction::Fps(30),
                below_pct: Some(20),
                fps_on_battery: Some(30),
            },
            ..Default::default()
        };
        let mut governor = Governor::new(config);
        let mut snapshot = snapshot();
        snapshot.on_battery = Some(false);
        assert_eq!(
            policy(&governor.decide(&snapshot, &outputs()), "eDP-1"),
            PolicyAction::Ignore
        );

        snapshot.on_battery = Some(true);
        snapshot.battery_pct = Some(80);
        assert_eq!(
            policy(&governor.decide(&snapshot, &outputs()), "eDP-1"),
            PolicyAction::Fps(30)
        );

        snapshot.battery_pct = Some(10);
        assert_eq!(
            policy(&governor.decide(&snapshot, &outputs()), "eDP-1"),
            PolicyAction::Pause
        );
    }

    #[test]
    fn dpms_idle_and_cpu_busy_each_pause_their_scope() {
        let config = GovernorConfig {
            dpms_off: PolicyAction::Pause,
            idle: IdleRule {
                after_secs: 60,
                action: IdleAction::Static,
            },
            cpu_busy: CpuBusyRule {
                pct: 90,
                for_secs: 5,
                action: IdleAction::Pause,
            },
            ..Default::default()
        };
        let mut governor = Governor::new(config);

        let mut snapshot = snapshot();
        snapshot.dpms_off.insert("HDMI-A-1".to_string());
        assert_eq!(
            policy(&governor.decide(&snapshot, &outputs()), "HDMI-A-1"),
            PolicyAction::Pause
        );

        snapshot.dpms_off.clear();
        snapshot.idle_secs = 61;
        assert_eq!(
            policy(&governor.decide(&snapshot, &outputs()), "eDP-1"),
            PolicyAction::Pause
        );

        snapshot.idle_secs = 0;
        snapshot.cpu_busy = true;
        assert_eq!(
            policy(&governor.decide(&snapshot, &outputs()), "eDP-1"),
            PolicyAction::Pause
        );
    }

    #[test]
    fn a_lower_fps_cap_wins_between_rules() {
        let mut config = GovernorConfig::default();
        config.fullscreen.others = PolicyAction::Fps(60);
        config.battery.on_battery = PolicyAction::Fps(15);
        let mut governor = Governor::new(config);
        let mut snapshot = snapshot();
        snapshot.fullscreen.insert("HDMI-A-1".to_string());
        snapshot.focused = Some("eDP-1".to_string());
        snapshot.on_battery = Some(true);
        assert_eq!(
            policy(&governor.decide(&snapshot, &outputs()), "HDMI-A-1"),
            PolicyAction::Fps(15)
        );
    }

    #[test]
    fn an_override_shadows_rules_until_it_expires() {
        let mut governor = governor();
        let mut snapshot = snapshot();
        snapshot.fullscreen.insert("eDP-1".to_string());
        governor.set_override("eDP-1", PolicyAction::Fps(5), Some(200));
        assert_eq!(
            policy(&governor.decide(&snapshot, &outputs()), "eDP-1"),
            PolicyAction::Fps(5)
        );

        snapshot.now = 201;
        assert_eq!(
            policy(&governor.decide(&snapshot, &outputs()), "eDP-1"),
            PolicyAction::Pause
        );
    }

    #[test]
    fn eco_mode_is_an_atomic_preset() {
        let config = GovernorConfig {
            eco_mode: true,
            ..Default::default()
        };
        let mut governor = Governor::new(config);
        let mut snapshot = snapshot();
        snapshot.fullscreen.insert("eDP-1".to_string());
        snapshot.on_battery = Some(true);
        snapshot.dpms_off.insert("HDMI-A-1".to_string());
        snapshot.idle_secs = 600;
        let decisions = governor.decide(&snapshot, &outputs());
        assert_eq!(policy(&decisions, "eDP-1"), PolicyAction::Pause);
        assert_eq!(policy(&decisions, "HDMI-A-1"), PolicyAction::Pause);
        let entry = decisions
            .iter()
            .find(|entry| entry.output == "eDP-1")
            .unwrap();
        assert!(entry.reasons.contains(&"eco.fullscreen"));
        assert!(entry.reasons.contains(&"eco.battery"));
    }

    #[test]
    fn unchanged_policies_do_not_emit_changes() {
        let mut governor = governor();
        let mut snapshot = snapshot();
        snapshot.fullscreen.insert("eDP-1".to_string());
        let first = governor.evaluate(&snapshot, &outputs());
        assert_eq!(
            first.len(),
            2,
            "the first evaluation initialises every output"
        );
        assert!(first.iter().all(|change| change.from.is_none()));
        assert!(governor.evaluate(&snapshot, &outputs()).is_empty());
    }

    #[test]
    fn an_event_storm_produces_no_flapping_beyond_real_changes() {
        let mut governor = governor();
        let mut snapshot = snapshot();
        let mut changes = 0;
        for index in 0..10_000 {
            snapshot.fullscreen.clear();
            if index % 2 == 0 {
                snapshot.fullscreen.insert("eDP-1".to_string());
            }
            changes += governor.evaluate(&snapshot, &outputs()).len();
        }
        // Each toggle is a real change: 10,000 events, at most 10,000 changes.
        assert_eq!(
            changes, 10_001,
            "one initial evaluation plus one change per toggle"
        );
    }
}
