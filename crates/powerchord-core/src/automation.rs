//! What automation wants, kept apart from what the user chose.
//!
//! The active chord is derived: a temporary hold wins, then the automatic rule that came into
//! force last, then the user's choice. Only the choice is ever saved, so an automatic switch is
//! gone once its reason is, even across a restart of the daemon.

use crate::chord::ChordId;
use crate::config::AutomationConfig;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Rule {
    Battery,
    Gaming,
    LocalLlm,
}

impl Rule {
    pub fn is_enabled(self, config: &AutomationConfig) -> bool {
        match self {
            Self::Battery => config.auto_low_on_battery,
            Self::Gaming => config.auto_max_on_gaming,
            Self::LocalLlm => config.auto_max_llm_on_llm,
        }
    }

    fn chord(self, config: &AutomationConfig) -> ChordId {
        match self {
            Self::Battery => ChordId::Low,
            Self::Gaming => config.gaming_target,
            Self::LocalLlm => config.llm_target,
        }
    }
}

/// Rules whose reason exists right now, oldest first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ActiveRules {
    battery: bool,
    workload: Option<Rule>,
    battery_is_newer: bool,
}

impl ActiveRules {
    pub fn set_on_battery(&mut self, on_battery: bool) {
        self.battery = on_battery;
        self.battery_is_newer = on_battery;
    }

    /// `rule` is `Gaming`, `LocalLlm` or `None` for no known workload.
    pub fn set_workload(&mut self, rule: Option<Rule>) {
        if self.workload != rule {
            self.workload = rule;
            self.battery_is_newer &= rule.is_none();
        }
    }

    /// The user chose a chord: no rule may override that until something changes again.
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// The chord to use instead of the user's choice.
    pub fn chord(&self, config: &AutomationConfig) -> Option<ChordId> {
        let battery = self.battery.then_some(Rule::Battery);
        let (first, second) = if self.battery_is_newer {
            (battery, self.workload)
        } else {
            (self.workload, battery)
        };
        [first, second]
            .into_iter()
            .flatten()
            .find(|rule| rule.is_enabled(config))
            .map(|rule| rule.chord(config))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_newest_enabled_rule_wins_and_ends_with_its_reason() {
        let mut config = AutomationConfig {
            auto_low_on_battery: true,
            auto_max_on_gaming: true,
            auto_max_llm_on_llm: true,
            ..AutomationConfig::default()
        };
        let mut rules = ActiveRules::default();
        assert_eq!(rules.chord(&config), None);
        rules.set_workload(Some(Rule::LocalLlm));
        rules.set_on_battery(true);
        assert_eq!(rules.chord(&config), Some(ChordId::Low));
        rules.set_workload(Some(Rule::Gaming));
        assert_eq!(rules.chord(&config), Some(ChordId::Max));
        config.auto_max_on_gaming = false;
        assert_eq!(rules.chord(&config), Some(ChordId::Low));
        config.auto_max_on_gaming = true;
        rules.set_workload(None);
        assert_eq!(rules.chord(&config), Some(ChordId::Low));
        rules.set_workload(Some(Rule::Gaming));
        rules.set_on_battery(false);
        assert_eq!(rules.chord(&config), Some(ChordId::Max));
        rules.clear();
        assert_eq!(rules.chord(&config), None);
    }

    #[test]
    fn custom_gaming_and_llm_targets_are_honored() {
        let config = AutomationConfig {
            gaming_target: ChordId::MaxLlm,
            llm_target: ChordId::Medium,
            ..AutomationConfig::default()
        };
        let mut rules = ActiveRules::default();
        rules.set_workload(Some(Rule::Gaming));
        assert_eq!(rules.chord(&config), Some(ChordId::MaxLlm));
        rules.set_workload(Some(Rule::LocalLlm));
        assert_eq!(rules.chord(&config), Some(ChordId::Medium));
    }
}
