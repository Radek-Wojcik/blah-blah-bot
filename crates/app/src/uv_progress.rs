//! Progress model for `uv sync` in the first-run wizard.
//!
//! `uv` hides its progress bars when it does not run on a terminal, so its output cannot drive a
//! progress bar. This module combines three signals that do not depend on that output:
//!
//! 1. a plan taken up front from `uv sync --frozen --dry-run` (what will be downloaded/installed),
//! 2. filesystem counters sampled once per second (finished downloads in the uv cache, installed
//!    packages in the environment),
//! 3. the few output lines `uv` does print, used only as hints.
//!
//! Without a plan no percentage is invented: the stage is still named, the bar stays indeterminate.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::Serialize;

use crate::setup::strip_ansi;

const MIB: u64 = 1_048_576;
const GIB: u64 = 1_073_741_824;

/// Percent ranges (inclusive lower bound, exclusive upper bound) of each stage.
const PYTHON_PERCENT: f64 = 1.0;
const DOWNLOAD_START: f64 = 2.0;
const DOWNLOAD_END: f64 = 70.0;
const INSTALL_END: f64 = 97.0;
const VERIFY_PERCENT: f64 = 98.0;
/// Highest percent reported before the terminal `Done` event.
const MAX_RUNNING_PERCENT: u8 = 99;
/// Weight of a wheel whose size `uv` did not print, in the byte-weighted download fraction.
const DEFAULT_WHEEL_BYTES: u64 = MIB;

/// A package `uv` is going to install.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedPkg {
    pub name: String,
    /// Empty for direct-URL requirements (`name @ url`).
    pub version: String,
    /// Listed with `~`: the same version is installed again.
    pub reinstall: bool,
}

/// What `uv sync --dry-run` says it would do.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UvPlan {
    /// Packages that must be downloaded (not in the cache yet).
    pub download: usize,
    /// Packages listed as ` + name==version` (or reinstalled with `~`).
    pub install: Vec<PlannedPkg>,
    /// Number of packages to install (at least `install.len()`).
    pub install_count: usize,
    pub uninstall: usize,
    pub no_changes: bool,
}

fn leading_package_count(rest: &str) -> Option<usize> {
    let mut parts = rest.split_whitespace();
    let n: usize = parts.next()?.parse().ok()?;
    parts.next()?.starts_with("package").then_some(n)
}

fn parse_planned_pkg(rest: &str) -> Option<PlannedPkg> {
    let rest = rest.trim();
    if let Some((name, version)) = rest.split_once("==") {
        let name = name.trim();
        let version = version.split_whitespace().next().unwrap_or("");
        if !name.is_empty() && !name.contains(char::is_whitespace) && !version.is_empty() {
            return Some(PlannedPkg {
                name: name.to_string(),
                version: version.to_string(),
                reinstall: false,
            });
        }
        return None;
    }
    // Direct URL requirements are printed as `name @ url`.
    let (name, _) = rest.split_once(" @ ")?;
    let name = name.trim();
    (!name.is_empty() && !name.contains(char::is_whitespace)).then(|| PlannedPkg {
        name: name.to_string(),
        version: String::new(),
        reinstall: false,
    })
}

/// Parses the output of `uv sync --frozen --dry-run`. Returns `None` when nothing in it was
/// recognised (failure output, unknown format); the caller then runs without a plan.
pub fn parse_uv_dry_run(output: &str) -> Option<UvPlan> {
    let mut plan = UvPlan::default();
    let mut recognised = false;
    let mut announced_install = 0usize;
    let mut announced_uninstall = 0usize;
    let mut uninstall_lines = 0usize;
    for raw in output.split(['\n', '\r']) {
        let clean = strip_ansi(raw);
        let line = clean.trim();
        if let Some(rest) = line.strip_prefix("Would download ") {
            if let Some(n) = leading_package_count(rest) {
                plan.download = n;
                recognised = true;
            }
        } else if let Some(rest) = line.strip_prefix("Would install ") {
            if let Some(n) = leading_package_count(rest) {
                announced_install = n;
                recognised = true;
            }
        } else if let Some(rest) = line.strip_prefix("Would uninstall ") {
            if let Some(n) = leading_package_count(rest) {
                announced_uninstall = n;
                recognised = true;
            }
        } else if line == "Would make no changes" {
            plan.no_changes = true;
            recognised = true;
        } else if let Some(rest) = line.strip_prefix("+ ") {
            if let Some(pkg) = parse_planned_pkg(rest) {
                plan.install.push(pkg);
                recognised = true;
            }
        } else if let Some(rest) = line.strip_prefix("~ ") {
            if let Some(mut pkg) = parse_planned_pkg(rest) {
                pkg.reinstall = true;
                plan.install.push(pkg);
                uninstall_lines += 1;
                recognised = true;
            }
        } else if let Some(rest) = line.strip_prefix("- ") {
            if parse_planned_pkg(rest).is_some() {
                uninstall_lines += 1;
                recognised = true;
            }
        }
    }
    if !recognised {
        return None;
    }
    plan.install_count = announced_install.max(plan.install.len());
    plan.uninstall = announced_uninstall.max(uninstall_lines);
    Some(plan)
}

/// Normalises a distribution name (PEP 503): lowercase, runs of `-`, `_`, `.` become one `_`.
pub fn normalize_dist_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut prev_sep = false;
    for c in name.trim().chars() {
        if matches!(c, '-' | '_' | '.') {
            if !prev_sep {
                out.push('_');
            }
            prev_sep = true;
        } else {
            out.extend(c.to_lowercase());
            prev_sep = false;
        }
    }
    out
}

fn dist_key(name: &str, version: &str) -> String {
    format!("{}=={}", normalize_dist_name(name), version.to_lowercase())
}

fn planned_key(pkg: &PlannedPkg) -> String {
    dist_key(&pkg.name, &pkg.version)
}

