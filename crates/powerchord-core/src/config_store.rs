//! Durable storage for [`PowerChordConfig`]: tolerant loading, backups and atomic saves.
//!
//! Loading never fails and never discards more than it has to. A syntax error yields defaults,
//! a single bad value yields the default for that value only. Whenever the file on disk holds
//! something this version could not represent, the original is preserved as `<name>.bak-N`
//! before the first save replaces it. If it cannot be preserved, saving is refused.
//!
//! The root daemon only uses a file that nobody but root can write. It neither reads settings from
//! nor writes to any other file, and works with defaults instead.
//!
//! A file that could not be read, or that appeared after the start, is never overwritten.

use std::ffi::{OsStr, OsString};
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{fchown, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::Deserialize;
use toml::{Table, Value};

use crate::backend::CoreError;
use crate::chord::{ChordId, ChordProfile};
use crate::config::{KeyboardConfig, PowerChordConfig};
use crate::directory::Directory;
use crate::fan::FanCurve;
use crate::process::effective_uid;
use crate::telemetry::TelemetrySnapshot;

const MAX_SYMLINKS: usize = 16;
const MAX_BACKUPS: u32 = 999;
const MAX_LISTED_FIELDS: usize = 5;
/// Far above any real configuration, which is a few KiB.
const MAX_TRUSTED_BYTES: u64 = 1024 * 1024;
const CREATE_NEW: libc::c_int = libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL;

/// In-process state that travels with a config but is never written to disk or sent over IPC.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConfigRuntime {
    /// The user's own choice while a hold or automation overrides `active_chord`.
    chosen: Option<ChordId>,
    held: bool,
    load_warnings: Vec<String>,
    load_notes: Vec<String>,
    save_warning: Option<String>,
    backup_pending: bool,
    /// The file was never read, or refused as untrusted. It stays as it is until the next start.
    refused: bool,
    /// There was no file. The first save may create one, but not replace one.
    absent: bool,
}

impl PowerChordConfig {
    /// Loads the config from disk, or returns defaults when there is no file.
    ///
    /// Unreadable, invalid or (for root) untrusted content never fails the call; see
    /// [`Self::storage_warnings`].
    pub fn load_from_path(path: &Path) -> Result<Self, CoreError> {
        Ok(Self::load_owned_by(path, required_owner()))
    }

    fn load_owned_by(path: &Path, owner: Option<u32>) -> Self {
        let content = match owner {
            Some(owner) => read_trusted(path, owner),
            None => fs::read(path).map(Ok),
        };
        let bytes = match content {
            Ok(Ok(bytes)) => bytes,
            Ok(Err(reason)) => return Self::refused(path, &reason),
            // The target of a link may appear later, for example on a disk not mounted yet.
            Err(err)
                if matches!(err.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory)
                    && !path.is_symlink() =>
            {
                let mut cfg = Self::default();
                cfg.runtime.absent = true;
                return cfg;
            }
            Err(err) => {
                let mut cfg = Self::default();
                cfg.runtime.refused = true;
                cfg.runtime.load_warnings.push(format!(
                    "Yapılandırma dosyası okunamadı ve değiştirilmeyecek; varsayılan ayarlarla \
                     başlandı ({}): {err}. Sorunu giderip PowerChord'u yeniden başlatın",
                    path.display()
                ));
                return cfg;
            }
        };
        let parsed = std::str::from_utf8(&bytes)
            .map_err(|err| err.to_string())
            .and_then(|raw| toml::from_str::<Table>(raw).map_err(|err| err.message().to_string()));
        match parsed {
            Ok(user) => Self::from_user_table(&user),
            Err(reason) => Self::unusable(path, &reason),
        }
    }

    fn refused(path: &Path, reason: &str) -> Self {
        let mut cfg = Self::default();
        cfg.runtime.refused = true;
        cfg.runtime.load_warnings.push(format!(
            "Yapılandırma dosyası güvenli değil, kullanılmadı ve değiştirilmeyecek; varsayılan \
             ayarlarla başlandı ({}): {reason}. Dosya root'a ait olmalı ve yalnızca root yazabilmeli; \
             düzelttikten sonra servisi yeniden başlatın",
            path.display()
        ));
        cfg
    }

    fn unusable(path: &Path, reason: &str) -> Self {
        let mut cfg = Self::default();
        cfg.runtime.backup_pending = true;
        cfg.runtime.load_warnings.push(format!(
            "Yapılandırma okunamadı, varsayılan ayarlar kullanılıyor ({}): {reason}",
            path.display()
        ));
        cfg
    }

    /// Lays the file over the defaults so that missing fields, from any older version, are filled.
    fn from_user_table(user: &Table) -> Self {
        let defaults = Table::try_from(Self::default()).expect("default config serializes");
        let mut leaves = Vec::new();
        collect_leaves(user, &mut Vec::new(), &mut leaves);

        let mut merged = defaults.clone();
        for (path, value) in &leaves {
            set_path(&mut merged, path, value);
        }
        let mut rejected = Vec::new();
        let mut cfg = Self::deserialize(Value::Table(merged)).unwrap_or_else(|_| {
            // Something does not fit. Keep every value that is individually acceptable.
            let mut accepted = defaults;
            for (path, value) in &leaves {
                let mut candidate = accepted.clone();
                set_path(&mut candidate, path, value);
                if Self::deserialize(Value::Table(candidate.clone())).is_ok() {
                    accepted = candidate;
                } else {
                    rejected.push(path.join("."));
                }
            }
            Self::deserialize(Value::Table(accepted)).expect("only accepted values were merged")
        });

        let known = Table::try_from(&cfg).expect("config serializes");
        let mut unknown = Vec::new();
        for (key, value) in user {
            collect_unknown(key, value, known.get(key), &mut unknown);
        }
        unknown.retain(|path| !rejected.contains(path));
        rejected.extend(cfg.repair());

        if !rejected.is_empty() {
            cfg.runtime.backup_pending = true;
            cfg.runtime.load_warnings.push(format!(
                "Yapılandırmadaki geçersiz değerler varsayılanla değiştirildi: {}",
                summarize(&rejected)
            ));
        }
        if !unknown.is_empty() {
            // Written by another version. Saving would drop these, so keep a copy first.
            cfg.runtime.backup_pending = true;
            cfg.runtime.load_notes.push(format!(
                "Yapılandırmada bu sürümün tanımadığı alanlar var: {}",
                summarize(&unknown)
            ));
        }
        cfg
    }

