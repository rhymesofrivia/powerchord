//! CPU controls: governor, EPP, boost, and read-only package power (powercap/RAPL).
//!
//! There is intentionally no CPU watt write path. RAPL exposes limits, but no driver in use here
//! documents a safe range for the machine as a whole, so package power is observed only. Domains
//! overlap (package contains core, psys contains package) and are never added together.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::chord::CpuEpp;
use crate::control::{
    control_id, is_writable_attr, list_choices, read_trimmed, read_u64, write_verified,
    ControlState, ControlStatus, ControlValue, WriteResult, UNVERIFIED,
};

fn cpufreq_policies(root: &Path) -> Vec<PathBuf> {
    let cpu_root = root.join("devices/system/cpu");
    let numbered = |dir: &Path, prefix: &str| -> Vec<PathBuf> {
        let Ok(entries) = fs::read_dir(dir) else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                name.strip_prefix(prefix)
                    .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
            })
            .map(|e| e.path())
            .collect()
    };
    // Every cpuN/cpufreq is a link to its policy; several CPUs can share one.
    let unique: BTreeSet<PathBuf> = numbered(&cpu_root.join("cpufreq"), "policy")
        .into_iter()
        .chain(numbered(&cpu_root, "cpu").into_iter().map(|p| p.join("cpufreq")))
        .filter_map(|p| fs::canonicalize(p).ok())
        .filter(|p| p.is_dir())
        .collect();
    unique.into_iter().collect()
}

/// Collects per-policy results into one state per control.
struct PolicyTally {
    state: ControlState,
    observed: BTreeSet<String>,
    failures: BTreeSet<String>,
    selected: BTreeSet<String>,
    mismatch: bool,
    unverified: bool,
    /// Policies looked at, and those that offer the choice at all.
    seen: usize,
    covered: usize,
}

impl PolicyTally {
    fn new(id: &str, requested: &str, source: &str) -> Self {
        let mut state = ControlState::new(id, "cpu", "choice", source);
        state.requested = Some(requested.into());
        Self {
            state,
            observed: BTreeSet::new(),
            failures: BTreeSet::new(),
            selected: BTreeSet::new(),
            mismatch: false,
            unverified: false,
            seen: 0,
            covered: 0,
        }
    }

    fn merge_choices(&mut self, choices: &[String]) {
        for choice in choices {
            if !self.state.choices.contains(choice) {
                self.state.choices.push(choice.clone());
            }
        }
    }

    fn apply(&mut self, path: &Path, value: &str, read_only: bool) {
        self.selected.insert(value.to_string());
        self.covered += 1;
        if !read_only {
            match write_verified(path, value, read_trimmed) {
                WriteResult::Confirmed => {}
                WriteResult::Mismatch(observed) => {
                    self.mismatch = true;
                    self.failures.insert(format!("istenen {value}, geri okunan {observed}"));
                }
                WriteResult::Unverified => self.unverified = true,
                WriteResult::Failed(err) => {
                    self.failures.insert(format!("{value} yazılamadı: {err}"));
                }
            }
        }
        self.observe(path);
    }

    fn observe(&mut self, path: &Path) {
        self.seen += 1;
        if let Some(value) = read_trimmed(path) {
            self.observed.insert(value);
        }
    }

    fn finish(mut self, read_only: bool, unsupported: &str) -> ControlState {
        let join = |set: &BTreeSet<String>| {
            (!set.is_empty())
                .then(|| ControlValue::Text(set.iter().cloned().collect::<Vec<_>>().join(", ")))
        };
        self.state.selected = join(&self.selected);
        self.state.observed = join(&self.observed);
        let failures: Vec<String> = self.failures.into_iter().collect();
        let (status, reason) = if self.selected.is_empty() {
            (ControlStatus::Unsupported, Some(unsupported.to_string()))
        } else if read_only {
            (ControlStatus::ReadOnly, Some("salt-okunur mod: yazılmadı".to_string()))
        } else if failures.is_empty() && self.unverified {
            (ControlStatus::Unverified, Some(UNVERIFIED.to_string()))
        } else if failures.is_empty() {
            self.state.applied = self.state.selected.clone();
            coverage(self.covered, self.seen)
        } else if self.mismatch {
            (ControlStatus::Mismatch, Some(failures.join("; ")))
        } else {
            (ControlStatus::Failed, Some(failures.join("; ")))
        };
        self.state.finish(status, reason)
    }
}