/// Directory holding the installed packages of a virtual environment, if it exists yet.
pub fn site_packages_dir(env: &Path) -> Option<PathBuf> {
    let windows_layout = env.join("Lib").join("site-packages");
    if windows_layout.is_dir() {
        return Some(windows_layout);
    }
    let lib = env.join("lib");
    let mut found: Vec<PathBuf> = std::fs::read_dir(&lib)
        .ok()?
        .flatten()
        .map(|e| e.path().join("site-packages"))
        .filter(|p| p.is_dir())
        .collect();
    found.sort();
    found.into_iter().next()
}

/// Scans `<env>/site-packages` for `*.dist-info` directories. Returns `normalised_name==version`
/// keys with the directory's modification time, or `None` when the directory cannot be read
/// completely right now (missing, or an entry failed, for example because a scanner holds it).
pub fn try_scan_dist_infos(env: &Path) -> Option<HashMap<String, SystemTime>> {
    let dir = site_packages_dir(env)?;
    let mut out = HashMap::new();
    for entry in std::fs::read_dir(dir).ok()? {
        let entry = entry.ok()?;
        let file_name = entry.file_name();
        let name = file_name.to_string_lossy();
        let Some(stem) = name.strip_suffix(".dist-info") else {
            continue;
        };
        let Ok(meta) = entry.metadata() else {
            return None;
        };
        if !meta.is_dir() {
            continue;
        }
        if let Some((dist, version)) = stem.split_once('-') {
            out.insert(
                dist_key(dist, version),
                meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
            );
        }
    }
    Some(out)
}

/// Installed distributions of `env` as `normalised_name==version` keys (empty when unreadable).
pub fn installed_dist_infos(env: &Path) -> HashSet<String> {
    try_scan_dist_infos(env)
        .map(|m| m.into_keys().collect())
        .unwrap_or_default()
}

/// Number of finished downloads in the uv cache, `None` when the directory cannot be read
/// completely. In-flight extraction directories (dot-prefixed temporary names) are not counted.
pub fn try_count_archive_entries(cache: &Path) -> Option<usize> {
    let mut count = 0;
    for entry in std::fs::read_dir(cache.join("archive-v0")).ok()? {
        let entry = entry.ok()?;
        if !entry.file_name().to_string_lossy().starts_with('.') {
            count += 1;
        }
    }
    Some(count)
}

/// Entries of `<cache>/archive-v0`: one per finished wheel download (0 when missing).
pub fn count_archive_entries(cache: &Path) -> usize {
    try_count_archive_entries(cache).unwrap_or(0)
}

/// One filesystem sample.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UvSample {
    pub downloads_done: usize,
    pub installed_done: usize,
    /// Normalised names of planned packages that are installed (only when a plan exists).
    pub installed_names: Vec<String>,
}

/// Source of filesystem samples; injectable in tests.
pub trait UvSampler {
    /// Called at the start of each `uv sync` attempt; takes the baselines.
    fn begin_attempt(&mut self);
    fn sample(&mut self) -> UvSample;
}

/// Sampler that always reports nothing.
#[cfg(test)]
pub struct NoSampler;

#[cfg(test)]
impl UvSampler for NoSampler {
    fn begin_attempt(&mut self) {}
    fn sample(&mut self) -> UvSample {
        UvSample::default()
    }
}

/// Samples the uv cache and the environment directory, relative to the state when the run began.
/// Baselines are taken once per run (not per attempt): the plan is computed once, so progress made
/// by an earlier attempt must stay counted after a retry.
pub struct FsSampler {
    cache_dir: PathBuf,
    env_dir: PathBuf,
    plan: Option<UvPlan>,
    initialized: bool,
    started_at: SystemTime,
    baseline_archive: usize,
    baseline_dist: HashSet<String>,
    last: UvSample,
}

impl FsSampler {
    pub fn new(cache_dir: &Path, env_dir: &Path, plan: Option<UvPlan>) -> Self {
        Self {
            cache_dir: cache_dir.to_path_buf(),
            env_dir: env_dir.to_path_buf(),
            plan,
            initialized: false,
            started_at: SystemTime::now(),
            baseline_archive: 0,
            baseline_dist: HashSet::new(),
            last: UvSample::default(),
        }
    }

    fn planned_installed(&self, pkg: &PlannedPkg, current: &HashMap<String, SystemTime>) -> bool {
        let name = normalize_dist_name(&pkg.name);
        if pkg.version.is_empty() {
            // Direct URL: the version is unknown, accept any new distribution of that name.
            return current.keys().any(|k| {
                k.split_once("==").is_some_and(|(n, _)| n == name)
                    && !self.baseline_dist.contains(k)
            });
        }
        let key = planned_key(pkg);
        match current.get(&key) {
            None => false,
            Some(modified) if pkg.reinstall => {
                // Same version as before: only a directory written during this run counts.
                *modified + Duration::from_secs(2) >= self.started_at
            }
            Some(_) => !self.baseline_dist.contains(&key),
        }
    }
}

impl UvSampler for FsSampler {
    fn begin_attempt(&mut self) {
        if self.initialized {
            return;
        }
        self.initialized = true;
        self.started_at = SystemTime::now();
        self.baseline_archive = count_archive_entries(&self.cache_dir);
        self.baseline_dist = installed_dist_infos(&self.env_dir);
        self.last = UvSample::default();
    }

    fn sample(&mut self) -> UvSample {
        let mut next = self.last.clone();
        if let Some(count) = try_count_archive_entries(&self.cache_dir) {
            let mut done = count.saturating_sub(self.baseline_archive);
            if let Some(plan) = &self.plan {
                done = done.min(plan.download);
            }
            next.downloads_done = done;
        }
        if let Some(current) = try_scan_dist_infos(&self.env_dir) {
            match &self.plan {
                Some(plan) => {
                    next.installed_names = plan
                        .install
                        .iter()
                        .filter(|p| self.planned_installed(p, &current))
                        .map(|p| normalize_dist_name(&p.name))
                        .collect();
                    next.installed_done = next.installed_names.len();
                }
                None => {
                    next.installed_names.clear();
                    next.installed_done = current
                        .keys()
                        .filter(|k| !self.baseline_dist.contains(*k))
                        .count();
                }
            }
        }
        self.last = next.clone();
        next
    }
}