    /// Replaces values that parse but are unsafe or meaningless. Returns the affected fields.
    fn repair(&mut self) -> Vec<String> {
        let mut repaired = Vec::new();
        for (id, profile) in &mut self.profiles {
            let default = ChordProfile::default_for(*id);
            if profile.id != *id {
                profile.id = *id;
                repaired.push(format!("profiles.{id}.id"));
            }
            for (name, curve, fallback) in [
                ("cpu_fan_curve", &mut profile.cpu_fan_curve, default.cpu_fan_curve),
                ("gpu_fan_curve", &mut profile.gpu_fan_curve, default.gpu_fan_curve),
            ] {
                if FanCurve::validate(curve).is_err() {
                    *curve = fallback;
                    repaired.push(format!("profiles.{id}.{name}"));
                }
            }
            if profile.brightness_pct.is_some_and(|pct| pct > 100) {
                profile.brightness_pct = default.brightness_pct;
                repaired.push(format!("profiles.{id}.brightness_pct"));
            }
        }
        let default = KeyboardConfig::default();
        for (index, zone) in self.keyboard.zones.iter_mut().enumerate() {
            if !is_rgb_hex(zone) {
                zone.clone_from(&default.zones[index]);
                repaired.push(format!("keyboard.zones[{index}]"));
            }
        }
        if self.keyboard.brightness > 100 {
            self.keyboard.brightness = default.brightness;
            repaired.push("keyboard.brightness".to_string());
        }
        repaired
    }

    /// Atomically and durably replaces the config file.
    pub fn save_to_path(&self, path: &Path) -> Result<(), CoreError> {
        self.store(path, required_owner()).map(|_| ())
    }

    /// Saves and remembers the outcome, so a failure reaches the snapshot instead of being lost.
    pub fn persist(&mut self, path: &Path) {
        self.persist_owned_by(path, required_owner());
    }

    fn persist_owned_by(&mut self, path: &Path, owner: Option<u32>) {
        match self.store(path, owner) {
            Ok(backup) => {
                self.runtime.save_warning = None;
                self.runtime.backup_pending = false;
                self.runtime.absent = false;
                if let Some(backup) = backup {
                    self.runtime.load_warnings.push(format!(
                        "Önceki yapılandırma dosyası korundu: {}",
                        backup.display()
                    ));
                }
            }
            Err(err) => {
                self.runtime.save_warning = Some(format!(
                    "Ayarlar diske kaydedilemedi, yeniden başlatınca kaybolabilir ({}): {err}",
                    path.display()
                ));
            }
        }
    }

    /// Returns the backup created for this save, if one was needed.
    fn store(&self, path: &Path, owner: Option<u32>) -> Result<Option<PathBuf>, CoreError> {
        if self.runtime.refused {
            let reason = "başlangıçta okunamayan veya güvenli olmayan dosyanın üzerine yazılmaz; \
                          düzelttikten sonra PowerChord'u yeniden başlatın";
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, reason).into());
        }
        let serialized = match self.runtime.chosen {
            Some(chosen) => {
                let mut on_disk = self.clone();
                on_disk.active_chord = chosen;
                // Follows the active profile, so the override must not leak into it.
                on_disk.lcd_overdrive = self.profile(chosen).lcd_overdrive;
                toml::to_string_pretty(&on_disk)?
            }
            None => toml::to_string_pretty(self)?,
        };
        if owner.is_some() && serialized.len() as u64 > MAX_TRUSTED_BYTES {
            // It would be refused at the next start.
            return Err(io::Error::other("yapılandırma 1 MiB sınırını aşıyor").into());
        }
        let target = Target::open(path, owner)?;
        if self.runtime.absent && target.existing.is_some() {
            return Err(appeared().into());
        }
        let backup = if self.runtime.backup_pending {
            target.back_up()?
        } else {
            None
        };
        target.replace(serialized.as_bytes(), keep_owner)?;
        Ok(backup.map(|name| target.path.with_file_name(name)))
    }

    /// The chord the user chose. This is what `active_chord` means in the file; in memory it
    /// differs from the active one while a hold or automation is in force.
    pub fn chosen_chord(&self) -> ChordId {
        self.runtime.chosen.unwrap_or(self.active_chord)
    }

    /// Makes `chord` the user's choice and the active one. Ends every override.
    pub fn choose_chord(&mut self, chord: ChordId) {
        self.active_chord = chord;
        self.runtime.chosen = None;
        self.runtime.held = false;
    }

    /// Activates `chord` without touching the user's choice.
    pub fn override_chord(&mut self, chord: ChordId) {
        let chosen = self.chosen_chord();
        self.active_chord = chord;
        self.runtime.chosen = (chord != chosen).then_some(chosen);
    }

    /// Starts, changes or (with `None`) ends a temporary hold. Returns the chord to activate, for
    /// the end that is the user's choice, or `None` when there is nothing to do.
    pub fn apply_hold(&mut self, chord: Option<ChordId>) -> Option<ChordId> {
        let was_held = std::mem::replace(&mut self.runtime.held, chord.is_some());
        chord.or_else(|| was_held.then(|| self.chosen_chord()))
    }

    pub fn is_held(&self) -> bool {
        self.runtime.held
    }

    /// Problems the user should see. Included in every snapshot's telemetry warnings.
    pub fn storage_warnings(&self) -> Vec<String> {
        let runtime = &self.runtime;
        runtime.load_warnings.iter().chain(&runtime.save_warning).cloned().collect()
    }

    /// Details that only belong in the log.
    pub fn storage_notes(&self) -> &[String] {
        &self.runtime.load_notes
    }

    /// Adds storage problems to the telemetry of a snapshot.
    pub fn annotate(&self, mut telemetry: TelemetrySnapshot) -> TelemetrySnapshot {
        telemetry.warnings.extend(self.storage_warnings());
        telemetry
    }
}