/// Success on every policy, or an honest count.
fn coverage(covered: usize, seen: usize) -> (ControlStatus, Option<String>) {
    if covered >= seen {
        return (ControlStatus::Applied, None);
    }
    let why = format!(
        "{covered}/{seen} işlemci frekans politikasında geçerli; diğerleri bu seçeneği sunmuyor"
    );
    (ControlStatus::Partial, Some(why))
}

/// Governor choice for one policy.
///
/// Drivers with an internal governor (amd-pstate-epp, intel_pstate active) offer exactly
/// `performance` and `powersave`, where `powersave` is the normal dynamic mode. Everywhere else
/// `powersave` pins the CPU to its minimum frequency and is never selected.
fn select_governor(epp: CpuEpp, available: &[String], current: &str, has_epp: bool) -> Option<String> {
    let offers = |name: &str| available.iter().any(|g| g == name);
    if epp == CpuEpp::Performance {
        return offers("performance").then(|| "performance".to_string());
    }
    let internal =
        has_epp && offers("powersave") && available.iter().all(|g| g == "performance" || g == "powersave");
    if internal {
        return Some("powersave".to_string());
    }
    // A dynamic governor picked by the user or the distribution is left alone. `powersave` may be
    // a leftover from an older PowerChord version.
    if !matches!(current, "performance" | "powersave") && offers(current) {
        return Some(current.to_string());
    }
    ["schedutil", "ondemand", "conservative"]
        .into_iter()
        .find(|g| offers(g))
        .map(str::to_string)
}

/// Applies governor and EPP. The governor goes first: with `performance` active, the kernel
/// refuses every other energy preference.
pub(crate) fn apply_epp(root: &Path, epp: CpuEpp, read_only: bool) -> Vec<ControlState> {
    let wanted = epp.to_string();
    let mut governor = PolicyTally::new(control_id::CPU_GOVERNOR, &wanted, "cpufreq");
    let mut preference = PolicyTally::new(control_id::CPU_EPP, &wanted, "cpufreq");

    for policy in cpufreq_policies(root) {
        let choices = |name: &str| {
            read_trimmed(&policy.join(name))
                .map(|raw| list_choices(&raw))
                .unwrap_or_default()
        };
        let gov_path = policy.join("scaling_governor");
        let epp_path = policy.join("energy_performance_preference");
        let has_epp = epp_path.exists();

        let governors = choices("scaling_available_governors");
        governor.merge_choices(&governors);
        let current = read_trimmed(&gov_path).unwrap_or_default();
        match select_governor(epp, &governors, &current, has_epp) {
            Some(target) => governor.apply(&gov_path, &target, read_only),
            None => governor.observe(&gov_path),
        }

        if has_epp {
            let preferences = choices("energy_performance_available_preferences");
            preference.merge_choices(&preferences);
            if preferences.contains(&wanted) {
                preference.apply(&epp_path, &wanted, read_only);
            } else {
                preference.observe(&epp_path);
            }
        } else {
            preference.seen += 1;
        }
    }

    let governor_count = governor.seen;
    let mut states = vec![preference.finish(
        read_only,
        "işlemci sürücüsü bu enerji tercihini sunmuyor",
    )];
    if governor_count > 0 {
        // The governor is derived from the preference, not requested by name.
        let mut state = governor.finish(read_only, "uygun bir işlemci yöneticisi (governor) yok");
        state.requested = None;
        states.push(state);
    }
    states
}

/// Rejects a preference the CPU driver does not offer.
pub(crate) fn validate_epp(root: &Path, epp: CpuEpp) -> Result<(), String> {
    let states = apply_epp(root, epp, true);
    let governor_covers = epp == CpuEpp::Performance;
    let usable = |s: &ControlState| s.status != ControlStatus::Unsupported;
    if states
        .iter()
        .any(|s| usable(s) && (s.id == control_id::CPU_EPP || governor_covers))
    {
        return Ok(());
    }
    let offered = states[0].choices.join(", ");
    Err(if offered.is_empty() {
        "bu işlemci sürücüsü enerji tercihi (EPP) desteklemiyor".to_string()
    } else {
        format!("enerji tercihi '{epp}' desteklenmiyor; sunulanlar: {offered}")
    })
}

pub(crate) fn has_boost_control(root: &Path) -> bool {
    !boost_switches(root).is_empty()
}