/// Stage of the environment set-up shown to the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum UvStage {
    Python,
    Planning,
    Downloading,
    Installing,
    Verifying,
    Retrying,
}

/// What the UI gets for one progress tick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UvSnapshot {
    pub stage: UvStage,
    pub percent: Option<u8>,
    pub items_done: Option<u32>,
    pub items_total: Option<u32>,
    pub detail: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone)]
struct LargePkg {
    name: String,
    size: u64,
    done: bool,
}

/// Honest, monotonic progress of one `uv sync` run (all of its attempts).
#[derive(Debug)]
pub struct UvProgressModel {
    plan: Option<UvPlan>,
    downloads_done: usize,
    installed_done: usize,
    installed_names: Vec<String>,
    large: Vec<LargePkg>,
    prepared_seen: bool,
    installed_seen: bool,
    checked_seen: bool,
    exit_ok: bool,
    python_downloading: bool,
    python_hint: bool,
    retry_message: Option<String>,
    floor: u8,
}

fn format_size(bytes: u64) -> String {
    if bytes >= GIB {
        format!("{:.1} GB", bytes as f64 / GIB as f64)
    } else if bytes >= MIB {
        format!("{:.0} MB", bytes as f64 / MIB as f64)
    } else {
        format!("{} KB", (bytes / 1024).max(1))
    }
}

/// Parses sizes such as `12.0MiB`, `2.40GiB`, `300KiB` or `5 MB`.
fn parse_size(raw: &str) -> Option<u64> {
    let text = raw.trim();
    let split = text.find(|c: char| !(c.is_ascii_digit() || c == '.'))?;
    let (num, unit) = text.split_at(split);
    let value: f64 = num.parse().ok()?;
    let mult = match unit.trim() {
        "B" => 1.0,
        "KB" | "kB" => 1_000.0,
        "KiB" => 1_024.0,
        "MB" => 1_000_000.0,
        "MiB" => MIB as f64,
        "GB" => 1_000_000_000.0,
        "GiB" => GIB as f64,
        _ => return None,
    };
    let bytes = value * mult;
    (value >= 0.0 && bytes.is_finite()).then(|| bytes.round() as u64)
}

impl UvProgressModel {
    pub fn new(plan: Option<UvPlan>) -> Self {
        Self {
            plan,
            downloads_done: 0,
            installed_done: 0,
            installed_names: Vec::new(),
            large: Vec::new(),
            prepared_seen: false,
            installed_seen: false,
            checked_seen: false,
            exit_ok: false,
            python_downloading: false,
            python_hint: false,
            retry_message: None,
            floor: 0,
        }
    }

    /// Resets the per-attempt flags. The plan, the cumulative done counts (work of earlier attempts
    /// stays done), the known large wheels and the reported percent are kept, so the bar and the
    /// counters never go back after a retry.
    pub fn begin_attempt(&mut self) {
        self.prepared_seen = false;
        self.installed_seen = false;
        self.checked_seen = false;
        self.exit_ok = false;
        self.python_downloading = false;
        self.python_hint = false;
        self.retry_message = None;
    }

    /// Marks the run as waiting for the next attempt with `message`.
    pub fn on_retry(&mut self, message: &str) {
        self.retry_message = Some(message.to_string());
    }

    /// Feeds one line of `uv` output. Lines are hints only; nothing depends on them.
    pub fn on_line(&mut self, raw: &str) {
        let clean = strip_ansi(raw);
        let line = clean.trim();
        if line.is_empty() {
            return;
        }
        if let Some(rest) = line.strip_prefix("Downloading ") {
            if rest.starts_with("cpython-") {
                self.python_downloading = true;
                return;
            }
            self.python_downloading = false;
            self.python_hint = false;
            let name = rest.split_whitespace().next().unwrap_or("");
            let size = rest
                .split_once('(')
                .and_then(|(_, tail)| tail.split_once(')'))
                .and_then(|(inner, _)| parse_size(inner));
            if let (false, Some(size)) = (name.is_empty(), size) {
                if !self.large.iter().any(|l| l.name.eq_ignore_ascii_case(name)) {
                    self.large.push(LargePkg {
                        name: name.to_string(),
                        size,
                        done: false,
                    });
                }
            }
        } else if let Some(rest) = line.strip_prefix("Downloaded ") {
            self.python_downloading = false;
            self.python_hint = false;
            let name = rest.split_whitespace().next().unwrap_or("");
            if let Some(l) = self
                .large
                .iter_mut()
                .find(|l| l.name.eq_ignore_ascii_case(name))
            {
                l.done = true;
            }
        } else if let Some(rest) = line.strip_prefix("Prepared ") {
            self.python_downloading = false;
            self.python_hint = false;
            if leading_package_count(rest).is_some() {
                self.prepared_seen = true;
            }
        } else if let Some(rest) = line.strip_prefix("Installed ") {
            self.python_downloading = false;
            self.python_hint = false;
            if let Some(n) = leading_package_count(rest) {
                self.prepared_seen = true;
                self.installed_seen = true;
                self.installed_done = self.installed_done.max(n);
            }
        } else if line.starts_with("Checked ") || line.starts_with("Audited ") {
            self.python_downloading = false;
            self.checked_seen = true;
        } else if line.starts_with("Using CPython") || line.starts_with("Creating virtual") {
            self.python_downloading = false;
            self.python_hint = true;
        }
    }

