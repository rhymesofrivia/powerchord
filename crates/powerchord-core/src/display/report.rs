//! What the user session tells the daemon about the real display mode.
//!
//! Reports are untrusted input: they are validated, bounded in size, kept in memory only and
//! expire when the session stops refreshing them. They never influence a hardware write.

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::{
    is_internal_panel_name, is_safe_connector_name, matches_nominal, ApplyOutcome,
    DisplayBackendKind, DisplayOutput, VariableRefresh, LISTED_RATE_ROUNDING_MHZ,
};
use crate::backend::CoreError;

/// Three missed refreshes of [`super::sync::OBSERVE_INTERVAL`].
pub const REPORT_TTL: Duration = Duration::from_secs(90);
const MAX_REASON_CHARS: usize = 240;
const MAX_MODE_ID_BYTES: usize = 64;
const MAX_RATES: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DisplaySyncStatus {
    /// The requested rate was set and read back.
    Applied,
    /// The requested rate was running already.
    AlreadyActive,
    /// Left alone on purpose; see the reason.
    Kept,
    /// The user picked another mode; it stays until the requested rate changes.
    UserOverride,
    /// This session does not switch modes (read-only daemon or no requested rate).
    ObservedOnly,
    /// The change did not take effect or the desktop could not be queried.
    Failed,
    /// The change had side effects and the previous mode was restored.
    Reverted,
    /// No adapter for this desktop.
    Unsupported,
}

/// Mode read from the desktop.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObservedMode {
    pub connector: String,
    pub mode_id: String,
    pub width: u32,
    pub height: u32,
    pub refresh_mhz: u32,
}

/// Sent by the session writer after every change and as a periodic refresh.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayReport {
    pub backend: DisplayBackendKind,
    /// Rate the session was acting on, to correlate with the current request.
    pub requested_hz: u16,
    pub status: DisplaySyncStatus,
    #[serde(default)]
    pub reason: Option<String>,
    /// Advertised rate chosen for the request.
    #[serde(default)]
    pub selected_mhz: Option<u32>,
    /// Absent when no single internal panel is active.
    #[serde(default)]
    pub observed: Option<ObservedMode>,
    #[serde(default)]
    pub variable_refresh: Option<VariableRefresh>,
    /// Rates advertised by the internal panel at its current resolution.
    #[serde(default)]
    pub available_mhz: Vec<u32>,
}

/// Requested and observed display state in the telemetry snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayTelemetry {
    /// Active profile's `display_refresh_hz`.
    pub requested_hz: u16,
    /// Latest unexpired report, absent while no session reports.
    #[serde(default)]
    pub report: Option<DisplayReport>,
    #[serde(default)]
    pub report_age_s: Option<u32>,
}

impl DisplayTelemetry {
    /// Whether a session sees an active internal panel that offers more than one rate. 59.94 and
    /// 60 Hz count as the same one, because requests are whole numbers.
    pub fn can_change_rate(&self) -> bool {
        self.report.as_ref().filter(|report| report.observed.is_some()).is_some_and(|report| {
            let mut rates = report.available_mhz.iter().map(|mhz| (mhz + 500) / 1000);
            let first = rates.next();
            rates.any(|hz| Some(hz) != first)
        })
    }

    /// Observed internal panel rate in whole Hz, `None` while no session reports one.
    pub fn observed_hz(&self) -> Option<u16> {
        let observed = self.report.as_ref()?.observed.as_ref()?;
        Some(((observed.refresh_mhz + 500) / 1000) as u16)
    }
}

impl DisplayReport {
    /// Builds a report with a reason that passes [`Self::validate`].
    pub(crate) fn new(
        backend: DisplayBackendKind,
        requested_hz: u16,
        status: DisplaySyncStatus,
        reason: Option<&str>,
    ) -> Self {
        Self {
            backend,
            requested_hz,
            status,
            reason: reason.map(|text| {
                text.chars()
                    .map(|c| if c.is_control() { ' ' } else { c })
                    .take(MAX_REASON_CHARS)
                    .collect()
            }),
            selected_mhz: None,
            observed: None,
            variable_refresh: None,
            available_mhz: Vec::new(),
        }
    }

    pub(crate) fn from_outcome(
        backend: DisplayBackendKind,
        requested_hz: u16,
        outcome: &ApplyOutcome,
    ) -> Self {
        let mut reasons: Vec<String> = outcome.reason.iter().cloned().collect();
        for (name, status, reason) in &outcome.external {
            use DisplaySyncStatus::{AlreadyActive, Applied};
            if let Some(reason) = reason.as_ref().filter(|_| !matches!(status, Applied | AlreadyActive))
            {
                reasons.push(format!("{name}: {reason}"));
            }
        }
        let reason = (!reasons.is_empty()).then(|| reasons.join("; "));
        let mut report = Self::new(backend, requested_hz, outcome.status, reason.as_deref());
        report.selected_mhz = outcome.selected.as_ref().map(|m| m.refresh_mhz);
        report
    }