/// `(path, value for on, value for off, name)`; global switches first.
fn boost_switches(root: &Path) -> Vec<(PathBuf, &'static str, &'static str, &'static str)> {
    let cpu = root.join("devices/system/cpu");
    let mut switches = vec![
        (cpu.join("cpufreq/boost"), "1", "0", "cpufreq/boost"),
        // Inverted: writing 1 disables turbo.
        (cpu.join("intel_pstate/no_turbo"), "0", "1", "intel_pstate/no_turbo"),
    ];
    switches.extend(
        cpufreq_policies(root)
            .into_iter()
            .map(|p| (p.join("boost"), "1", "0", "policy/boost")),
    );
    switches.retain(|(path, ..)| is_writable_attr(path));
    switches
}

pub(crate) fn apply_boost(root: &Path, enabled: bool, read_only: bool) -> ControlState {
    let word = |on: bool| if on { "on" } else { "off" };
    let mut state = ControlState::new(control_id::CPU_BOOST, "cpu", "switch", "");
    state.choices = vec!["off".into(), "on".into()];
    state.requested = Some(word(enabled).into());

    let switches = boost_switches(root);
    if switches.is_empty() {
        return state.finish(
            ControlStatus::Unsupported,
            Some("yazılabilir bir turbo/boost anahtarı yok".to_string()),
        );
    }
    state.selected = state.requested.clone();
    let mut sources: Vec<&str> = switches.iter().map(|s| s.3).collect();
    sources.dedup();
    state.source = sources.join(", ");

    let mut failures = BTreeSet::new();
    let (mut mismatch, mut unverified) = (false, false);
    let mut observed = BTreeSet::new();
    for (path, on, off, name) in &switches {
        if !read_only {
            match write_verified(path, if enabled { on } else { off }, read_trimmed) {
                WriteResult::Confirmed => {}
                WriteResult::Mismatch(_) => {
                    mismatch = true;
                    failures.insert(format!("{name}: yazılan değer korunmadı"));
                }
                WriteResult::Unverified => unverified = true,
                WriteResult::Failed(err) => {
                    failures.insert(format!("{name}: {err}"));
                }
            }
        }
        if let Some(value) = read_trimmed(path) {
            observed.insert(word(value == *on));
        }
    }
    if !observed.is_empty() {
        let text = observed.into_iter().collect::<Vec<_>>().join(", ");
        state.observed = Some(text.into());
    }
    if read_only {
        return state.finish(
            ControlStatus::ReadOnly,
            Some("salt-okunur mod: yazılmadı".to_string()),
        );
    }
    if failures.is_empty() && unverified {
        return state.finish(ControlStatus::Unverified, Some(UNVERIFIED.to_string()));
    }
    if failures.is_empty() {
        state.applied = state.selected.clone();
        let global = switches.iter().any(|(.., name)| *name != "policy/boost");
        let policies = if global { 0 } else { cpufreq_policies(root).len() };
        let (status, reason) = coverage(switches.len(), policies);
        return state.finish(status, reason);
    }
    let status = if mismatch { ControlStatus::Mismatch } else { ControlStatus::Failed };
    let why = failures.into_iter().collect::<Vec<_>>().join("; ");
    state.finish(status, Some(why))
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CpuPowerConstraint {
    /// Kernel name, e.g. `long_term` (sustained) or `short_term` (burst).
    pub name: String,
    pub limit_mw: Option<u32>,
    /// Upper bound as advertised by the kernel. Advisory; not a validated device range.
    pub max_mw: Option<u32>,
    pub time_window_us: Option<u64>,
    /// The kernel grants write permission. PowerChord still does not write it.
    pub kernel_writable: bool,
}

/// One powercap zone. Zones overlap; do not add them.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CpuPowerDomain {
    pub zone: String,
    /// Kernel name, e.g. `package-0`, `core`, `psys`.
    pub name: String,
    pub parent: Option<String>,
    pub enabled: Option<bool>,
    pub constraints: Vec<CpuPowerConstraint>,
    /// Average draw since the previous sample. `None` when unreadable or not yet sampled.
    pub measured_w: Option<f32>,
}

/// A gap longer than this may hide a full counter wrap (or a suspend), so it starts over.
const MAX_ENERGY_GAP: Duration = Duration::from_secs(60);

#[derive(Debug, Default)]
pub(crate) struct CpuPowerMonitor {
    domains: Vec<CpuPowerDomain>,
    previous: BTreeMap<String, (u64, Duration)>,
}

