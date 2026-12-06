//! Cached update checks for GitHub-linked plugins. The cache is one JSON file in the binding's
//! folder. It is not sealed: it only remembers when a link was last checked and what it offered.
//! Each entry is bound to the canonical source it was checked against. An entry for another source
//! is never used, and it is dropped on load.
use peppy_plugin_package::iso_utc;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use super::links;

/// The cache's file name in a binding folder. A plugin id starts with a letter or digit, so no
/// installed plugin's folder can have this name.
pub(crate) const FILE_NAME: &str = ".update-checks.json";
/// A link plugin is checked while unlocked, and a check is due again this long after the last one.
pub(crate) const CHECK_INTERVAL_MS: u64 = 6 * 60 * 60 * 1000;
/// The largest cache file read. A real cache holds a line per linked plugin.
const FILE_LIMIT: u64 = 1024 * 1024;
const FORMAT: u32 = 1;

/// A newer release that a link plugin's check found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Available {
    pub(crate) version: String,
    pub(crate) tag: String,
}

/// One link plugin's last check, against the canonical source it used.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Check {
    pub(crate) source: String,
    pub(crate) last_checked_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) available: Option<Available>,
}

#[derive(Serialize)]
struct Document<'a> {
    version: u32,
    plugins: &'a BTreeMap<String, Check>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    version: u32,
    plugins: BTreeMap<String, serde_json::Value>,
}

/// The update cache of one binding.
#[derive(Debug, Clone, Default)]
pub(crate) struct UpdateState {
    path: PathBuf,
    checks: BTreeMap<String, Check>,
}

impl UpdateState {
    /// Loads the cache at `path`. An entry survives only if its plugin is installed and its source is
    /// still that plugin's sealed link (`installed` maps each id to its canonical source). An
    /// unreadable or unknown file starts empty.
    pub(crate) fn load(path: PathBuf, installed: &BTreeMap<String, String>) -> Self {
        let checks = read_stored(&path)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|(id, value)| {
                let check: Check = serde_json::from_value(value).ok()?;
                let source = installed.get(&id)?;
                (valid_check(&check) && check.source == *source).then_some((id, check))
            })
            .collect();
        Self { path, checks }
    }

    /// The last check of `plugin_id`, only when it was made against `source`.
    pub(crate) fn check_for(&self, plugin_id: &str, source: &str) -> Option<&Check> {
        self.checks
            .get(plugin_id)
            .filter(|check| check.source == source)
    }

    pub(crate) fn record(
        &mut self,
        plugin_id: &str,
        source: &str,
        last_checked_at: String,
        available: Option<Available>,
    ) {
        self.checks.insert(
            plugin_id.to_owned(),
            Check {
                source: source.to_owned(),
                last_checked_at,
                available,
            },
        );
    }

    /// Drops the offer and keeps the last check. Returns whether there was an offer.
    pub(crate) fn clear_available(&mut self, plugin_id: &str) -> bool {
        self.checks
            .get_mut(plugin_id)
            .and_then(|check| check.available.take())
            .is_some()
    }

    pub(crate) fn forget(&mut self, plugin_id: &str) {
        self.checks.remove(plugin_id);
    }

    /// Replaces the file atomically: the new content is written and synced under a temporary name,
    /// then renamed over the old file.
    pub(crate) fn save(&self) -> io::Result<()> {
        let dir = self
            .path
            .parent()
            .ok_or_else(|| io::Error::other("the update cache has no folder"))?;
        fs::create_dir_all(dir)?;
        let bytes = serde_json::to_vec(&Document {
            version: FORMAT,
            plugins: &self.checks,
        })
        .map_err(io::Error::other)?;
        let temp = dir.join(format!(".update-checks-{}.tmp", uuid::Uuid::new_v4()));
        let written = write_synced(&temp, &bytes).and_then(|()| fs::rename(&temp, &self.path));
        if written.is_err() {
            let _ = fs::remove_file(&temp);
        }
        written?;
        if let Ok(folder) = File::open(dir) {
            let _ = folder.sync_all();
        }
        Ok(())
    }
}

/// Whether a link plugin last checked at `last_checked_ms` is due at `now_ms`. A plugin never
/// checked is due, and so is one whose last check lies in the future, after a clock change.
pub(crate) fn is_due(last_checked_ms: Option<u64>, now_ms: u64) -> bool {
    match last_checked_ms {
        None => true,
        Some(last) => now_ms < last || now_ms - last >= CHECK_INTERVAL_MS,
    }
}