/// `rrggbb` with an optional leading `#`.
pub fn is_rgb_hex(value: &str) -> bool {
    let hex = value.strip_prefix('#').unwrap_or(value);
    hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit())
}

fn summarize(fields: &[String]) -> String {
    let mut text = fields[..fields.len().min(MAX_LISTED_FIELDS)].join(", ");
    if fields.len() > MAX_LISTED_FIELDS {
        text.push_str(&format!(" (+{})", fields.len() - MAX_LISTED_FIELDS));
    }
    text
}

fn collect_leaves(table: &Table, prefix: &mut Vec<String>, out: &mut Vec<(Vec<String>, Value)>) {
    for (key, value) in table {
        prefix.push(key.clone());
        match value {
            Value::Table(inner) => collect_leaves(inner, prefix, out),
            leaf => out.push((prefix.clone(), leaf.clone())),
        }
        prefix.pop();
    }
}

fn set_path(table: &mut Table, path: &[String], value: &Value) {
    let (last, parents) = path.split_last().expect("leaf paths are never empty");
    let mut current = table;
    for key in parents {
        let slot = current
            .entry(key.clone())
            .or_insert_with(|| Value::Table(Table::new()));
        if !slot.is_table() {
            *slot = Value::Table(Table::new());
        }
        current = slot.as_table_mut().expect("slot was just made a table");
    }
    current.insert(last.clone(), value.clone());
}

/// Lists what is in the file but would be missing after a save, at any depth.
fn collect_unknown(path: &str, user: &Value, known: Option<&Value>, out: &mut Vec<String>) {
    match (user, known) {
        (_, None) => out.push(path.to_string()),
        (Value::Table(user), Some(Value::Table(known))) => {
            for (key, value) in user {
                collect_unknown(&format!("{path}.{key}"), value, known.get(key), out);
            }
        }
        (Value::Array(user), Some(Value::Array(known))) => {
            for (index, value) in user.iter().enumerate() {
                collect_unknown(&format!("{path}[{index}]"), value, known.get(index), out);
            }
        }
        _ => {}
    }
}

fn parent_dir(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

/// Set when the configuration is acted on with root privileges: only this user may have written it.
fn required_owner() -> Option<u32> {
    (effective_uid() == 0).then_some(0)
}

/// Why a file must not decide what root does, or `None` if it may.
fn distrust(meta: &Metadata, owner: u32) -> Option<String> {
    if !meta.is_file() {
        Some("normal bir dosya değil".to_string())
    } else if meta.uid() != owner {
        Some(format!("sahibi root değil (uid {})", meta.uid()))
    } else if meta.mode() & 0o022 != 0 {
        Some("grup veya diğer kullanıcılar yazabiliyor".to_string())
    } else if meta.len() > MAX_TRUSTED_BYTES {
        Some("1 MiB sınırını aşıyor".to_string())
    } else {
        None
    }
}

/// Reads a file for root, or tells why its content is refused. Checks the opened file, so it cannot
/// be exchanged in between. Symlinks are fine: what counts is who controls the file.
fn read_trusted(path: &Path, owner: u32) -> io::Result<Result<Vec<u8>, String>> {
    // O_NONBLOCK: a FIFO must not block the daemon.
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)?;
    if let Some(reason) = distrust(&file.metadata()?, owner) {
        return Ok(Err(reason));
    }
    let mut content = Vec::new();
    file.take(MAX_TRUSTED_BYTES).read_to_end(&mut content)?;
    Ok(Ok(content))
}

/// Follows symlinks so that a linked (dotfiles) config stays linked and its target is updated.
///
/// With an `owner`, links of anyone else are refused, as they could redirect a privileged write.
fn resolve_symlinks(path: &Path, owner: Option<u32>) -> io::Result<PathBuf> {
    let mut current = path.to_path_buf();
    for _ in 0..MAX_SYMLINKS {
        match fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() => {
                if owner.is_some_and(|owner| meta.uid() != owner) {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "config symlink is not owned by root",
                    ));
                }
                current = parent_dir(&current).join(fs::read_link(&current)?);
            }
            Ok(_) => return Ok(current),
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(current),
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::other("too many levels of symbolic links"))
}

/// The file to replace, in a directory that stays the same until the save is complete.
struct Target {
    /// With symlinks resolved. Only for messages; everything else goes through `directory`.
    path: PathBuf,
    directory: Directory,
    name: OsString,
    existing: Option<Metadata>,
}