impl CpuPowerMonitor {
    /// Re-reads zones and constraints. Called at startup and when limits may have changed.
    pub fn rediscover(&mut self, root: &Path) {
        self.previous.clear();
        let mut zones: Vec<String> = fs::read_dir(root.join("class/powercap"))
            .map(|entries| {
                entries
                    .flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .filter(|n| n.starts_with("intel-rapl") && n.contains(':'))
                    .collect()
            })
            .unwrap_or_default();
        zones.sort();
        self.domains = zones
            .into_iter()
            .filter_map(|zone| read_domain(root, zone))
            .collect();
    }

    pub fn sample(&mut self, root: &Path, now: Duration) {
        for domain in &mut self.domains {
            let dir = root.join("class/powercap").join(&domain.zone);
            let Some(energy) = read_u64(&dir.join("energy_uj")) else {
                self.previous.remove(&domain.zone);
                domain.measured_w = None;
                continue;
            };
            let (prev, at) = match self.previous.get(&domain.zone) {
                Some(&sample) => sample,
                None => {
                    self.previous.insert(domain.zone.clone(), (energy, now));
                    domain.measured_w = None;
                    continue;
                }
            };
            let elapsed = now.saturating_sub(at);
            if elapsed < Duration::from_millis(100) {
                continue;
            }
            self.previous.insert(domain.zone.clone(), (energy, now));
            let used_uj = if energy >= prev {
                Some(energy - prev)
            } else {
                read_u64(&dir.join("max_energy_range_uj"))
                    .filter(|&range| range >= prev)
                    .map(|range| range - prev + energy)
            };
            domain.measured_w = used_uj
                .filter(|_| elapsed <= MAX_ENERGY_GAP)
                // One decimal: the raw counter is root-only for good reason (power side channels).
                .map(|uj| ((uj as f64 / 1e5 / elapsed.as_secs_f64()).round() / 10.0) as f32);
        }
    }

    pub fn domains(&self) -> &[CpuPowerDomain] {
        &self.domains
    }

    /// Observed-only control entry per CPU package.
    pub fn states(&self) -> Vec<ControlState> {
        self.domains
            .iter()
            .filter(|d| d.name.starts_with("package"))
            .map(|d| {
                let mut state = ControlState::new(
                    control_id::CPU_PACKAGE_POWER,
                    &format!("{} ({})", d.name, d.zone),
                    "mW",
                    "powercap",
                );
                state.observed = d
                    .constraints
                    .iter()
                    .find(|c| c.name == "long_term")
                    .and_then(|c| c.limit_mw)
                    .map(ControlValue::from);
                state.finish(
                    ControlStatus::ObservedOnly,
                    Some(
                        "işlemci watt sınırı yalnızca izlenir: bu cihaz için belgelenmiş ve \
                         doğrulanmış bir yazma aralığı yok"
                            .to_string(),
                    ),
                )
            })
            .collect()
    }
}