/// Whether `candidate` is a newer SemVer than `installed`. Prereleases count: a stable `2.0.0`
/// is newer than an installed `2.0.0-beta.1`. Unparseable input is never newer.
pub(crate) fn is_newer(candidate: &str, installed: &str) -> bool {
    match (
        semver::Version::parse(candidate),
        semver::Version::parse(installed),
    ) {
        (Ok(candidate), Ok(installed)) => candidate > installed,
        _ => false,
    }
}

/// Milliseconds since the epoch for a timestamp in the form `iso_utc` writes. Any other text,
/// including an impossible date, is `None`.
pub(crate) fn parse_timestamp(value: &str) -> Option<u64> {
    let field = |start: usize, len: usize| -> Option<i64> {
        let part = value.get(start..start + len)?;
        if part.bytes().all(|byte| byte.is_ascii_digit()) {
            part.parse().ok()
        } else {
            None
        }
    };
    let days = days_from_civil(field(0, 4)?, field(5, 2)?, field(8, 2)?);
    let seconds = days * 86_400 + field(11, 2)? * 3_600 + field(14, 2)? * 60 + field(17, 2)?;
    let millis = u64::try_from(seconds * 1000 + field(20, 3)?).ok()?;
    // Only the canonical text is accepted: it must write back exactly.
    (iso_utc(millis) == value).then_some(millis)
}