    pub(crate) fn with_panel(mut self, panel: &DisplayOutput) -> Self {
        self.observed = panel
            .current
            .as_ref()
            .map(|mode| ObservedMode {
                connector: panel.name.clone(),
                mode_id: mode.id.clone(),
                width: mode.width,
                height: mode.height,
                refresh_mhz: mode.refresh_mhz,
            })
            .filter(|observed| observed.validate().is_ok());
        self.variable_refresh = panel.variable_refresh;
        self.available_mhz = panel.available_mhz();
        self.available_mhz.truncate(MAX_RATES);
        self
    }

    pub fn validate(&self) -> Result<(), CoreError> {
        let invalid = |what: &str| {
            Err(CoreError::InvalidParameter(format!(
                "geçersiz ekran raporu: {what}"
            )))
        };
        if self.reason.as_ref().is_some_and(|text| {
            text.chars().count() > MAX_REASON_CHARS || text.chars().any(char::is_control)
        }) {
            return invalid("reason");
        }
        if self.available_mhz.len() > MAX_RATES
            || !self
                .available_mhz
                .iter()
                .chain(&self.selected_mhz)
                .all(|&mhz| is_plausible_rate(mhz))
        {
            return invalid("refresh_mhz");
        }
        if let Some(Err(what)) = self.observed.as_ref().map(ObservedMode::validate) {
            return invalid(what);
        }
        if !self.has_evidence() {
            return invalid("status");
        }
        Ok(())
    }

    /// Does the rest of the report support its status?
    fn has_evidence(&self) -> bool {
        use DisplaySyncStatus::*;
        let observed = self.observed.as_ref().map(|mode| mode.refresh_mhz);
        let unknown_backend = self.backend == DisplayBackendKind::Unknown;
        match self.status {
            Unsupported => unknown_backend && observed.is_none(),
            _ if unknown_backend => false,
            Applied => observed
                .zip(self.selected_mhz)
                .is_some_and(|(runs, chosen)| runs.abs_diff(chosen) <= LISTED_RATE_ROUNDING_MHZ),
            AlreadyActive => observed.is_some_and(|mhz| matches_nominal(mhz, self.requested_hz)),
            UserOverride | Reverted => observed.is_some(),
            Kept | ObservedOnly | Failed => true,
        }
    }

    /// Withdraws a claim that the latest observation does not support, e.g. an earlier
    /// `Applied` after the compositor picked another mode.
    pub(crate) fn reconciled(mut self) -> Self {
        if !self.has_evidence() {
            self.status = if self.observed.is_some() {
                DisplaySyncStatus::ObservedOnly
            } else {
                self.reason
                    .get_or_insert_with(|| "etkin mod geri okunamadı".to_string());
                DisplaySyncStatus::Failed
            };
        }
        self
    }
}

fn is_plausible_rate(mhz: u32) -> bool {
    (1_000..=1_000_000).contains(&mhz)
}

impl ObservedMode {
    fn validate(&self) -> Result<(), &'static str> {
        if !is_safe_connector_name(&self.connector) || !is_internal_panel_name(&self.connector) {
            Err("connector")
        } else if self.mode_id.is_empty()
            || self.mode_id.len() > MAX_MODE_ID_BYTES
            || !self.mode_id.bytes().all(|b| b.is_ascii_graphic())
        {
            Err("mode_id")
        } else if !(1..=16_384).contains(&self.width) || !(1..=16_384).contains(&self.height) {
            Err("size")
        } else if !is_plausible_rate(self.refresh_mhz) {
            Err("refresh_mhz")
        } else {
            Ok(())
        }
    }
}

/// Holds the latest report on the daemon side.
#[derive(Debug, Default)]
pub struct DisplayReportSlot {
    latest: Option<(DisplayReport, Instant)>,
}

impl DisplayReportSlot {
    pub fn store(&mut self, report: DisplayReport, now: Instant) -> Result<(), CoreError> {
        report.validate()?;
        self.latest = Some((report, now));
        Ok(())
    }

    pub fn telemetry(&self, requested_hz: u16, now: Instant) -> DisplayTelemetry {
        let fresh = self.latest.as_ref().and_then(|(report, at)| {
            let age = now.saturating_duration_since(*at);
            (age <= REPORT_TTL).then_some((report, age))
        });
        DisplayTelemetry {
            requested_hz,
            report: fresh.map(|(report, _)| report.clone()),
            report_age_s: fresh.map(|(_, age)| age.as_secs() as u32),
        }
    }
}