fn read_domain(root: &Path, zone: String) -> Option<CpuPowerDomain> {
    let dir = root.join("class/powercap").join(&zone);
    let name = read_trimmed(&dir.join("name"))?;
    let to_mw = |uw: u64| u32::try_from(uw / 1000).ok();
    let constraints = (0..8)
        .map_while(|i| {
            let attr = |suffix: &str| dir.join(format!("constraint_{i}_{suffix}"));
            let limit = attr("power_limit_uw");
            limit.exists().then(|| CpuPowerConstraint {
                name: read_trimmed(&attr("name")).unwrap_or_else(|| format!("constraint_{i}")),
                limit_mw: read_u64(&limit).and_then(to_mw),
                // Zero is how firmware says "not specified".
                max_mw: read_u64(&attr("max_power_uw")).filter(|&v| v > 0).and_then(to_mw),
                time_window_us: read_u64(&attr("time_window_us")).filter(|&v| v > 0),
                kernel_writable: is_writable_attr(&limit),
            })
        })
        .collect();
    // `intel-rapl:0:1` is a child of `intel-rapl:0`.
    let parent = zone
        .rsplit_once(':')
        .map(|(p, _)| p.to_string())
        .filter(|p| p.contains(':'));
    Some(CpuPowerDomain {
        enabled: read_u64(&dir.join("enabled")).map(|v| v == 1),
        zone,
        name,
        parent,
        constraints,
        measured_w: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::fault::{self, Fault};
    use crate::testutil::{write_file, TempTree};

    fn policy(t: &TempTree, n: u32, governors: &str, governor: &str, epp: Option<&str>) -> PathBuf {
        let dir = t.sys.join(format!("devices/system/cpu/cpufreq/policy{n}"));
        write_file(&dir.join("scaling_available_governors"), governors);
        write_file(&dir.join("scaling_governor"), governor);
        if let Some(epp) = epp {
            write_file(&dir.join("energy_performance_preference"), epp);
            write_file(
                &dir.join("energy_performance_available_preferences"),
                "default performance balance_performance balance_power power",
            );
        }
        dir
    }

    fn read(dir: &Path, name: &str) -> String {
        read_trimmed(&dir.join(name)).unwrap()
    }

    #[test]
    fn acpi_cpufreq_is_never_pinned_to_powersave() {
        let t = TempTree::new("cpu-acpi");
        let all = "conservative ondemand userspace powersave performance schedutil";
        let a = policy(&t, 0, all, "performance", None);
        let b = policy(&t, 1, all, "ondemand", None);
        let c = policy(&t, 2, all, "powersave", None);
        let states = apply_epp(&t.sys, CpuEpp::Power, false);
        assert_eq!(read(&a, "scaling_governor"), "schedutil");
        assert_eq!(read(&b, "scaling_governor"), "ondemand", "user choice kept");
        assert_eq!(read(&c, "scaling_governor"), "schedutil", "old leftover repaired");
        assert!(!fault::writes("scaling_governor").contains(&"powersave".to_string()));
        assert_eq!(states[0].id, control_id::CPU_EPP);
        assert_eq!(states[0].status, ControlStatus::Unsupported);
        assert!(validate_epp(&t.sys, CpuEpp::Power).is_err());
        assert!(validate_epp(&t.sys, CpuEpp::Performance).is_ok());
    }

    #[test]
    fn passive_driver_with_epp_keeps_a_dynamic_governor() {
        // intel_cpufreq with HWP: EPP exists, but powersave is the real minimum-frequency one.
        let t = TempTree::new("cpu-passive");
        let p = policy(&t, 0, "performance schedutil powersave", "performance", Some("performance"));
        apply_epp(&t.sys, CpuEpp::BalancePower, false);
        assert_eq!(read(&p, "scaling_governor"), "schedutil");
        assert_eq!(read(&p, "energy_performance_preference"), "balance_power");
    }

    #[test]
    fn only_listed_preferences_are_written_and_failures_surface() {
        let t = TempTree::new("cpu-epp");
        let p = policy(&t, 0, "performance powersave", "powersave", Some("balance_power"));
        write_file(
            &p.join("energy_performance_available_preferences"),
            "default performance power",
        );
        let states = apply_epp(&t.sys, CpuEpp::BalancePerformance, false);
        assert_eq!(states[0].status, ControlStatus::Unsupported);
        assert!(fault::writes("energy_performance_preference").is_empty());
        let err = validate_epp(&t.sys, CpuEpp::BalancePerformance).unwrap_err();
        assert!(err.contains("default, performance, power"));

        fault::inject(
            &fs::canonicalize(&p).unwrap().join("energy_performance_preference"),
            Fault::Errno(libc::EBUSY),
        );
        let states = apply_epp(&t.sys, CpuEpp::Power, false);
        assert_eq!(states[0].status, ControlStatus::Failed);
        assert_eq!(states[0].observed, Some("balance_power".into()));
        assert!(states[0].is_problem());
    }

    #[test]
    fn boost_covers_policies_and_reports_a_firmware_refusal() {
        let t = TempTree::new("cpu-boost");
        assert_eq!(apply_boost(&t.sys, true, false).status, ControlStatus::Unsupported);
        let p = policy(&t, 0, "performance powersave", "powersave", None);
        write_file(&p.join("boost"), "1");
        let state = apply_boost(&t.sys, false, false);
        assert_eq!(state.status, ControlStatus::Applied);
        assert_eq!(read(&p, "boost"), "0");
        assert_eq!(state.source, "policy/boost");

        let no_turbo = t.sys.join("devices/system/cpu/intel_pstate/no_turbo");
        write_file(&no_turbo, "1");
        fault::inject(&no_turbo, Fault::Errno(libc::EPERM));
        let state = apply_boost(&t.sys, true, false);
        assert_eq!(state.status, ControlStatus::Failed);
        assert_eq!(state.observed, Some("off, on".into()));
    }

    fn rapl(t: &TempTree, zone: &str, name: &str, energy: u64) -> PathBuf {
        let dir = t.sys.join("class/powercap").join(zone);
        write_file(&dir.join("name"), name);
        write_file(&dir.join("energy_uj"), &energy.to_string());
        write_file(&dir.join("max_energy_range_uj"), "1000000000");
        dir
    }

    #[test]
    fn rapl_range_10_to_25_w_is_observed_only() {
        let t = TempTree::new("cpu-rapl");
        let pkg = rapl(&t, "intel-rapl:0", "package-0", 0);
        for (i, name, limit, window) in
            [(0, "long_term", "10000000", "28000000"), (1, "short_term", "25000000", "2440")]
        {
            write_file(&pkg.join(format!("constraint_{i}_name")), name);
            write_file(&pkg.join(format!("constraint_{i}_power_limit_uw")), limit);
            write_file(&pkg.join(format!("constraint_{i}_max_power_uw")), "25000000");
            write_file(&pkg.join(format!("constraint_{i}_time_window_us")), window);
        }
        rapl(&t, "intel-rapl:0:0", "core", 0);
        write_file(&t.sys.join("class/powercap/intel-rapl/enabled"), "1");

        let mut monitor = CpuPowerMonitor::default();
        monitor.rediscover(&t.sys);
        let domains = monitor.domains();
        assert_eq!(domains.len(), 2);
        assert_eq!(domains[0].constraints[0].limit_mw, Some(10_000));
        assert_eq!(domains[0].constraints[1].max_mw, Some(25_000));
        assert_eq!(domains[0].constraints[0].time_window_us, Some(28_000_000));
        assert_eq!(domains[1].parent.as_deref(), Some("intel-rapl:0"));

        let states = monitor.states();
        assert_eq!(states.len(), 1, "only the package, never a sum of domains");
        assert_eq!(states[0].status, ControlStatus::ObservedOnly);
        assert_eq!(states[0].observed, Some(ControlValue::Number(10_000)));
        assert_eq!(fault::write_count(), 0);
    }

    #[test]
    fn measured_draw_handles_counter_wrap_gaps_and_unreadable_counters() {
        let t = TempTree::new("cpu-energy");
        let pkg = rapl(&t, "intel-rapl:0", "package-0", 990_000_000);
        let mut monitor = CpuPowerMonitor::default();
        monitor.rediscover(&t.sys);
        let at = |s: u64| Duration::from_secs(s);
        monitor.sample(&t.sys, at(100));
        assert_eq!(monitor.domains()[0].measured_w, None);
        // 10 J to the wrap plus 20 J after it, over 2 s.
        write_file(&pkg.join("energy_uj"), "20000000");
        monitor.sample(&t.sys, at(102));
        assert!((monitor.domains()[0].measured_w.unwrap() - 15.0).abs() < 0.01);
        write_file(&pkg.join("energy_uj"), "30000000");
        monitor.sample(&t.sys, at(1000));
        assert_eq!(monitor.domains()[0].measured_w, None, "gap may hide a wrap");
        fs::remove_file(pkg.join("energy_uj")).unwrap();
        monitor.sample(&t.sys, at(1001));
        assert_eq!(monitor.domains()[0].measured_w, None);
    }

    #[test]
    fn a_preference_only_some_policies_offer_is_partial() {
        let t = TempTree::new("cpu-partial");
        policy(&t, 0, "performance powersave", "powersave", Some("performance"));
        let odd = policy(&t, 1, "performance powersave", "powersave", Some("performance"));
        write_file(&odd.join("energy_performance_available_preferences"), "default performance");
        policy(&t, 2, "performance", "performance", None);
        for state in apply_epp(&t.sys, CpuEpp::Power, false) {
            assert_ne!(state.status, ControlStatus::Applied, "{state:?}");
            assert_ne!(state.status, ControlStatus::Unsupported, "{state:?}");
            assert!(state.reason.is_some());
        }
        let epp = &apply_epp(&t.sys, CpuEpp::Power, false)[0];
        assert_eq!(epp.status, ControlStatus::Partial);
        assert!(epp.reason.as_ref().unwrap().contains("1/3"), "{epp:?}");
        assert_eq!(epp.applied, Some("power".into()));
    }

    #[test]
    fn boost_switches_on_some_policies_only_are_partial() {
        let t = TempTree::new("cpu-boost-partial");
        let first = policy(&t, 0, "schedutil", "schedutil", None);
        let second = policy(&t, 1, "schedutil", "schedutil", None);
        write_file(&first.join("boost"), "1");
        let state = apply_boost(&t.sys, false, false);
        assert_eq!(state.status, ControlStatus::Partial);
        assert!(state.reason.unwrap().contains("1/2"));
        write_file(&second.join("boost"), "1");
        assert_eq!(apply_boost(&t.sys, false, false).status, ControlStatus::Applied);
    }
}