/// Days since 1970-01-01 for a civil date (Howard Hinnant's `days_from_civil`).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month_from_march = (month + 9) % 12;
    let day_of_year = (153 * month_from_march + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn read_stored(path: &Path) -> Option<BTreeMap<String, serde_json::Value>> {
    let file = File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take(FILE_LIMIT + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > FILE_LIMIT {
        return None;
    }
    let stored: Stored = serde_json::from_slice(&bytes).ok()?;
    (stored.version == FORMAT).then_some(stored.plugins)
}

fn valid_check(check: &Check) -> bool {
    valid_source(&check.source)
        && parse_timestamp(&check.last_checked_at).is_some()
        && check.available.as_ref().is_none_or(valid_available)
}

/// A canonical `https://github.com/<owner>/<repo>#<package>` link.
fn valid_source(source: &str) -> bool {
    links::parse(source).is_ok_and(|link| link.canonical() == source)
}

/// A strict `X.Y.Z` version whose tag is `<package>-v<version>`.
fn valid_available(available: &Available) -> bool {
    links::triplet(&available.version).is_some()
        && available
            .tag
            .strip_suffix(&format!("-v{}", available.version))
            .is_some_and(valid_package)
}

/// A link's package name: `[a-z][a-z0-9-]{0,63}`.
fn valid_package(package: &str) -> bool {
    let mut chars = package.chars();
    package.len() <= 64
        && matches!(chars.next(), Some('a'..='z'))
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn write_synced(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = create_private(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

fn create_private(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    const RACE: &str = "com.example.race";
    const SOURCE: &str = "https://github.com/o/r#race";
    const OTHER: &str = "https://github.com/p/r#race";

    fn installed(entries: &[(&str, &str)]) -> BTreeMap<String, String> {
        entries
            .iter()
            .map(|(id, source)| ((*id).to_owned(), (*source).to_owned()))
            .collect()
    }

    fn offer(version: &str) -> Option<Available> {
        Some(Available {
            version: version.to_owned(),
            tag: format!("race-v{version}"),
        })
    }

    #[test]
    fn load_keeps_only_valid_entries_of_installed_plugins_at_their_source() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        let stamp = iso_utc(1_765_000_000_000);
        let file = serde_json::json!({
            "version": 1,
            "plugins": {
                RACE: { "source": SOURCE, "lastCheckedAt": stamp, "available": { "version": "1.0.1", "tag": "race-v1.0.1" } },
                "com.example.elsewhere": { "source": OTHER, "lastCheckedAt": stamp },
                "com.example.version": { "source": SOURCE, "lastCheckedAt": stamp, "available": { "version": "1.0", "tag": "race-v1.0" } },
                "com.example.tag": { "source": SOURCE, "lastCheckedAt": stamp, "available": { "version": "1.0.1", "tag": "other" } },
                "com.example.time": { "source": SOURCE, "lastCheckedAt": "yesterday" },
                "com.example.extra": { "source": SOURCE, "lastCheckedAt": stamp, "unknown": true },
                "com.example.bare": { "source": "https://github.com/o/r", "lastCheckedAt": stamp },
                "com.example.removed": { "source": SOURCE, "lastCheckedAt": stamp }
            }
        });
        fs::write(&path, file.to_string()).unwrap();
        let state = UpdateState::load(
            path,
            &installed(&[
                (RACE, SOURCE),
                ("com.example.version", SOURCE),
                ("com.example.tag", SOURCE),
                ("com.example.time", SOURCE),
                ("com.example.extra", SOURCE),
                ("com.example.bare", "https://github.com/o/r"),
            ]),
        );
        assert_eq!(
            state.check_for(RACE, SOURCE).unwrap().available,
            offer("1.0.1"),
            "the valid entry is kept"
        );
        for dropped in [
            "com.example.elsewhere",
            "com.example.version",
            "com.example.tag",
            "com.example.time",
            "com.example.extra",
            "com.example.bare",
            "com.example.removed",
        ] {
            assert!(
                state.check_for(dropped, SOURCE).is_none(),
                "{dropped} must be dropped"
            );
        }
    }

    #[test]
    fn a_check_is_never_read_for_another_source() {
        let dir = tempfile::tempdir().unwrap();
        let mut state =
            UpdateState::load(dir.path().join(FILE_NAME), &installed(&[(RACE, SOURCE)]));
        state.record(RACE, SOURCE, iso_utc(1_765_000_000_000), offer("1.0.1"));
        assert!(state.check_for(RACE, SOURCE).is_some());
        assert!(state.check_for(RACE, OTHER).is_none());
    }

    #[test]
    fn a_damaged_or_unknown_file_starts_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        let known = installed(&[(RACE, SOURCE)]);
        fs::write(&path, "{not json").unwrap();
        assert!(UpdateState::load(path.clone(), &known)
            .check_for(RACE, SOURCE)
            .is_none());
        fs::write(&path, r#"{"version":9,"plugins":{}}"#).unwrap();
        assert!(UpdateState::load(path, &known)
            .check_for(RACE, SOURCE)
            .is_none());
    }

    #[test]
    fn timestamps_round_trip_only_in_the_form_iso_utc_writes() {
        for millis in [0, 1_765_000_000_123, 951_782_400_000] {
            assert_eq!(parse_timestamp(&iso_utc(millis)), Some(millis));
        }
        for bad in [
            "2026-02-30T00:00:00.000Z",
            "2026-12-05T19:36:00Z",
            "2026-12-05 19:36:00.000Z",
            "+026-12-05T19:36:00.000Z",
        ] {
            assert_eq!(parse_timestamp(bad), None, "{bad} must be refused");
        }
    }

    #[test]
    fn save_replaces_the_file_and_leaves_no_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        let known = installed(&[(RACE, SOURCE)]);
        let mut state = UpdateState::load(path.clone(), &known);
        state.record(RACE, SOURCE, iso_utc(1_765_000_000_000), None);
        state.save().unwrap();
        state.record(RACE, SOURCE, iso_utc(1_765_000_060_000), offer("1.0.1"));
        state.save().unwrap();

        let reloaded = UpdateState::load(path, &known);
        assert_eq!(
            reloaded.check_for(RACE, SOURCE),
            state.check_for(RACE, SOURCE)
        );
        let names: Vec<OsString> = fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, vec![OsString::from(FILE_NAME)]);
    }

    #[test]
    fn a_check_is_due_six_hours_after_the_last_one() {
        let last = parse_timestamp(&iso_utc(1_765_000_000_000)).unwrap();
        let hour = 60 * 60 * 1000;
        assert!(is_due(None, last));
        assert!(!is_due(Some(last), last + 6 * hour - 1));
        assert!(is_due(Some(last), last + 6 * hour));
        assert!(
            is_due(Some(last), last - hour),
            "a clock that moved back is due"
        );
    }

    #[test]
    fn semver_order_counts_prereleases_below_their_release() {
        assert!(is_newer("2.0.0", "2.0.0-beta.1"));
        assert!(!is_newer("2.0.0-beta.1", "2.0.0"));
        assert!(is_newer("2.0.0-beta.2", "2.0.0-beta.1"));
        assert!(is_newer("1.0.1", "1.0.0"));
        assert!(!is_newer("1.0.0", "1.0.0"));
        assert!(!is_newer("garbage", "1.0.0"));
    }

    #[test]
    fn forgetting_and_clearing_remove_only_their_plugin_data() {
        let dir = tempfile::tempdir().unwrap();
        let mut state =
            UpdateState::load(dir.path().join(FILE_NAME), &installed(&[(RACE, SOURCE)]));
        state.record(RACE, SOURCE, iso_utc(1_765_000_000_000), offer("1.0.1"));
        assert!(state.clear_available(RACE));
        assert!(!state.clear_available(RACE));
        assert!(
            state.check_for(RACE, SOURCE).is_some(),
            "the last check is kept"
        );
        state.forget(RACE);
        assert!(state.check_for(RACE, SOURCE).is_none());
    }
}
