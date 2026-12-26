//! Plans the way back to the state before a switch, for every output the switch disturbed.
//!
//! Only state that can be restated and read back is restored. An output that was off before is
//! never turned off here, and a mode that is no longer offered is never forced.

use super::apply::{find, plan_switch};
use super::{
    is_safe_connector_name, kde, sway, xrandr, CommandRunner, CommandSpec, DisplayBackendKind,
    DisplayMode, DisplayOutput,
};

/// One disturbed output.
pub(super) struct Restore<'a> {
    /// State to return to.
    pub before: &'a DisplayOutput,
    /// The previous mode as it is listed now.
    pub mode: DisplayMode,
    /// Only the mode differs. Restating the position as well could pin an automatic layout.
    pub mode_only: bool,
}

pub(super) struct Undo {
    pub commands: Vec<CommandSpec>,
    /// Previous mode of the switched output, to be read back.
    pub mode: DisplayMode,
}

/// The mode `before` ran, as listed now; ids may have been renumbered.
fn relisted(before: &DisplayOutput, now: &DisplayOutput) -> Option<DisplayMode> {
    let previous = before.current.as_ref()?;
    if now.modes.is_empty() && !now.enabled {
        // Sway lists no modes for an output that is off.
        return Some(previous.clone());
    }
    now.modes
        .iter()
        .filter(|m| m.same_timing(previous))
        .min_by_key(|m| (m.id != previous.id, m.refresh_mhz.abs_diff(previous.refresh_mhz)))
        .cloned()
}

/// `Err` when the switched output `name` itself cannot be restored.
pub(super) fn plan_undo(
    backend: DisplayBackendKind,
    runner: &dyn CommandRunner,
    before: &[DisplayOutput],
    now: &[DisplayOutput],
    name: &str,
) -> Result<Undo, String> {
    let pair = |name: &str| Some((find(before, name)?, find(now, name)?));
    let mode = pair(name)
        .and_then(|(old, new)| relisted(old, new))
        .ok_or("önceki mod artık sunulmadığı için geri alınamadı")?;

    let restores = before.iter().filter_map(|old| {
        let new = find(now, &old.name)?;
        old.changed_property(new, false)?;
        let restorable =
            old.is_active() && !old.mirrored && is_safe_connector_name(&old.name) && new.connected;
        Some(Restore {
            before: old,
            mode: relisted(old, new).filter(|_| restorable)?,
            mode_only: old.changed_property(new, true).is_none(),
        })
    });
    let restores: Vec<Restore> = restores.collect();
    let commands = match backend {
        _ if restores.is_empty() => Vec::new(),
        DisplayBackendKind::KdeKscreen => vec![kde::restore_command(&restores)],
        DisplayBackendKind::Sway => vec![sway::restore_command(&restores)],
        DisplayBackendKind::X11Xrandr => vec![xrandr::restore_command(&restores)],
        // Every rule is complete anyway. Another output whose rule cannot be restated is left
        // to the read-back, which will report it.
        _ => restores
            .iter()
            .map(|r| (r.before.name == name, plan_switch(backend, runner, r.before, &r.mode)))
            .filter(|(switched, command)| *switched || command.is_ok())
            .map(|(_, command)| command)
            .collect::<Result<_, _>>()?,
    };
    Ok(Undo { commands, mode })
}