    /// Applies a filesystem sample (counts only).
    pub fn on_sample(&mut self, downloads_done: usize, installed_done: usize) {
        self.python_hint = false;
        self.downloads_done = self.downloads_done.max(downloads_done);
        self.installed_done = self.installed_done.max(installed_done);
    }

    /// Applies a full sample including the names of installed planned packages.
    pub fn apply_sample(&mut self, sample: &UvSample) {
        self.on_sample(sample.downloads_done, sample.installed_done);
        self.installed_names = sample.installed_names.clone();
    }

    /// Called when `uv` exited successfully: the environment is being verified.
    pub fn on_exit_ok(&mut self) {
        self.exit_ok = true;
    }

    fn download_total(&self) -> usize {
        self.plan.as_ref().map_or(0, |p| p.download)
    }

    fn install_total(&self) -> usize {
        self.plan
            .as_ref()
            .map_or(0, |p| p.install_count.max(p.install.len()))
    }

    fn clamped_downloads_done(&self) -> usize {
        match &self.plan {
            Some(p) => self.downloads_done.min(p.download),
            None => self.downloads_done,
        }
    }

    /// Stage the model is in right now.
    pub fn stage(&self) -> UvStage {
        if self.retry_message.is_some() {
            return UvStage::Retrying;
        }
        if self.exit_ok || self.checked_seen {
            return UvStage::Verifying;
        }
        if self.python_downloading || self.python_hint {
            return UvStage::Python;
        }
        match &self.plan {
            Some(plan) => {
                if plan.no_changes || (plan.download == 0 && self.install_total() == 0) {
                    UvStage::Verifying
                } else if plan.download > 0
                    && !self.prepared_seen
                    && self.installed_done == 0
                    && (self.clamped_downloads_done() < plan.download
                        || self.large.iter().any(|l| !l.done))
                {
                    UvStage::Downloading
                } else {
                    UvStage::Installing
                }
            }
            None => {
                if self.prepared_seen || self.installed_seen || self.installed_done > 0 {
                    UvStage::Installing
                } else if self.downloads_done > 0 || !self.large.is_empty() {
                    UvStage::Downloading
                } else {
                    UvStage::Planning
                }
            }
        }
    }

    fn download_fraction(&self) -> f64 {
        if self.prepared_seen {
            return 1.0;
        }
        let total_pkgs = self.download_total();
        if total_pkgs == 0 {
            return 1.0;
        }
        let done_pkgs = self.clamped_downloads_done();
        let small_count = total_pkgs.saturating_sub(self.large.len());
        let large_total: u64 = self
            .large
            .iter()
            .fold(0u64, |acc, l| acc.saturating_add(l.size));
        let total =
            large_total.saturating_add((small_count as u64).saturating_mul(DEFAULT_WHEEL_BYTES));
        if self.large.is_empty() || total == 0 {
            return (done_pkgs as f64 / total_pkgs as f64).min(1.0);
        }
        let large_done = self.large.iter().filter(|l| l.done).count();
        let large_done_bytes: u64 = self
            .large
            .iter()
            .filter(|l| l.done)
            .fold(0u64, |acc, l| acc.saturating_add(l.size));
        let small_done = done_pkgs.saturating_sub(large_done).min(small_count);
        let done = large_done_bytes
            .saturating_add((small_done as u64).saturating_mul(DEFAULT_WHEEL_BYTES));
        (done as f64 / total as f64).min(1.0)
    }

    fn install_fraction(&self) -> f64 {
        let total = self.install_total();
        if total == 0 {
            return 1.0;
        }
        (self.installed_done.min(total) as f64 / total as f64).min(1.0)
    }

    fn raw_percent(&self, stage: UvStage) -> Option<f64> {
        let plan = self.plan.as_ref()?;
        Some(match stage {
            UvStage::Planning => 0.0,
            UvStage::Python => PYTHON_PERCENT,
            UvStage::Downloading => {
                DOWNLOAD_START + (DOWNLOAD_END - DOWNLOAD_START) * self.download_fraction()
            }
            UvStage::Installing => {
                let start = if plan.download > 0 {
                    DOWNLOAD_END
                } else {
                    DOWNLOAD_START
                };
                start + (INSTALL_END - start) * self.install_fraction()
            }
            UvStage::Verifying => VERIFY_PERCENT,
            UvStage::Retrying => 0.0,
        })
    }

    fn downloading_detail(&self) -> Option<String> {
        self.large
            .iter()
            .filter(|l| !l.done)
            .max_by_key(|l| l.size)
            .map(|l| format!("{} {}", l.name, format_size(l.size)))
    }

    fn installing_detail(&self) -> Option<String> {
        let plan = self.plan.as_ref()?;
        if self.installed_names.len() != self.installed_done.min(plan.install.len()) {
            return None;
        }
        let remaining: Vec<&str> = plan
            .install
            .iter()
            .filter(|p| !self.installed_names.contains(&normalize_dist_name(&p.name)))
            .map(|p| p.name.as_str())
            .collect();
        (!remaining.is_empty()
            && remaining.len() <= 3
            && (self.installed_done > 0 || plan.install.len() <= 3))
            .then(|| remaining.join(", "))
    }