impl Target {
    fn open(path: &Path, owner: Option<u32>) -> io::Result<Self> {
        let refuse = |reason: &str| Err(io::Error::new(io::ErrorKind::PermissionDenied, reason));
        let resolved = resolve_symlinks(path, owner)?;
        let parent = parent_dir(&resolved);
        // Root creates its own directory, but nothing at the far end of a dangling link.
        if owner.is_none() || resolved == path {
            fs::create_dir_all(parent)?;
        }
        let directory = Directory::open(parent)?;
        let name = resolved
            .file_name()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid file name"))?
            .to_os_string();
        // O_PATH needs no permission on the file itself.
        let existing = match directory.open_file(&name, libc::O_PATH, 0) {
            Ok(file) => Some(file.metadata()?),
            Err(err) if err.kind() == io::ErrorKind::NotFound => None,
            Err(err) => return Err(err),
        };
        if existing.as_ref().is_some_and(|meta| !meta.is_file()) {
            let reason = "config path is not a regular file";
            return Err(io::Error::new(io::ErrorKind::InvalidInput, reason));
        }
        if let Some(owner) = owner {
            let meta = directory.handle().metadata()?;
            // In a sticky directory only the owner of a file can replace it.
            if meta.uid() != owner || (meta.mode() & 0o022 != 0 && meta.mode() & 0o1000 == 0) {
                return refuse("dizini root dışındaki kullanıcılar değiştirebiliyor");
            }
            if let Some(reason) = existing.as_ref().and_then(|meta| distrust(meta, owner)) {
                return refuse(&format!("güvenilmeyen dosya değiştirilmedi: {reason}"));
            }
        }
        Ok(Self { path: resolved, directory, name, existing })
    }

    fn sibling(&self, prefix: &str, suffix: &str) -> OsString {
        let mut name = OsString::from(prefix);
        name.push(&self.name);
        name.push(suffix);
        name
    }

    /// Preserves the current file under the first free `.bak-N` name and returns that name.
    /// Existing backups are kept.
    fn back_up(&self) -> io::Result<Option<OsString>> {
        for index in 1..=MAX_BACKUPS {
            let backup = self.sibling("", &format!(".bak-{index}"));
            // A hard link never overwrites, keeps mode and owner, and works for unreadable content.
            let result = self.directory.hard_link(&self.name, &backup).or_else(|err| {
                match err.kind() {
                    io::ErrorKind::AlreadyExists | io::ErrorKind::NotFound => Err(err),
                    _ => self.copy_to(&backup),
                }
            });
            match result {
                Ok(()) => return Ok(Some(backup)),
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
                Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(err) => return Err(err),
            }
        }
        Err(io::Error::other("too many config backups"))
    }

    fn copy_to(&self, destination: &OsStr) -> io::Result<()> {
        let mut source = self.directory.open_file(&self.name, libc::O_RDONLY, 0)?;
        let mut content = Vec::new();
        source.read_to_end(&mut content)?;
        let mode = source.metadata()?.mode() & 0o777;
        let mut file = self.directory.open_file(destination, CREATE_NEW, mode)?;
        file.write_all(&content).and_then(|()| file.sync_all()).inspect_err(|_| {
            let _ = self.directory.remove_file(destination);
        })
    }

    /// Replaces the file in one step. `keep_owner` gives the new file the owner of the old one.
    fn replace(
        &self,
        content: &[u8],
        keep_owner: impl Fn(&File, &Metadata) -> io::Result<()>,
    ) -> io::Result<()> {
        let (tmp_name, mut tmp) = self.create_temp()?;
        let written = (|| {
            tmp.write_all(content)?;
            if let Some(meta) = &self.existing {
                keep_owner(&tmp, meta)?;
            }
            let mode = self.existing.as_ref().map_or(0o644, |meta| meta.mode() & 0o777);
            tmp.set_permissions(fs::Permissions::from_mode(mode))?;
            tmp.sync_all()?;
            if self.existing.is_some() {
                self.directory.rename(&tmp_name, &self.name)
            } else {
                self.create_from(&tmp_name)
            }
        })();
        if let Err(err) = written {
            let _ = self.directory.remove_file(&tmp_name);
            return Err(err);
        }
        match self.directory.handle().sync_all() {
            // Some filesystems cannot sync a directory. The rename itself already succeeded.
            Err(err) if err.kind() != io::ErrorKind::InvalidInput => Err(err),
            _ => Ok(()),
        }
    }