    /// Builds the snapshot for the current state and raises the percent floor.
    pub fn snapshot(&mut self) -> UvSnapshot {
        let stage = self.stage();
        let percent = match (stage, self.plan.is_some()) {
            (_, false) => None,
            (UvStage::Retrying, true) => Some(self.floor),
            (_, true) => {
                let raw = self.raw_percent(stage).unwrap_or(0.0).floor() as u8;
                let value = raw.max(self.floor).min(MAX_RUNNING_PERCENT);
                self.floor = value;
                Some(value)
            }
        };
        let (items_done, items_total, detail) = match stage {
            UvStage::Downloading => {
                let total = self.download_total();
                if self.plan.is_some() {
                    (
                        Some(self.clamped_downloads_done() as u32),
                        Some(total as u32),
                        self.downloading_detail(),
                    )
                } else {
                    (
                        (self.downloads_done > 0).then_some(self.downloads_done as u32),
                        None,
                        self.downloading_detail(),
                    )
                }
            }
            UvStage::Installing => {
                if self.plan.is_some() {
                    let total = self.install_total();
                    (
                        (total > 0).then_some(self.installed_done.min(total) as u32),
                        (total > 0).then_some(total as u32),
                        self.installing_detail(),
                    )
                } else {
                    (
                        (self.installed_done > 0).then_some(self.installed_done as u32),
                        None,
                        None,
                    )
                }
            }
            _ => (None, None, None),
        };
        let message = self.message(stage, percent, items_done, items_total, detail.as_deref());
        UvSnapshot {
            stage,
            percent,
            items_done,
            items_total,
            detail,
            message,
        }
    }