    /// Gives a finished temporary file its name, but never replaces another file.
    fn create_from(&self, tmp_name: &OsStr) -> io::Result<()> {
        let created = match self.directory.hard_link(tmp_name, &self.name) {
            Ok(()) => {
                let _ = self.directory.remove_file(tmp_name);
                Ok(())
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Err(err),
            // Not every filesystem has hard links.
            Err(_) => self
                .directory
                .open_file(&self.name, CREATE_NEW, 0o600)
                .and_then(|_| self.directory.rename(tmp_name, &self.name)),
        };
        created.map_err(|err| match err.kind() {
            io::ErrorKind::AlreadyExists => appeared(),
            _ => err,
        })
    }

    fn create_temp(&self) -> io::Result<(OsString, File)> {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        loop {
            let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
            let name = self.sibling(".", &format!(".tmp.{}.{unique}", std::process::id()));
            match self.directory.open_file(&name, CREATE_NEW, 0o600) {
                Ok(file) => return Ok((name, file)),
                // Left behind by a crash of an earlier process with the same PID.
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
                Err(err) => return Err(err),
            }
        }
    }
}

fn appeared() -> io::Error {
    let reason = "dosya PowerChord başladıktan sonra oluşturulmuş, üzerine yazılmadı; \
                  kullanmak için PowerChord'u yeniden başlatın";
    io::Error::new(io::ErrorKind::AlreadyExists, reason)
}

/// Fails rather than leaving the file to someone else, who might then be unable to use it, or able
/// to change it.
fn keep_owner(file: &File, old: &Metadata) -> io::Result<()> {
    let new = file.metadata()?;
    if (new.uid(), new.gid()) == (old.uid(), old.gid()) {
        return Ok(());
    }
    fchown(file, Some(old.uid()), Some(old.gid())).map_err(|err| {
        io::Error::new(err.kind(), format!("dosyanın sahibi veya grubu korunamadı: {err}"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::HardwareBackend;
    use crate::chord::CpuEpp;
    use crate::config::ThemeId;
    use crate::mock::MockNitro16Backend;
    use std::os::unix::fs::symlink;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let dir = std::env::temp_dir().join(format!(
                "powerchord-store-{label}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn config(&self, content: &str) -> PathBuf {
            let path = self.0.join("config.toml");
            fs::write(&path, content).unwrap();
            path
        }

        fn names(&self) -> Vec<String> {
            let mut names: Vec<_> = fs::read_dir(&self.0)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o700));
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn corrupt_file_survives_the_next_save_and_is_reported() {
        let dir = TempDir::new("corrupt");
        let path = dir.config("active_chord = \"max\"\nthis is not toml");
        let mut backend = MockNitro16Backend::new(Some(path.clone()));
        let warnings = backend.snapshot().telemetry.warnings;
        assert!(warnings.iter().any(|w| w.contains("okunamadı")), "{warnings:?}");

        backend.set_chord(ChordId::Low).unwrap();
        backend.set_chord(ChordId::Medium).unwrap();

        assert_eq!(dir.names(), ["config.toml", "config.toml.bak-1"]);
        let kept = fs::read_to_string(dir.0.join("config.toml.bak-1")).unwrap();
        assert_eq!(kept, "active_chord = \"max\"\nthis is not toml");
        let reloaded = PowerChordConfig::load_from_path(&path).unwrap();
        assert_eq!(reloaded.active_chord, ChordId::Medium);
        assert!(reloaded.storage_warnings().is_empty());
    }

    #[test]
    fn a_hold_is_never_saved_as_the_users_choice() {
        let dir = TempDir::new("hold");
        let path = dir.0.join("config.toml");
        let saved = || PowerChordConfig::load_from_path(&path).unwrap().active_chord;
        let mut backend = MockNitro16Backend::new(Some(path.clone()));
        backend.set_chord(ChordId::MaxLlm).unwrap();

        backend.set_chord_hold(Some(ChordId::Low)).unwrap();
        backend.set_boot_sound(true).unwrap();
        assert_eq!(backend.snapshot().active_chord, ChordId::Low);
        assert_eq!(saved(), ChordId::MaxLlm);

        backend.set_chord_hold(Some(ChordId::Max)).unwrap();
        backend.set_chord_hold(None).unwrap();
        assert!(!backend.chord_hold_active());
        assert_eq!(backend.snapshot().active_chord, ChordId::MaxLlm);

        backend.set_chord_hold(Some(ChordId::Low)).unwrap();
        backend.set_chord(ChordId::Max).unwrap();
        assert!(!backend.chord_hold_active());
        backend.set_chord_hold(None).unwrap();
        assert_eq!(backend.snapshot().active_chord, ChordId::Max);
        assert_eq!(saved(), ChordId::Max);
    }

    #[test]
    fn backups_are_never_overwritten() {
        let dir = TempDir::new("numbered");
        let path = dir.config("[[[");
        fs::write(dir.0.join("config.toml.bak-1"), "older").unwrap();
        let mut cfg = PowerChordConfig::load_from_path(&path).unwrap();
        cfg.persist(&path);
        assert_eq!(fs::read_to_string(dir.0.join("config.toml.bak-1")).unwrap(), "older");
        assert_eq!(fs::read_to_string(dir.0.join("config.toml.bak-2")).unwrap(), "[[[");
    }

    #[test]
    fn non_utf8_content_is_preserved() {
        let dir = TempDir::new("binary");
        let path = dir.config("");
        fs::write(&path, [0xff, 0xfe, 0x00]).unwrap();
        let mut cfg = PowerChordConfig::load_from_path(&path).unwrap();
        cfg.persist(&path);
        assert_eq!(fs::read(dir.0.join("config.toml.bak-1")).unwrap(), [0xff, 0xfe, 0x00]);
    }

    /// Written by the first release's daemon after `mode max` and `fan custom`.
    #[test]
    fn file_from_the_first_release_only_gains_new_settings() {
        let original = include_str!("../testdata/config-first-release.toml");
        let dir = TempDir::new("first-release");
        let path = dir.config(original);
        let mut cfg = PowerChordConfig::load_from_path(&path).unwrap();
        assert_eq!(cfg.active_chord, ChordId::Max);
        assert!(cfg.storage_warnings().is_empty() && cfg.storage_notes().is_empty());
        cfg.persist(&path);
        let without_additions = fs::read_to_string(&path)
            .unwrap()
            .replace("[display]\nallow_nearest_rate = false\nexternal_connectors = []\n\n", "")
            .replace("dgpu_tgp_user_set = false\n", "")
            .replace("gaming_target = \"max\"\nllm_target = \"max-llm\"\n", "");
        assert_eq!(without_additions, original);
        assert_eq!(dir.names(), ["config.toml"]);
    }

    #[test]
    fn old_file_with_missing_fields_keeps_what_it_has() {
        let dir = TempDir::new("old");
        let path = dir.config(
            "active_chord = \"max\"\n[automation]\nauto_max_on_gaming = false\n\
             [profiles.low]\ncpu_boost = true\n",
        );
        let mut cfg = PowerChordConfig::load_from_path(&path).unwrap();
        assert_eq!(cfg.active_chord, ChordId::Max);
        assert!(!cfg.automation.auto_max_on_gaming);
        assert!(cfg.automation.auto_low_on_battery);
        let low = cfg.profile(ChordId::Low);
        assert!(low.cpu_boost);
        assert_eq!(low.cpu_epp, CpuEpp::Power, "missing fields come from the same chord");
        assert_eq!(cfg.profiles.len(), 4);
        assert!(cfg.storage_warnings().is_empty());
        cfg.persist(&path);
        assert_eq!(dir.names(), ["config.toml"], "nothing was lost, so no backup is needed");
    }

    #[test]
    fn newer_file_keeps_known_values_and_backs_up_the_rest() {
        let dir = TempDir::new("new");
        let path = dir.config(
            "active_chord = \"low\"\ntheme = \"theme-from-2030\"\nfuture = 1\n\
             [profiles.turbo]\nid = \"turbo\"\n[keyboard]\nbrightness = 10\n",
        );
        let mut cfg = PowerChordConfig::load_from_path(&path).unwrap();
        assert_eq!(cfg.active_chord, ChordId::Low);
        assert_eq!(cfg.keyboard.brightness, 10);
        assert_eq!(cfg.theme, ThemeId::default());
        assert!(cfg.storage_warnings()[0].contains("theme"));
        assert!(cfg.storage_warnings()[0].contains("profiles.turbo.id"));
        assert!(cfg.storage_notes()[0].contains("future"));
        cfg.persist(&path);
        assert!(fs::read_to_string(dir.0.join("config.toml.bak-1")).unwrap().contains("2030"));
    }

    #[test]
    fn unknown_data_at_any_depth_is_backed_up() {
        for (content, expected) in [
            (
                "[profiles.max.cpu_fan_curve]\npoints = [{ temp_c = 40, speed_pct = 30 }, \
                 { temp_c = 90, speed_pct = 100, ramp = \"slow\" }]\n",
                "profiles.max.cpu_fan_curve.points[1].ramp",
            ),
            ("[future_section]\n", "future_section"),
            ("[keyboard]\neffect_speed = 3\n", "keyboard.effect_speed"),
        ] {
            let dir = TempDir::new("nested");
            let path = dir.config(content);
            let mut cfg = PowerChordConfig::load_from_path(&path).unwrap();
            assert!(cfg.storage_warnings().is_empty());
            assert!(cfg.storage_notes().iter().any(|note| note.contains(expected)), "{expected}");
            cfg.persist(&path);
            let backup = fs::read_to_string(dir.0.join("config.toml.bak-1")).unwrap();
            assert_eq!(backup, content);
        }
    }

    #[test]
    fn unsafe_values_fall_back_per_field() {
        let dir = TempDir::new("unsafe");
        let path = dir.config(
            "[keyboard]\nzones = [\"#112233\", \"red\", \"445566\", \"#12\"]\nbrightness = 200\n\
             [profiles.max.cpu_fan_curve]\npoints = []\n\
             [profiles.max.gpu_fan_curve]\n\
             points = [{ temp_c = 40, speed_pct = 90 }, { temp_c = 90, speed_pct = 5 }]\n",
        );
        let cfg = PowerChordConfig::load_from_path(&path).unwrap();
        let max = cfg.profile(ChordId::Max);
        assert_eq!(max.cpu_fan_curve, FanCurve::default_cpu());
        assert_eq!(max.gpu_fan_curve, FanCurve::default_gpu());
        let default = KeyboardConfig::default();
        assert_eq!(cfg.keyboard.zones[0], "#112233");
        assert_eq!(cfg.keyboard.zones[1], default.zones[1]);
        assert_eq!(cfg.keyboard.zones[2], "445566");
        assert_eq!(cfg.keyboard.brightness, default.brightness);
        assert_eq!(cfg.storage_warnings().len(), 1);
    }

    #[test]
    fn save_keeps_mode_and_symlink_and_leaves_no_temp_file() {
        let dir = TempDir::new("symlink");
        let real_dir = dir.0.join("dotfiles");
        fs::create_dir(&real_dir).unwrap();
        let real = real_dir.join("powerchord.toml");
        fs::write(&real, "").unwrap();
        fs::set_permissions(&real, fs::Permissions::from_mode(0o600)).unwrap();
        let link = dir.0.join("config.toml");
        symlink("dotfiles/powerchord.toml", &link).unwrap();

        let mut cfg = PowerChordConfig::load_from_path(&link).unwrap();
        cfg.active_chord = ChordId::Max;
        cfg.persist(&link);

        assert!(cfg.storage_warnings().is_empty(), "{:?}", cfg.storage_warnings());
        assert!(fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        assert_eq!(fs::metadata(&real).unwrap().mode() & 0o777, 0o600);
        assert_eq!(PowerChordConfig::load_from_path(&real).unwrap().active_chord, ChordId::Max);
        assert_eq!(fs::read_dir(&real_dir).unwrap().count(), 1);
    }

    /// The tests stand in for root: files they create belong to the required owner.
    fn root() -> Option<u32> {
        Some(effective_uid())
    }

    fn set_mode(path: &Path, mode: u32) {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    const MAX_CHORD: &str = "active_chord = \"max\"\n";

    #[test]
    fn root_neither_uses_nor_replaces_a_file_others_control() {
        let someone_else = Some(effective_uid() + 1);
        let at_limit = format!("{MAX_CHORD}#{}", "x".repeat((1 << 20) - MAX_CHORD.len() - 1));
        let too_large = format!("{at_limit}x");
        for (content, mode, owner, reason) in [
            (MAX_CHORD, 0o644, root(), None),
            (MAX_CHORD, 0o400, root(), None),
            (&at_limit, 0o644, root(), None),
            (MAX_CHORD, 0o644, someone_else, Some("sahibi")),
            (MAX_CHORD, 0o664, root(), Some("yazabiliyor")),
            (MAX_CHORD, 0o646, root(), Some("yazabiliyor")),
            (&too_large, 0o644, root(), Some("1 MiB")),
            // An ordinary user's daemon does not care.
            (MAX_CHORD, 0o666, None, None),
            (&too_large, 0o644, None, None),
        ] {
            let dir = TempDir::new("trust");
            let path = dir.config(content);
            set_mode(&path, mode);
            let mut cfg = PowerChordConfig::load_owned_by(&path, owner);
            let Some(reason) = reason else {
                assert_eq!(cfg.active_chord, ChordId::Max, "{mode:o}");
                assert!(cfg.storage_warnings().is_empty());
                continue;
            };
            assert_eq!(cfg.active_chord, PowerChordConfig::default().active_chord);
            assert!(cfg.storage_warnings()[0].contains(reason), "{:?}", cfg.storage_warnings());
            cfg.active_chord = ChordId::Low;
            for _ in 0..2 {
                cfg.persist_owned_by(&path, owner);
                assert_eq!(cfg.storage_warnings().len(), 2, "says that nothing is saved");
            }
            // Repairing the file does not make the daemon overwrite what it never read.
            set_mode(&path, 0o600);
            cfg.persist_owned_by(&path, root());
            assert_eq!(fs::read_to_string(&path).unwrap(), content);
            assert_eq!(dir.names(), ["config.toml"]);
        }
    }

    #[test]
    fn root_is_not_blocked_by_special_files() {
        let dir = TempDir::new("fifo");
        let path = dir.0.join("config.toml");
        let name = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        for special in [&path, &dir.0] {
            let mut cfg = PowerChordConfig::load_owned_by(special, root());
            assert!(cfg.storage_warnings()[0].contains("normal bir dosya"));
            cfg.persist_owned_by(special, root());
            assert!(cfg.storage_warnings()[1].contains("kaydedilemedi"));
        }
        assert_eq!(dir.names(), ["config.toml"]);
    }

    #[test]
    fn root_follows_links_only_to_trusted_places() {
        let dir = TempDir::new("links");
        let home = dir.0.join("home");
        fs::create_dir(&home).unwrap();
        let real = home.join("powerchord.toml");
        fs::write(&real, MAX_CHORD).unwrap();
        let link = dir.0.join("config.toml");
        symlink("home/powerchord.toml", &link).unwrap();
        let mut cfg = PowerChordConfig::load_owned_by(&link, root());
        assert_eq!(cfg.active_chord, ChordId::Max);
        cfg.active_chord = ChordId::Low;
        let saved = |cfg: &mut PowerChordConfig| {
            let before = fs::read_to_string(&real).unwrap();
            cfg.persist_owned_by(&link, root());
            assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
            let unchanged = fs::read_to_string(&real).unwrap() == before;
            assert_eq!(unchanged, !cfg.storage_warnings().is_empty());
            assert_eq!(fs::read_dir(&home).unwrap().count(), 1);
            !unchanged
        };
        // Whoever can write to the directory can exchange the file at any time.
        set_mode(&home, 0o777);
        assert!(!saved(&mut cfg));
        set_mode(&home, 0o1777);
        assert!(saved(&mut cfg));
        // The file was fine when it was loaded.
        cfg.active_chord = ChordId::Max;
        set_mode(&real, 0o666);
        assert!(!saved(&mut cfg));
        set_mode(&real, 0o644);
        assert!(saved(&mut cfg));

        fs::remove_file(&link).unwrap();
        symlink("home/missing/config.toml", &link).unwrap();
        let mut cfg = PowerChordConfig::load_owned_by(&link, root());
        cfg.persist_owned_by(&link, root());
        assert_eq!(cfg.storage_warnings().len(), 2);
        assert!(!home.join("missing").exists());
    }

    #[test]
    fn a_file_that_was_never_read_is_not_overwritten() {
        for owner in [None, root()] {
            let dir = TempDir::new("unseen");
            let path = dir.0.join("config.toml");
            let refuses = |cfg: &mut PowerChordConfig, path: &Path| {
                cfg.persist_owned_by(path, owner);
                assert_eq!(fs::read_to_string(path).unwrap(), MAX_CHORD);
                let warnings = cfg.storage_warnings();
                let last = warnings.last().unwrap();
                last.contains("kaydedilemedi") && last.contains("yeniden başlatın")
            };

            // Created by someone else after the start.
            let mut late = PowerChordConfig::load_owned_by(&path, owner);
            assert!(late.storage_warnings().is_empty());
            fs::write(&path, MAX_CHORD).unwrap();
            assert!(refuses(&mut late, &path));
            // The target of a link, for example on a disk that is mounted later.
            let link = dir.0.join("link.toml");
            symlink("disk/config.toml", &link).unwrap();
            let mut linked = PowerChordConfig::load_owned_by(&link, owner);
            assert!(linked.storage_warnings()[0].contains("okunamadı"));
            fs::create_dir(dir.0.join("disk")).unwrap();
            linked.persist_owned_by(&link, owner);
            assert!(!dir.0.join("disk/config.toml").exists(), "would be hidden by the mount");
            fs::write(dir.0.join("disk/config.toml"), MAX_CHORD).unwrap();
            assert!(refuses(&mut linked, &link));
            // An error other than a missing file.
            fs::remove_file(&link).unwrap();
            symlink("link.toml", &link).unwrap();
            let mut broken = PowerChordConfig::load_owned_by(&link, owner);
            assert!(broken.storage_warnings()[0].contains("okunamadı"));
            fs::remove_file(&link).unwrap();
            fs::write(&link, MAX_CHORD).unwrap();
            assert!(refuses(&mut broken, &link));
            assert_eq!(dir.names(), ["config.toml", "disk", "link.toml"], "no backup or leftovers");

            // Without a file the first save creates it and later ones replace it.
            fs::remove_file(&path).unwrap();
            for chord in [ChordId::Low, ChordId::Max] {
                late.active_chord = chord;
                late.persist_owned_by(&path, owner);
                assert!(late.storage_warnings().is_empty());
                assert_eq!(PowerChordConfig::load_owned_by(&path, owner).active_chord, chord);
            }
            assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o644);
        }
    }

    #[test]
    fn a_first_save_never_replaces_a_file_that_appears_meanwhile() {
        let dir = TempDir::new("race");
        let path = dir.0.join("config.toml");
        let target = Target::open(&path, None).unwrap();
        fs::write(&path, MAX_CHORD).unwrap();
        assert!(target.replace(b"new", keep_owner).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), MAX_CHORD);
        assert_eq!(dir.names(), ["config.toml"]);
    }

    #[test]
    fn root_never_saves_a_file_it_could_not_load_again() {
        let dir = TempDir::new("growing");
        // Just within the limit, but written one entry per line. The unknown field asks for a backup.
        let names = "\"\",".repeat((1 << 20) / 3 - 40);
        let content = format!("future = 1\n[display]\nexternal_connectors = [{names}]\n");
        let path = dir.config(&content);
        set_mode(&path, 0o644);
        let mut cfg = PowerChordConfig::load_owned_by(&path, root());
        assert!(cfg.storage_warnings().is_empty());
        cfg.persist_owned_by(&path, root());
        assert!(cfg.storage_warnings()[0].contains("1 MiB"), "{:?}", cfg.storage_warnings());
        assert_eq!(dir.names(), ["config.toml"], "no backup");
        assert!(fs::read_to_string(&path).unwrap() == content);
    }

    #[test]
    fn a_save_that_would_change_the_owner_is_aborted() {
        let dir = TempDir::new("owner");
        let path = dir.config(MAX_CHORD);
        let target = Target::open(&path, None).unwrap();
        let denied = |_: &File, _: &Metadata| Err(io::Error::from_raw_os_error(libc::EPERM));
        let err = target.replace(b"new", denied).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(fs::read_to_string(&path).unwrap(), MAX_CHORD);
        assert_eq!(dir.names(), ["config.toml"]);

        // Another owner needs root, so an ordinary user gets the error of the real call.
        if effective_uid() != 0 {
            let file = File::open(&path).unwrap();
            let err = keep_owner(&file, &fs::metadata("/proc").unwrap()).unwrap_err();
            assert!(err.to_string().contains("korunamadı"), "{err}");
        }
        target.replace(b"new", keep_owner).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "new");
    }

    #[test]
    fn a_save_stays_in_the_directory_it_started_in() {
        let dir = TempDir::new("moved");
        let place = dir.0.join("place");
        fs::create_dir(&place).unwrap();
        fs::write(place.join("config.toml"), "old").unwrap();
        let target = Target::open(&place.join("config.toml"), root()).unwrap();
        fs::rename(&place, dir.0.join("moved")).unwrap();
        fs::create_dir(&place).unwrap();
        fs::write(place.join("config.toml"), "planted").unwrap();
        assert_eq!(target.back_up().unwrap().unwrap(), "config.toml.bak-1");
        target.replace(b"new", keep_owner).unwrap();
        let read = |name: &str| fs::read_to_string(dir.0.join(name)).unwrap();
        assert_eq!(read("moved/config.toml"), "new");
        assert_eq!(read("moved/config.toml.bak-1"), "old");
        assert_eq!(read("place/config.toml"), "planted");
        assert_eq!(fs::read_dir(&place).unwrap().count(), 1);
    }

    #[test]
    fn symlink_loops_and_directories_are_errors() {
        let dir = TempDir::new("loop");
        let link = dir.0.join("config.toml");
        symlink("config.toml", &link).unwrap();
        assert!(PowerChordConfig::default().save_to_path(&link).is_err());
        assert!(PowerChordConfig::default().save_to_path(&dir.0).is_err());
    }

    #[test]
    fn save_failure_is_visible_and_clears_after_recovery() {
        let dir = TempDir::new("denied");
        let blocker = dir.0.join("sub");
        fs::write(&blocker, "a file where the directory should be").unwrap();
        let mut backend = MockNitro16Backend::new(Some(blocker.join("config.toml")));
        backend.set_chord(ChordId::Low).unwrap();
        let failed = |b: &MockNitro16Backend| {
            b.snapshot().telemetry.warnings.iter().any(|w| w.contains("kaydedilemedi"))
        };
        assert!(failed(&backend));

        fs::remove_file(&blocker).unwrap();
        backend.set_chord(ChordId::Max).unwrap();
        assert!(!failed(&backend));
    }

    #[test]
    fn refuses_to_save_when_the_original_cannot_be_preserved() {
        let dir = TempDir::new("nobackup");
        let path = dir.config("[[[");
        for index in 1..=MAX_BACKUPS {
            fs::write(dir.0.join(format!("config.toml.bak-{index}")), "").unwrap();
        }
        let mut cfg = PowerChordConfig::load_from_path(&path).unwrap();
        cfg.persist(&path);
        assert_eq!(fs::read_to_string(&path).unwrap(), "[[[");
        assert_eq!(cfg.storage_warnings().len(), 2);
    }
}