    fn message(
        &self,
        stage: UvStage,
        percent: Option<u8>,
        items_done: Option<u32>,
        items_total: Option<u32>,
        detail: Option<&str>,
    ) -> String {
        let base = match stage {
            UvStage::Python => return "Preparing Python".to_string(),
            UvStage::Planning => return "Checking what needs to be installed".to_string(),
            UvStage::Verifying => return "Verifying environment".to_string(),
            UvStage::Retrying => {
                return self
                    .retry_message
                    .clone()
                    .unwrap_or_else(|| "Retrying".to_string())
            }
            UvStage::Downloading => "Downloading packages",
            UvStage::Installing => "Installing packages",
        };
        let mut out = base.to_string();
        match (items_done, items_total) {
            (Some(d), Some(t)) => out.push_str(&format!(" {d}/{t}")),
            (Some(d), None) => out.push_str(&format!(" ({d} so far)")),
            _ => {}
        }
        if let Some(p) = percent {
            out.push_str(&format!(" ({p}%)"));
        }
        if let Some(d) = detail {
            out.push_str(&format!(" \u{b7} {d}"));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const COLD_NEW_ENV: &str = "Using CPython 3.11.9 interpreter at: C:\\Python311\\python.exe\r\n\
Would create project environment at: C:/work/env1\r\n\
Would download 6 packages\r\n\
Would install 6 packages\r\n\
 + certifi==2026.11.20\r\n\
 + charset-normalizer==3.5.3\r\n\
 + idna==3.22\r\n\
 + numpy==2.4.6\r\n\
 + requests==2.34.2\r\n\
 + urllib3==2.8.0\r\n";

    const WARM_PARTIAL_ENV: &str = "Would use project environment at: C:/work/env1\n\
Would install 1 package\n\
 + numpy==2.4.6\n";

    const PARTIAL_COLD: &str = "Would use project environment at: C:/work/env1\n\
Would download 1 package\n\
Would install 1 package\n\
 + numpy==2.4.6\n";

    const COMPLETE_ENV: &str = "Checked 6 packages in 0.50ms\nWould make no changes\n";

    const UNINSTALL_REINSTALL: &str = "Would use project environment at: C:/work/env1\n\
Would uninstall 2 packages\n\
Would install 2 packages\n\
 - old-pkg==1.0\n\
 ~ torch==2.11.0+cu128\n\
 + new_pkg==2.0\n";

    #[test]
    fn dry_run_cold_new_environment() {
        let plan = parse_uv_dry_run(COLD_NEW_ENV).unwrap();
        assert_eq!(plan.download, 6);
        assert_eq!(plan.install_count, 6);
        assert_eq!(plan.install.len(), 6);
        assert_eq!(plan.install[1].name, "charset-normalizer");
        assert_eq!(plan.install[1].version, "3.5.3");
        assert_eq!(plan.uninstall, 0);
        assert!(!plan.no_changes);
    }

    #[test]
    fn dry_run_warm_and_partial_environments() {
        let warm = parse_uv_dry_run(WARM_PARTIAL_ENV).unwrap();
        assert_eq!(warm.download, 0);
        assert_eq!(warm.install_count, 1);
        assert_eq!(warm.install[0].name, "numpy");
        let cold = parse_uv_dry_run(PARTIAL_COLD).unwrap();
        assert_eq!(cold.download, 1);
        assert_eq!(cold.install_count, 1);
    }

    #[test]
    fn dry_run_complete_environment_makes_no_changes() {
        let plan = parse_uv_dry_run(COMPLETE_ENV).unwrap();
        assert!(plan.no_changes);
        assert_eq!(plan.download, 0);
        assert_eq!(plan.install_count, 0);
        assert!(plan.install.is_empty());
    }

    #[test]
    fn dry_run_uninstall_and_reinstall_lines() {
        let plan = parse_uv_dry_run(UNINSTALL_REINSTALL).unwrap();
        assert_eq!(plan.uninstall, 2);
        assert_eq!(plan.install_count, 2);
        assert_eq!(plan.install[0].name, "torch");
        assert_eq!(plan.install[0].version, "2.11.0+cu128");
        assert_eq!(plan.install[1].name, "new_pkg");
    }

    #[test]
    fn dry_run_garbage_and_failures_give_no_plan() {
        assert_eq!(parse_uv_dry_run(""), None);
        assert_eq!(parse_uv_dry_run("error: failed to open file uv.lock"), None);
        assert_eq!(
            parse_uv_dry_run("- not a package line\n+ also nothing"),
            None
        );
    }

    #[test]
    fn dry_run_tolerates_ansi_and_lone_carriage_returns() {
        let text = "\x1b[1m\x1b[32mWould download\x1b[0m 2 packages\r\
Would install 2 packages\r\n\x1b[2m + a==1.0\x1b[0m\r\n + b==2.0\r";
        let plan = parse_uv_dry_run(text).unwrap();
        assert_eq!(plan.download, 2);
        assert_eq!(plan.install.len(), 2);
        let plain = "Would download 2 packages\rWould install 2 packages\r\n + a==1.0\r\n + b==2.0";
        let plan = parse_uv_dry_run(plain).unwrap();
        assert_eq!(plan.download, 2);
        assert_eq!(plan.install_count, 2);
    }

    #[test]
    fn dist_names_are_normalised() {
        assert_eq!(
            normalize_dist_name("charset-normalizer"),
            "charset_normalizer"
        );
        assert_eq!(normalize_dist_name("PyYAML"), "pyyaml");
        assert_eq!(normalize_dist_name("zope.interface"), "zope_interface");
        assert_eq!(normalize_dist_name("a-_.b"), "a_b");
    }

    #[test]
    fn installed_dist_infos_match_planned_packages() {
        let d = test_tmp::TestDir::new("uvp-dist-infos");
        let env = d.path().join("env");
        assert!(installed_dist_infos(&env).is_empty());
        let sp = env.join("Lib").join("site-packages");
        for name in [
            "charset_normalizer-3.5.3.dist-info",
            "PyYAML-6.0.2.dist-info",
            "torch-2.11.0+cu128.dist-info",
            "numpy",
            "numpy.libs",
            "pip-24.0.egg-info",
        ] {
            fs::create_dir_all(sp.join(name)).unwrap();
        }
        fs::write(sp.join("not_a_dir-1.0.dist-info"), "x").unwrap();
        let set = installed_dist_infos(&env);
        assert!(set.contains(&planned_key(&PlannedPkg {
            name: "charset-normalizer".into(),
            version: "3.5.3".into(),
            reinstall: false,
        })));
        assert!(set.contains(&dist_key("pyyaml", "6.0.2")));
        assert!(set.contains(&dist_key("torch", "2.11.0+cu128")));
        assert!(!set.iter().any(|k| k.starts_with("numpy")));
        assert!(!set.iter().any(|k| k.starts_with("pip")));
        assert!(
            !set.contains(&dist_key("not_a_dir", "1.0")),
            "files are not dist-info dirs"
        );
    }

    #[test]
    fn installed_dist_infos_reads_the_posix_layout() {
        let d = test_tmp::TestDir::new("uvp-posix-layout");
        let env = d.path().join("env");
        fs::create_dir_all(
            env.join("lib")
                .join("python3.11")
                .join("site-packages")
                .join("idna-3.22.dist-info"),
        )
        .unwrap();
        assert!(installed_dist_infos(&env).contains(&dist_key("idna", "3.22")));
    }

    #[test]
    fn archive_entries_are_counted() {
        let d = test_tmp::TestDir::new("uvp-archive");
        let cache = d.path().join("cache");
        assert_eq!(count_archive_entries(&cache), 0);
        fs::create_dir_all(&cache).unwrap();
        assert_eq!(count_archive_entries(&cache), 0);
        for i in 0..3 {
            fs::create_dir_all(cache.join("archive-v0").join(format!("hash{i}"))).unwrap();
        }
        assert_eq!(count_archive_entries(&cache), 3);
        // In-flight extraction directories are not finished downloads.
        fs::create_dir_all(cache.join("archive-v0").join(".tmpAbC123")).unwrap();
        assert_eq!(count_archive_entries(&cache), 3);
    }

    #[test]
    fn direct_url_and_reinstalled_packages_are_counted() {
        let d = test_tmp::TestDir::new("uvp-direct-reinstall");
        let cache = d.path().join("cache");
        let env = d.path().join("env");
        let sp = env.join("Lib").join("site-packages");
        fs::create_dir_all(sp.join("keep-1.0.dist-info")).unwrap();
        let plan = parse_uv_dry_run(
            "Would use project environment at: x\nWould install 2 packages\n + my-wheel @ file:///w/my_wheel-0.1-py3-none-any.whl\n ~ keep==1.0\n",
        )
        .unwrap();
        assert_eq!(plan.install[0].version, "");
        assert!(plan.install[1].reinstall);
        let mut s = FsSampler::new(&cache, &env, Some(plan));
        s.begin_attempt();
        // Nothing yet: the old keep dist-info predates the run.
        s.started_at = SystemTime::now() + Duration::from_secs(3600);
        assert_eq!(s.sample().installed_done, 0);
        fs::create_dir_all(sp.join("my_wheel-0.1.dist-info")).unwrap();
        assert_eq!(s.sample().installed_done, 1);
        // The reinstall rewrites the directory after the run began.
        s.started_at = SystemTime::now();
        fs::remove_dir_all(sp.join("keep-1.0.dist-info")).unwrap();
        fs::create_dir_all(sp.join("keep-1.0.dist-info")).unwrap();
        assert_eq!(s.sample().installed_done, 2);
    }

    #[test]
    fn baselines_are_taken_once_so_a_retry_keeps_counting_earlier_work() {
        let d = test_tmp::TestDir::new("uvp-sampler-retry");
        let cache = d.path().join("cache");
        let env = d.path().join("env");
        let sp = env.join("Lib").join("site-packages");
        fs::create_dir_all(&sp).unwrap();
        let plan = plan_of(4, &["a", "b", "c", "d"]);
        let mut s = FsSampler::new(&cache, &env, Some(plan));
        s.begin_attempt();
        for i in 0..3 {
            fs::create_dir_all(cache.join("archive-v0").join(format!("h{i}"))).unwrap();
        }
        fs::create_dir_all(sp.join("a-1.0.dist-info")).unwrap();
        fs::create_dir_all(sp.join("b-1.0.dist-info")).unwrap();
        let first = s.sample();
        assert_eq!((first.downloads_done, first.installed_done), (3, 2));
        s.begin_attempt(); // retry
        let again = s.sample();
        assert_eq!((again.downloads_done, again.installed_done), (3, 2));
        assert_eq!(again.installed_names.len(), 2);
    }

    #[test]
    fn model_keeps_counts_across_attempts() {
        let mut m = UvProgressModel::new(Some(plan_of(4, &["a", "b", "c", "d"])));
        m.on_sample(3, 0);
        let before = m.snapshot();
        m.on_retry("Network error, retrying (2/4)...");
        m.begin_attempt();
        m.on_sample(3, 0);
        let after = m.snapshot();
        assert_eq!(after.items_done, before.items_done);
        assert!(after.percent >= before.percent);
    }

    #[test]
    fn stage_leaves_downloading_when_installs_appear_or_a_large_wheel_is_pending() {
        let mut m = UvProgressModel::new(Some(plan_of(3, &["torch", "a", "b"])));
        m.on_line("Downloading torch (2.40GiB)");
        // Archive count says everything is downloaded, but torch is still in flight.
        m.on_sample(3, 0);
        assert_eq!(m.snapshot().stage, UvStage::Downloading);
        // Archive counter unreadable, yet site-packages fills up: must not stick.
        let mut m = UvProgressModel::new(Some(plan_of(3, &["a", "b", "c"])));
        m.on_sample(0, 1);
        assert_eq!(m.snapshot().stage, UvStage::Installing);
    }

    #[test]
    fn no_changes_plan_is_verifying_without_item_counts() {
        let mut m = UvProgressModel::new(parse_uv_dry_run(COMPLETE_ENV));
        let s = m.snapshot();
        assert_eq!(s.stage, UvStage::Verifying);
        assert_eq!((s.items_done, s.items_total), (None, None));
        assert_eq!(s.percent, Some(98));
    }

    #[test]
    fn output_lines_clear_the_python_hint_immediately() {
        let mut m = UvProgressModel::new(Some(plan_of(2, &["a"])));
        m.on_line("Creating virtual environment at: C:/work/env1");
        assert_eq!(m.snapshot().stage, UvStage::Python);
        m.on_line("Installed 1 package in 100ms");
        assert_ne!(m.snapshot().stage, UvStage::Python);
    }

    #[test]
    fn short_installs_name_the_package_from_the_start() {
        let mut m = UvProgressModel::new(Some(plan_of(0, &["torch"])));
        assert_eq!(m.snapshot().detail.as_deref(), Some("torch"));
    }

    #[test]
    fn fs_sampler_counts_only_new_work_of_the_plan() {
        let d = test_tmp::TestDir::new("uvp-sampler");
        let cache = d.path().join("cache");
        let env = d.path().join("env");
        let sp = env.join("Lib").join("site-packages");
        fs::create_dir_all(cache.join("archive-v0").join("old")).unwrap();
        fs::create_dir_all(sp.join("idna-3.22.dist-info")).unwrap();
        let plan = parse_uv_dry_run(COLD_NEW_ENV).unwrap();
        let mut s = FsSampler::new(&cache, &env, Some(plan));
        s.begin_attempt();
        assert_eq!(s.sample(), UvSample::default());
        fs::create_dir_all(cache.join("archive-v0").join("new1")).unwrap();
        fs::create_dir_all(sp.join("numpy-2.4.6.dist-info")).unwrap();
        fs::create_dir_all(sp.join("charset_normalizer-3.5.3.dist-info")).unwrap();
        // A different version of a planned package does not count.
        fs::create_dir_all(sp.join("requests-1.0.dist-info")).unwrap();
        let got = s.sample();
        assert_eq!(got.downloads_done, 1);
        assert_eq!(got.installed_done, 2);
        assert!(got
            .installed_names
            .contains(&"charset_normalizer".to_string()));
        // Unreadable directories keep the last sample.
        fs::remove_dir_all(&env).unwrap();
        assert_eq!(s.sample(), got);
    }

    #[test]
    fn fs_sampler_without_a_plan_counts_new_distributions() {
        let d = test_tmp::TestDir::new("uvp-sampler-noplan");
        let env = d.path().join("env");
        let sp = env.join("Lib").join("site-packages");
        fs::create_dir_all(sp.join("a-1.0.dist-info")).unwrap();
        let mut s = FsSampler::new(&d.path().join("cache"), &env, None);
        s.begin_attempt();
        fs::create_dir_all(sp.join("b-1.0.dist-info")).unwrap();
        fs::create_dir_all(sp.join("c-1.0.dist-info")).unwrap();
        assert_eq!(s.sample().installed_done, 2);
    }

    fn plan_of(download: usize, install: &[&str]) -> UvPlan {
        UvPlan {
            download,
            install: install
                .iter()
                .map(|n| PlannedPkg {
                    name: (*n).to_string(),
                    version: "1.0".to_string(),
                    reinstall: false,
                })
                .collect(),
            install_count: install.len(),
            uninstall: 0,
            no_changes: false,
        }
    }

    #[test]
    fn cold_run_advances_from_samples_alone() {
        let mut m = UvProgressModel::new(Some(plan_of(4, &["a", "b", "c", "d"])));
        let mut percents = vec![];
        let mut stages = vec![];
        let mut push = |m: &mut UvProgressModel| {
            let s = m.snapshot();
            percents.push(s.percent.unwrap());
            stages.push(s.stage);
            s
        };
        let first = push(&mut m);
        assert_eq!(first.stage, UvStage::Downloading);
        m.on_sample(1, 0);
        push(&mut m);
        m.on_sample(3, 0);
        let mid = push(&mut m);
        assert_eq!(mid.items_done, Some(3));
        assert_eq!(mid.items_total, Some(4));
        assert!(
            mid.message.starts_with("Downloading packages 3/4 ("),
            "{}",
            mid.message
        );
        m.on_sample(4, 0);
        let inst = push(&mut m);
        assert_eq!(inst.stage, UvStage::Installing);
        m.on_sample(4, 2);
        push(&mut m);
        m.on_sample(4, 4);
        push(&mut m);
        m.on_exit_ok();
        let verify = push(&mut m);
        assert_eq!(verify.stage, UvStage::Verifying);
        assert!(percents.windows(2).all(|w| w[0] <= w[1]), "{percents:?}");
        assert!(percents.iter().all(|p| *p < 100));
        assert!(percents.contains(&70) || percents.iter().any(|p| *p >= 70));
        assert_eq!(*percents.last().unwrap(), 98);
        assert!(stages.contains(&UvStage::Downloading) && stages.contains(&UvStage::Installing));
    }

    #[test]
    fn warm_existing_env_with_silent_uv_still_moves() {
        // The reported case: no output at all until the final burst.
        let mut m = UvProgressModel::new(Some(plan_of(0, &["a", "b", "c", "d"])));
        let s0 = m.snapshot();
        assert_eq!(s0.stage, UvStage::Installing);
        assert_eq!(s0.percent, Some(2));
        let mut last = s0.percent.unwrap();
        for done in 1..=3 {
            m.on_sample(0, done);
            let s = m.snapshot();
            assert_eq!(s.stage, UvStage::Installing);
            assert!(s.percent.unwrap() > last, "{s:?}");
            last = s.percent.unwrap();
        }
        // Final burst of lines must not move the bar backwards or past 99.
        m.on_line("Installed 4 packages in 174ms");
        for n in ["a", "b", "c", "d"] {
            m.on_line(&format!(" + {n}==1.0"));
        }
        let s = m.snapshot();
        assert!(
            s.percent.unwrap() >= last && s.percent.unwrap() <= 99,
            "{s:?}"
        );
    }

    #[test]
    fn a_large_package_dominates_the_download_weight() {
        let mut m = UvProgressModel::new(Some(plan_of(3, &["torch", "a", "b", "c", "d"])));
        m.on_line("Downloading torch (2.40GiB)");
        let s = m.snapshot();
        assert_eq!(s.stage, UvStage::Downloading);
        assert_eq!(s.detail.as_deref(), Some("torch 2.4 GB"));
        assert!(s.message.ends_with("\u{b7} torch 2.4 GB"), "{}", s.message);
        // Two small wheels finished: byte weighting keeps the bar low (count weighting: 45%).
        m.on_sample(2, 0);
        let s = m.snapshot();
        assert!(s.percent.unwrap() <= 3, "{s:?}");
        m.on_line(" Downloaded torch");
        m.on_sample(3, 0);
        assert_eq!(m.snapshot().stage, UvStage::Installing);
        // Install tail: only torch is left, it is named.
        m.apply_sample(&UvSample {
            downloads_done: 3,
            installed_done: 4,
            installed_names: ["a", "b", "c", "d"].iter().map(|s| s.to_string()).collect(),
        });
        let s = m.snapshot();
        assert_eq!(s.stage, UvStage::Installing);
        assert_eq!(s.detail.as_deref(), Some("torch"));
        assert!(s.percent.unwrap() < 99);
    }

    #[test]
    fn without_a_plan_the_stage_is_named_but_no_percent_is_invented() {
        let mut m = UvProgressModel::new(None);
        let s = m.snapshot();
        assert_eq!((s.stage, s.percent), (UvStage::Planning, None));
        m.on_sample(2, 0);
        let s = m.snapshot();
        assert_eq!((s.stage, s.percent), (UvStage::Downloading, None));
        m.on_sample(2, 5);
        let s = m.snapshot();
        assert_eq!((s.stage, s.percent), (UvStage::Installing, None));
        assert_eq!(s.items_done, Some(5));
        assert_eq!(s.message, "Installing packages (5 so far)");
    }

    #[test]
    fn retry_keeps_the_percent_and_names_the_stage() {
        let mut m = UvProgressModel::new(Some(plan_of(4, &["a", "b"])));
        m.on_sample(3, 0);
        let before = m.snapshot().percent.unwrap();
        m.on_retry("Network error, retrying (2/4)...");
        let s = m.snapshot();
        assert_eq!(s.stage, UvStage::Retrying);
        assert_eq!(s.percent, Some(before));
        assert_eq!(s.message, "Network error, retrying (2/4)...");
        m.begin_attempt();
        let after = m.snapshot();
        assert_eq!(after.stage, UvStage::Downloading);
        assert!(after.percent.unwrap() >= before);
    }

    #[test]
    fn python_stage_comes_from_lines_and_yields_to_samples() {
        let mut m = UvProgressModel::new(Some(plan_of(2, &["a"])));
        m.on_line("Downloading cpython-3.11.9-windows-x86_64-none (20.1MiB)");
        assert_eq!(m.snapshot().stage, UvStage::Python);
        m.on_line("Using CPython 3.11.9 interpreter at: C:\\py\\python.exe");
        m.on_line("Creating virtual environment at: C:/work/env1");
        assert_eq!(m.snapshot().stage, UvStage::Python);
        m.on_sample(0, 0);
        assert_eq!(m.snapshot().stage, UvStage::Downloading);
    }

    #[test]
    fn checked_line_means_verifying() {
        let mut m = UvProgressModel::new(Some(plan_of(0, &[])));
        m.on_line("Checked 6 packages in 0.50ms");
        let s = m.snapshot();
        assert_eq!(s.stage, UvStage::Verifying);
        assert_eq!(s.percent, Some(98));
    }

    #[test]
    fn sizes_are_parsed_and_formatted() {
        assert_eq!(parse_size("12.0MiB"), Some(12 * MIB));
        assert_eq!(
            parse_size("2.40GiB"),
            Some((2.4 * GIB as f64).round() as u64)
        );
        assert_eq!(parse_size("5 MB"), Some(5_000_000));
        assert_eq!(parse_size("many"), None);
        assert_eq!(format_size(12 * MIB), "12 MB");
        assert_eq!(format_size(2 * GIB + GIB / 2), "2.5 GB");
    }
}
