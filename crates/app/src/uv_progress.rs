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

use std::collections::{HashMap, HashSet, VecDeque};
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
/// Weight of a wheel whose size `uv` did not print or lock, in the byte-weighted download fraction.
/// Cache bytes below this are uv bookkeeping (`CACHEDIR.TAG`, lock files), not real downloads.
const CACHE_METADATA_BYTES: u64 = 1024;
const DEFAULT_WHEEL_BYTES: u64 = MIB;
/// Conservative size estimate for CUDA/ROCm PyTorch wheels when the custom index omits `size`
/// in `uv.lock` (PyTorch cu128 Windows wheel is ~2.5-2.6 GiB).
const TORCH_CUDA_FALLBACK_BYTES: u64 = 2_600 * MIB;

/// A package `uv` is going to install.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedPkg {
    pub name: String,
    /// Empty for direct-URL requirements (`name @ url`).
    pub version: String,
    /// Listed with `~`: the same version is installed again.
    pub reinstall: bool,
}

/// What `uv sync --dry-run` (or the `uv.lock` baseline) says it would do.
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
    /// Expected total download size in bytes (from `uv.lock`), or `0` when unknown.
    pub expected_download_bytes: u64,
    /// Known wheel sizes in bytes keyed by normalised distribution name (from `uv.lock`).
    pub pkg_sizes: HashMap<String, u64>,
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
    let mut replaces_env = false;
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
        } else if line.starts_with("Would replace project environment") {
            replaces_env = true;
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
    if replaces_env {
        // The old environment is removed first: every package is written again, also the
        // ones it already has in the same version.
        plan.install.iter_mut().for_each(|p| p.reinstall = true);
    }
    plan.install_count = announced_install.max(plan.install.len());
    plan.uninstall = announced_uninstall.max(uninstall_lines);
    Some(plan)
}

#[derive(Debug, Default)]
struct LockDep {
    name: String,
    version: Option<String>,
    marker: Option<String>,
    extras: Vec<String>,
}

#[derive(Debug, Default)]
struct LockWheel {
    url: String,
    size: Option<u64>,
}

#[derive(Debug, Default)]
struct LockPkg {
    name: String,
    version: String,
    is_local_root: bool,
    resolution_markers: Vec<String>,
    dependencies: Vec<LockDep>,
    /// `[package.dev-dependencies]` groups (uv installs the `dev` group by default).
    dev_dependencies: HashMap<String, Vec<LockDep>>,
    /// `[package.optional-dependencies]` extras.
    optional_dependencies: HashMap<String, Vec<LockDep>>,
    sdist_size: Option<u64>,
    wheels: Vec<LockWheel>,
}

fn find_toml_key<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let mut from = 0;
    while let Some(pos) = line[from..].find(key) {
        let start = from + pos;
        let end = start + key.len();
        let before_ok = start == 0
            || !line.as_bytes()[start - 1].is_ascii_alphanumeric()
                && !matches!(line.as_bytes()[start - 1], b'_' | b'-');
        if before_ok {
            let rest = line[end..].trim_start();
            if let Some(after_eq) = rest.strip_prefix('=') {
                return Some(after_eq.trim_start());
            }
        }
        from = start + 1;
    }
    None
}

fn extract_toml_string(line: &str, key: &str) -> Option<String> {
    let rest = find_toml_key(line, key)?;
    let quote = rest.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let after = &rest[quote.len_utf8()..];
    let end = after.find(quote)?;
    Some(after[..end].to_string())
}

fn extract_toml_u64(line: &str, key: &str) -> Option<u64> {
    let rest = find_toml_key(line, key)?;
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    digits.parse().ok()
}

/// Splits `text` on the top-level (outside parentheses) occurrences of ` sep `.
fn split_top_level<'a>(text: &'a str, sep: &str) -> Vec<&'a str> {
    let needle = format!(" {sep} ");
    let bytes = text.as_bytes();
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'(' => depth += 1,
            b')' => depth -= 1,
            _ => {}
        }
        if depth == 0 && text[i..].starts_with(&needle) {
            parts.push(&text[start..i]);
            i += needle.len();
            start = i;
            continue;
        }
        i += 1;
    }
    parts.push(&text[start..]);
    parts
}

fn parse_version_tuple(v: &str) -> Option<Vec<u64>> {
    let nums: Option<Vec<u64>> = v.trim().split('.').map(|p| p.parse().ok()).collect();
    nums.filter(|n| !n.is_empty())
}

fn compare_versions(a: &[u64], b: &[u64]) -> std::cmp::Ordering {
    let len = a.len().max(b.len());
    for i in 0..len {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        if x != y {
            return x.cmp(&y);
        }
    }
    std::cmp::Ordering::Equal
}

/// Evaluates one `variable op 'value'` marker atom for the install target (Windows or Linux,
/// CPython 3.11). Unknown variables and operators are accepted so progress stays an estimate.
fn marker_atom_matches(atom: &str, is_windows: bool) -> bool {
    let atom = atom.trim();
    let (var, op, rest) = match ["==", "!=", ">=", "<=", "<", ">"]
        .iter()
        .filter_map(|op| atom.find(op).map(|pos| (pos, *op)))
        .min_by_key(|(pos, _)| *pos)
    {
        Some((pos, op)) => (atom[..pos].trim(), op, atom[pos + op.len()..].trim()),
        None => return true,
    };
    let value = rest
        .trim_matches(|c| c == '\'' || c == '"')
        .to_ascii_lowercase();
    let var = var.to_ascii_lowercase();
    let target_str: Option<&str> = match var.as_str() {
        "sys_platform" => Some(if is_windows { "win32" } else { "linux" }),
        "platform_system" => Some(if is_windows { "windows" } else { "linux" }),
        "os_name" => Some(if is_windows { "nt" } else { "posix" }),
        "platform_machine" => Some(if is_windows { "amd64" } else { "x86_64" }),
        "implementation_name" => Some("cpython"),
        "platform_python_implementation" => Some("cpython"),
        "extra" => Some(""),
        _ => None,
    };
    if let Some(target) = target_str {
        return match op {
            "==" => target == value,
            "!=" => target != value,
            _ => true,
        };
    }
    if var == "python_full_version" || var == "python_version" {
        let (Some(target), Some(want)) =
            (parse_version_tuple("3.11.0"), parse_version_tuple(&value))
        else {
            return true;
        };
        let ord = compare_versions(&target, &want);
        return match op {
            "==" => ord.is_eq(),
            "!=" => !ord.is_eq(),
            "<" => ord.is_lt(),
            "<=" => ord.is_le(),
            ">" => ord.is_gt(),
            ">=" => ord.is_ge(),
            _ => true,
        };
    }
    true
}

/// Evaluates a PEP 508 marker for the install target: `or` of `and` of atoms, with parentheses.
/// The Python 3.11 branch is preferred when a lockfile splits `<3.12` and `>=3.12`.
fn marker_matches_target(marker: &str, is_windows: bool) -> bool {
    let m = marker.trim();
    if m.is_empty() {
        return true;
    }
    split_top_level(m, "or").into_iter().any(|branch| {
        split_top_level(branch, "and").into_iter().all(|term| {
            let term = term.trim();
            if term.starts_with('(') && term.ends_with(')') {
                marker_matches_target(&term[1..term.len() - 1], is_windows)
            } else {
                marker_atom_matches(term, is_windows)
            }
        })
    })
}

fn wheel_score(url: &str, is_windows: bool) -> u8 {
    let u = url.to_ascii_lowercase();
    if is_windows {
        if u.contains("cp311") && u.contains("win_amd64") {
            5
        } else if u.contains("abi3") && u.contains("win_amd64") {
            4
        } else if u.contains("win_amd64") {
            3
        } else if u.contains("none-any.whl") {
            2
        } else {
            1
        }
    } else if u.contains("cp311") && (u.contains("x86_64") || u.contains("aarch64")) {
        5
    } else if u.contains("abi3") && (u.contains("x86_64") || u.contains("aarch64")) {
        4
    } else if u.contains("none-any.whl") {
        3
    } else {
        1
    }
}

fn estimated_pkg_size(pkg: &LockPkg, is_windows: bool) -> u64 {
    let best_wheel = pkg
        .wheels
        .iter()
        .max_by_key(|w| (wheel_score(&w.url, is_windows), u8::from(w.size.is_some())));
    if let Some(size) = best_wheel.and_then(|w| w.size) {
        return size;
    }
    let norm = normalize_dist_name(&pkg.name);
    if norm == "torch" && (pkg.version.contains("+cu") || pkg.version.contains("+rocm")) {
        return TORCH_CUDA_FALLBACK_BYTES;
    }
    pkg.sdist_size.unwrap_or(DEFAULT_WHEEL_BYTES)
}

/// Parses `worker/uv.lock` into a baseline [`UvPlan`] with expected package counts and byte sizes
/// so progress percentages work even when `uv sync --dry-run` fails, times out, or is unparsable.
pub fn parse_uv_lock(content: &str) -> Option<UvPlan> {
    parse_uv_lock_for_platform(content, cfg!(windows))
}

/// Parses one `{ name = "x", ... }` dependency entry of a lock array.
fn parse_lock_dep(entry: &str) -> Option<LockDep> {
    let name = extract_toml_string(entry, "name")?;
    let extras = find_toml_key(entry, "extra")
        .filter(|rest| rest.starts_with('['))
        .map(|rest| {
            let inner = rest[1..].split(']').next().unwrap_or("");
            inner
                .split(',')
                .map(|e| e.trim().trim_matches(|c| c == '"' || c == '\''))
                .filter(|e| !e.is_empty())
                .map(normalize_dist_name)
                .collect()
        })
        .unwrap_or_default();
    Some(LockDep {
        name,
        version: extract_toml_string(entry, "version"),
        marker: extract_toml_string(entry, "marker"),
        extras,
    })
}

/// Splits the text of an inline TOML array of tables into its `{ ... }` entries.
fn inline_table_entries(line: &str) -> Vec<&str> {
    let Some(open) = line.find('[') else {
        return Vec::new();
    };
    let Some(close) = line.rfind(']') else {
        return Vec::new();
    };
    if close <= open {
        return Vec::new();
    }
    line[open + 1..close]
        .split('{')
        .skip(1)
        .map(|e| e.trim().trim_end_matches(',').trim())
        .collect()
}

/// Quoted strings inside an inline TOML array of strings.
fn inline_string_entries(line: &str) -> Vec<String> {
    let Some(open) = line.find('[') else {
        return Vec::new();
    };
    let inner = line[open + 1..].split(']').next().unwrap_or("");
    inner
        .split(',')
        .map(|e| e.trim().trim_matches(|c| c == '"' || c == '\''))
        .filter(|e| !e.is_empty())
        .map(str::to_string)
        .collect()
}

fn parse_uv_lock_for_platform(content: &str, is_windows: bool) -> Option<UvPlan> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Section {
        None,
        Package,
        /// Any `[package.*]` subtable that carries nothing we need (metadata, ...).
        Subtable,
        /// `[package.dev-dependencies]` / `[package.optional-dependencies]` header seen.
        DevHeader,
        OptHeader,
        Markers,
        Deps,
        Wheels,
        /// Inside `group = [` of a dev/optional table; the group name is in `group`.
        DevGroup,
        OptGroup,
    }

    let mut packages: Vec<LockPkg> = Vec::new();
    let mut current: Option<LockPkg> = None;
    let mut section = Section::None;
    let mut group = String::new();

    for raw in content.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line == "[[package]]" {
            if let Some(pkg) = current.take() {
                if !pkg.name.is_empty() {
                    packages.push(pkg);
                }
            }
            current = Some(LockPkg::default());
            section = Section::Package;
            continue;
        }
        if line.starts_with('[') && !line.starts_with("[[") {
            if current.is_some() {
                section = match line {
                    "[package.dev-dependencies]" => Section::DevHeader,
                    "[package.optional-dependencies]" => Section::OptHeader,
                    _ => Section::Subtable,
                };
            }
            continue;
        }
        let Some(pkg) = current.as_mut() else {
            continue;
        };
        match section {
            Section::Subtable | Section::None => continue,
            Section::DevHeader | Section::OptHeader => {
                // `group = [` (multi-line) or `group = [ { ... } ]` (single line).
                let Some((key, rest)) = line.split_once('=') else {
                    continue;
                };
                let key = normalize_dist_name(key.trim());
                let is_dev = section == Section::DevHeader;
                let target = if is_dev {
                    &mut pkg.dev_dependencies
                } else {
                    &mut pkg.optional_dependencies
                };
                let list = target.entry(key.clone()).or_default();
                if rest.contains(']') {
                    list.extend(
                        inline_table_entries(rest)
                            .into_iter()
                            .filter_map(parse_lock_dep),
                    );
                } else {
                    group = key;
                    section = if is_dev {
                        Section::DevGroup
                    } else {
                        Section::OptGroup
                    };
                }
            }
            Section::DevGroup | Section::OptGroup => {
                let is_dev = section == Section::DevGroup;
                if line == "]" {
                    section = if is_dev {
                        Section::DevHeader
                    } else {
                        Section::OptHeader
                    };
                    continue;
                }
                if let Some(dep) = parse_lock_dep(line) {
                    let target = if is_dev {
                        &mut pkg.dev_dependencies
                    } else {
                        &mut pkg.optional_dependencies
                    };
                    target.entry(group.clone()).or_default().push(dep);
                }
            }
            Section::Markers => {
                if line == "]" {
                    section = Section::Package;
                    continue;
                }
                let trimmed = line.trim_end_matches(',').trim();
                if let Some(inner) = trimmed.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
                    pkg.resolution_markers.push(inner.to_string());
                }
            }
            Section::Deps => {
                if line == "]" {
                    section = Section::Package;
                    continue;
                }
                if let Some(dep) = parse_lock_dep(line) {
                    pkg.dependencies.push(dep);
                }
            }
            Section::Wheels => {
                if line == "]" {
                    section = Section::Package;
                    continue;
                }
                if let Some(url) = extract_toml_string(line, "url") {
                    pkg.wheels.push(LockWheel {
                        url,
                        size: extract_toml_u64(line, "size"),
                    });
                }
            }
            Section::Package => {
                if line.starts_with("name ") || line.starts_with("name=") {
                    if let Some(v) = extract_toml_string(line, "name") {
                        pkg.name = v;
                    }
                } else if line.starts_with("version ") || line.starts_with("version=") {
                    if let Some(v) = extract_toml_string(line, "version") {
                        pkg.version = v;
                    }
                } else if line.starts_with("source ") || line.starts_with("source=") {
                    if line.contains("editable") || line.contains("virtual") {
                        pkg.is_local_root = true;
                    }
                } else if line.starts_with("sdist ") || line.starts_with("sdist=") {
                    pkg.sdist_size = extract_toml_u64(line, "size");
                } else if line.starts_with("resolution-markers") && line.contains('[') {
                    if line.contains(']') {
                        pkg.resolution_markers.extend(inline_string_entries(line));
                    } else {
                        section = Section::Markers;
                    }
                } else if line.starts_with("dependencies") && line.contains('[') {
                    if line.contains(']') {
                        pkg.dependencies.extend(
                            inline_table_entries(line)
                                .into_iter()
                                .filter_map(parse_lock_dep),
                        );
                    } else {
                        section = Section::Deps;
                    }
                } else if line.starts_with("wheels") && line.contains('[') {
                    if line.contains(']') {
                        for entry in inline_table_entries(line) {
                            if let Some(url) = extract_toml_string(entry, "url") {
                                pkg.wheels.push(LockWheel {
                                    url,
                                    size: extract_toml_u64(entry, "size"),
                                });
                            }
                        }
                    } else {
                        section = Section::Wheels;
                    }
                }
            }
        }
    }
    if let Some(pkg) = current.take() {
        if !pkg.name.is_empty() {
            packages.push(pkg);
        }
    }
    if packages.is_empty() {
        return None;
    }

    let matching: Vec<&LockPkg> = packages
        .iter()
        .filter(|p| {
            p.resolution_markers.is_empty()
                || p.resolution_markers
                    .iter()
                    .any(|m| marker_matches_target(m, is_windows))
        })
        .collect();
    if matching.is_empty() {
        return None;
    }

    let mut by_name: HashMap<String, Vec<&LockPkg>> = HashMap::new();
    for p in &matching {
        by_name
            .entry(normalize_dist_name(&p.name))
            .or_default()
            .push(*p);
    }

    let roots: Vec<&LockPkg> = matching
        .iter()
        .copied()
        .filter(|p| p.is_local_root)
        .collect();
    let selected: Vec<&LockPkg> = if !roots.is_empty() {
        let mut visited: HashSet<String> = HashSet::new();
        // (package name, extra) pairs whose optional dependencies were already expanded.
        let mut extras_done: HashSet<(String, String)> = HashSet::new();
        let mut out: Vec<&LockPkg> = Vec::new();
        // (package, dependencies to expand, package itself still to be counted).
        let mut pending: VecDeque<(&LockPkg, Vec<&LockDep>, bool)> = VecDeque::new();
        for r in roots {
            if visited.insert(normalize_dist_name(&r.name)) {
                let mut deps: Vec<&LockDep> = r.dependencies.iter().collect();
                // `uv sync --frozen` installs the root package's default `dev` group too.
                if let Some(dev) = r.dev_dependencies.get("dev") {
                    deps.extend(dev.iter());
                }
                pending.push_back((r, deps, true));
            }
        }
        while let Some((pkg, deps, counted)) = pending.pop_front() {
            if counted {
                out.push(pkg);
            }
            for dep in deps {
                if let Some(m) = &dep.marker {
                    if !marker_matches_target(m, is_windows) {
                        continue;
                    }
                }
                let dep_key = normalize_dist_name(&dep.name);
                let Some(cands) = by_name.get(&dep_key) else {
                    continue;
                };
                let chosen = dep
                    .version
                    .as_deref()
                    .and_then(|v| cands.iter().copied().find(|c| c.version == v))
                    .or_else(|| cands.first().copied());
                let Some(next) = chosen else {
                    continue;
                };
                if visited.insert(dep_key.clone()) {
                    pending.push_back((next, next.dependencies.iter().collect(), true));
                }
                for extra in &dep.extras {
                    if extras_done.insert((dep_key.clone(), extra.clone())) {
                        if let Some(opt) = next.optional_dependencies.get(extra) {
                            pending.push_back((next, opt.iter().collect(), false));
                        }
                    }
                }
            }
        }
        out
    } else {
        let mut seen = HashSet::new();
        matching
            .into_iter()
            .filter(|p| seen.insert(normalize_dist_name(&p.name)))
            .collect()
    };

    let mut plan = UvPlan::default();
    for pkg in selected {
        let norm = normalize_dist_name(&pkg.name);
        if pkg.is_local_root {
            plan.install.push(PlannedPkg {
                name: pkg.name.clone(),
                version: String::new(),
                reinstall: false,
            });
            continue;
        }
        let size = estimated_pkg_size(pkg, is_windows);
        plan.pkg_sizes.insert(norm, size);
        plan.expected_download_bytes = plan.expected_download_bytes.saturating_add(size);
        plan.download += 1;
        plan.install.push(PlannedPkg {
            name: pkg.name.clone(),
            version: pkg.version.clone(),
            reinstall: false,
        });
    }
    plan.install_count = plan.install.len();
    (plan.install_count > 0).then_some(plan)
}

/// Reads `<worker_dir>/uv.lock` and parses it into a baseline [`UvPlan`].
pub fn plan_from_uv_lock(worker_dir: &Path) -> Option<UvPlan> {
    let text = std::fs::read_to_string(worker_dir.join("uv.lock")).ok()?;
    parse_uv_lock(&text)
}

/// Combines an optional `--dry-run` plan with the `uv.lock` baseline.
///
/// When `--dry-run` succeeded, its exact download/install counts win and `uv.lock` supplies the
/// expected byte sizes. When `--dry-run` failed, timed out, or was unparsable, the `uv.lock`
/// baseline is used directly so progress still has a real percentage.
pub fn merge_dry_run_with_baseline(
    dry_run: Option<UvPlan>,
    baseline: Option<UvPlan>,
) -> Option<UvPlan> {
    match (dry_run, baseline) {
        (Some(mut plan), Some(base)) => {
            plan.pkg_sizes = base.pkg_sizes;
            if plan.no_changes || plan.download == 0 {
                plan.expected_download_bytes = 0;
            } else {
                let downloadable_sizes: Vec<u64> = plan
                    .install
                    .iter()
                    .filter(|p| !p.version.is_empty())
                    .map(|p| {
                        plan.pkg_sizes
                            .get(&normalize_dist_name(&p.name))
                            .copied()
                            .unwrap_or(DEFAULT_WHEEL_BYTES)
                    })
                    .collect();
                if downloadable_sizes.is_empty() {
                    plan.expected_download_bytes = base.expected_download_bytes;
                } else if plan.download >= downloadable_sizes.len() {
                    plan.expected_download_bytes = downloadable_sizes
                        .iter()
                        .fold(0u64, |acc, &s| acc.saturating_add(s));
                } else {
                    let sum: u64 = downloadable_sizes
                        .iter()
                        .fold(0u64, |acc, &s| acc.saturating_add(s));
                    let scaled = ((sum as f64) * (plan.download as f64)
                        / (downloadable_sizes.len() as f64))
                        .round() as u64;
                    let floor = (plan.download as u64).saturating_mul(DEFAULT_WHEEL_BYTES);
                    plan.expected_download_bytes = scaled.max(floor);
                }
            }
            Some(plan)
        }
        (Some(plan), None) => Some(plan),
        (None, Some(base)) => Some(base),
        (None, None) => None,
    }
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

/// Recursively sums file sizes under `root`, skipping any entry that cannot be read
/// (for example transient Windows sharing violations or in-flight `.tmp` renames). Never aborts
/// the scan on a single entry error.
pub fn dir_size_bytes_resilient(root: &Path) -> u64 {
    dir_size_bytes_checked(root).0
}

/// Like [`dir_size_bytes_resilient`] but also reports whether any entry had to be skipped because
/// of an I/O error, so callers never cache a possibly incomplete size.
pub fn dir_size_bytes_checked(root: &Path) -> (u64, bool) {
    if !root.exists() {
        return (0, false);
    }
    let mut total: u64 = 0;
    let mut had_error = false;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            had_error = true;
            continue;
        };
        for entry in entries {
            let Ok(entry) = entry else {
                had_error = true;
                continue;
            };
            let Ok(ft) = entry.file_type() else {
                had_error = true;
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                stack.push(entry.path());
            } else if ft.is_file() {
                match entry.metadata() {
                    Ok(meta) => total = total.saturating_add(meta.len()),
                    Err(_) => had_error = true,
                }
            }
        }
    }
    (total, had_error)
}

/// Scans `<env>/site-packages` for `*.dist-info` directories. Returns `normalised_name==version`
/// keys with the directory's modification time, or `None` when the `site-packages` directory itself
/// does not exist or cannot be opened. Individual entry errors are skipped rather than aborting.
pub fn try_scan_dist_infos(env: &Path) -> Option<HashMap<String, SystemTime>> {
    let dir = site_packages_dir(env)?;
    let mut out = HashMap::new();
    for entry in std::fs::read_dir(dir).ok()? {
        let Ok(entry) = entry else {
            continue;
        };
        let file_name = entry.file_name();
        let name = file_name.to_string_lossy();
        let Some(stem) = name.strip_suffix(".dist-info") else {
            continue;
        };
        let Ok(meta) = entry.metadata() else {
            continue;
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

/// Number of finished downloads in the uv cache, `None` when the directory does not exist or
/// cannot be opened. Individual entry errors are skipped. In-flight extraction directories
/// (dot-prefixed temporary names) are not counted.
pub fn try_count_archive_entries(cache: &Path) -> Option<usize> {
    let mut count = 0;
    for entry in std::fs::read_dir(cache.join("archive-v0")).ok()? {
        let Ok(entry) = entry else {
            continue;
        };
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
    /// New bytes written to the uv cache + managed Python directory since the run began.
    pub downloaded_bytes: u64,
    /// New bytes written to the managed Python directory since the run began.
    pub python_bytes: u64,
    /// Non-zero once new distributions appeared in the environment (cheap proxy, no byte walk).
    pub env_bytes: u64,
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

/// Samples the uv cache, managed Python directory, and environment directory relative to the
/// state when the run began. Baselines are taken once per run (not per attempt): the plan is
/// computed once, so progress made by an earlier attempt must stay counted after a retry.
pub struct FsSampler {
    cache_dir: PathBuf,
    python_dir: Option<PathBuf>,
    env_dir: PathBuf,
    plan: Option<UvPlan>,
    initialized: bool,
    started_at: SystemTime,
    baseline_archive: usize,
    baseline_dist: HashSet<String>,
    baseline_cache_bytes: u64,
    baseline_python_bytes: u64,
    /// Set once cache/env activity started: the managed Python dir is no longer re-walked.
    python_frozen: bool,
    /// No download is planned: byte sampling is skipped entirely.
    skip_bytes: bool,
    /// Byte baselines (cache, Python dir) were taken on the first sample of this run.
    bytes_baselined: bool,
    /// Cached byte sizes of immutable content-addressed entries in `<cache>/archive-v0/<hash>`.
    immutable_dir_sizes: HashMap<PathBuf, u64>,
    last: UvSample,
}

impl FsSampler {
    #[cfg(test)]
    pub fn new(cache_dir: &Path, env_dir: &Path, plan: Option<UvPlan>) -> Self {
        Self::with_python_dir(cache_dir, None, env_dir, plan)
    }

    pub fn with_python_dir(
        cache_dir: &Path,
        python_dir: Option<&Path>,
        env_dir: &Path,
        plan: Option<UvPlan>,
    ) -> Self {
        Self {
            cache_dir: cache_dir.to_path_buf(),
            python_dir: python_dir.map(Path::to_path_buf),
            env_dir: env_dir.to_path_buf(),
            plan,
            initialized: false,
            started_at: SystemTime::now(),
            baseline_archive: 0,
            baseline_dist: HashSet::new(),
            baseline_cache_bytes: 0,
            baseline_python_bytes: 0,
            python_frozen: false,
            skip_bytes: false,
            bytes_baselined: false,
            immutable_dir_sizes: HashMap::new(),
            last: UvSample::default(),
        }
    }

    /// Measures `self.cache_dir` resiliently, reusing cached sizes for immutable non-dot-prefixed
    /// entries under `archive-v0` so 1-second scans stay cheap once large wheels are extracted.
    fn cache_size_bytes(&mut self) -> u64 {
        let Ok(entries) = std::fs::read_dir(&self.cache_dir) else {
            return 0;
        };
        let mut total: u64 = 0;
        for entry in entries {
            let Ok(entry) = entry else {
                continue;
            };
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            let path = entry.path();
            if ft.is_file() {
                if let Ok(meta) = entry.metadata() {
                    total = total.saturating_add(meta.len());
                }
            } else if ft.is_dir() {
                if entry.file_name() == "archive-v0" {
                    let Ok(archives) = std::fs::read_dir(&path) else {
                        continue;
                    };
                    for child in archives {
                        let Ok(child) = child else {
                            continue;
                        };
                        let Ok(cft) = child.file_type() else {
                            continue;
                        };
                        if cft.is_symlink() {
                            continue;
                        }
                        let cpath = child.path();
                        let name = child.file_name();
                        let is_temp = name.to_string_lossy().starts_with('.');
                        if cft.is_file() {
                            if let Ok(meta) = child.metadata() {
                                total = total.saturating_add(meta.len());
                            }
                        } else if cft.is_dir() {
                            let bytes = if is_temp {
                                dir_size_bytes_resilient(&cpath)
                            } else if let Some(&cached) = self.immutable_dir_sizes.get(&cpath) {
                                cached
                            } else {
                                let (measured, had_error) = dir_size_bytes_checked(&cpath);
                                // Only trust complete, non-empty measurements: a transient
                                // sharing violation must not freeze a too-small size forever.
                                if !had_error && measured > 0 {
                                    self.immutable_dir_sizes.insert(cpath, measured);
                                }
                                measured
                            };
                            total = total.saturating_add(bytes);
                        }
                    }
                } else {
                    total = total.saturating_add(dir_size_bytes_resilient(&path));
                }
            }
        }
        total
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
        self.python_frozen = false;
        // Nothing will be downloaded: skip the expensive byte baselines entirely.
        let nothing_to_do = self
            .plan
            .as_ref()
            .is_some_and(|p| p.no_changes || p.download == 0);
        self.skip_bytes = nothing_to_do;
        // The byte baselines walk the cache and Python dirs; they are taken lazily on the first
        // sample so the first snapshot is never delayed by a scan (uv has written ~nothing yet).
        self.bytes_baselined = false;
        self.baseline_cache_bytes = 0;
        self.baseline_python_bytes = 0;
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
        if !self.skip_bytes && !self.bytes_baselined {
            self.bytes_baselined = true;
            self.baseline_cache_bytes = self.cache_size_bytes();
            self.baseline_python_bytes = self
                .python_dir
                .as_deref()
                .map_or(0, dir_size_bytes_resilient);
        }
        if !self.skip_bytes {
            let cache_delta = self
                .cache_size_bytes()
                .saturating_sub(self.baseline_cache_bytes);
            let mut python_delta = next.python_bytes;
            if !self.python_frozen {
                python_delta = python_delta.max(
                    self.python_dir
                        .as_deref()
                        .map_or(0, dir_size_bytes_resilient)
                        .saturating_sub(self.baseline_python_bytes),
                );
            }
            next.python_bytes = next.python_bytes.max(python_delta);
            next.downloaded_bytes = next
                .downloaded_bytes
                .max(cache_delta.saturating_add(python_delta));
            // Real wheels are being fetched or installed: Python is done, stop re-walking it.
            if cache_delta > CACHE_METADATA_BYTES
                || next.downloads_done > 0
                || next.installed_done > 0
            {
                self.python_frozen = true;
            }
        }
        // Cheap stand-in for "the environment received files": count of new distributions. A
        // recursive byte walk of the venv (50k+ files) every second is not worth it.
        next.env_bytes = next.env_bytes.max(next.installed_done as u64);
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
    pub downloaded_bytes: Option<u64>,
    pub total_bytes: Option<u64>,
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
    allow_planning: bool,
    downloads_done: usize,
    installed_done: usize,
    installed_names: Vec<String>,
    downloaded_bytes: u64,
    python_bytes: u64,
    env_bytes: u64,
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
    /// Creates a progress model for the real `uv sync` run. Never reports `Planning`.
    pub fn new(plan: Option<UvPlan>) -> Self {
        Self::with_planning(plan, false)
    }

    /// Creates a progress model for the pre-flight `--dry-run` capture (allows `Planning`).
    pub fn for_planning() -> Self {
        Self::with_planning(None, true)
    }

    fn with_planning(plan: Option<UvPlan>, allow_planning: bool) -> Self {
        Self {
            plan,
            allow_planning,
            downloads_done: 0,
            installed_done: 0,
            installed_names: Vec::new(),
            downloaded_bytes: 0,
            python_bytes: 0,
            env_bytes: 0,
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

    /// Applies a filesystem sample (counts only). Keeps `python_hint` across empty samples.
    #[cfg(test)]
    pub fn on_sample(&mut self, downloads_done: usize, installed_done: usize) {
        if downloads_done > 0 || installed_done > 0 {
            self.python_hint = false;
            self.python_downloading = false;
        }
        self.downloads_done = self.downloads_done.max(downloads_done);
        self.installed_done = self.installed_done.max(installed_done);
    }

    /// Applies a full sample including byte counters and names of installed planned packages.
    pub fn apply_sample(&mut self, sample: &UvSample) {
        let cache_bytes = sample.downloaded_bytes.saturating_sub(sample.python_bytes);
        if sample.python_bytes > self.python_bytes
            && cache_bytes <= CACHE_METADATA_BYTES
            && sample.downloads_done == 0
            && sample.installed_done == 0
            && !self.prepared_seen
            && !self.installed_seen
        {
            self.python_downloading = true;
        }
        if sample.downloads_done > 0
            || sample.installed_done > 0
            || cache_bytes > CACHE_METADATA_BYTES
            || sample.env_bytes > 0
        {
            self.python_hint = false;
            self.python_downloading = false;
        }
        self.downloads_done = self.downloads_done.max(sample.downloads_done);
        self.installed_done = self.installed_done.max(sample.installed_done);
        self.downloaded_bytes = self.downloaded_bytes.max(sample.downloaded_bytes);
        self.python_bytes = self.python_bytes.max(sample.python_bytes);
        self.env_bytes = self.env_bytes.max(sample.env_bytes);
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
                } else if self.downloads_done > 0
                    || self.downloaded_bytes > 0
                    || !self.large.is_empty()
                {
                    UvStage::Downloading
                } else if self.allow_planning {
                    UvStage::Planning
                } else {
                    UvStage::Downloading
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
        let pkg_frac = if self.large.is_empty() || total == 0 {
            (done_pkgs as f64 / total_pkgs as f64).min(1.0)
        } else {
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
        };
        let byte_frac = match self.plan.as_ref() {
            Some(plan) if plan.expected_download_bytes > 0 && self.downloaded_bytes > 0 => {
                let raw =
                    (self.downloaded_bytes as f64 / plan.expected_download_bytes as f64).min(1.0);
                if done_pkgs < total_pkgs || self.large.iter().any(|l| !l.done) {
                    raw.min(0.99)
                } else {
                    raw
                }
            }
            _ => 0.0,
        };
        pkg_frac.max(byte_frac).min(1.0)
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
        let (downloaded_bytes, total_bytes) = match stage {
            UvStage::Downloading => {
                let total = self.plan.as_ref().and_then(|p| {
                    (p.expected_download_bytes > 0).then_some(p.expected_download_bytes)
                });
                let done = match total {
                    Some(t) if self.downloaded_bytes > 0 => Some(self.downloaded_bytes.min(t)),
                    None if self.downloaded_bytes > 0 => Some(self.downloaded_bytes),
                    _ => None,
                };
                (done, total)
            }
            UvStage::Python => ((self.python_bytes > 0).then_some(self.python_bytes), None),
            _ => (None, None),
        };
        let message = self.message(stage, percent, items_done, items_total, detail.as_deref());
        UvSnapshot {
            stage,
            percent,
            items_done,
            items_total,
            downloaded_bytes,
            total_bytes,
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
    fn dry_run_replaced_environment_installs_every_package_again() {
        let plan = parse_uv_dry_run(
            "Using CPython 3.11.15\nWould replace project environment at: C:/work/env1\n\
             Would install 2 packages\n + a==1.0\n + b==2.0\n",
        )
        .unwrap();
        assert_eq!(plan.install_count, 2);
        assert!(plan.install.iter().all(|p| p.reinstall));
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
            expected_download_bytes: 0,
            pkg_sizes: HashMap::new(),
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
            ..Default::default()
        });
        let s = m.snapshot();
        assert_eq!(s.stage, UvStage::Installing);
        assert_eq!(s.detail.as_deref(), Some("torch"));
        assert!(s.percent.unwrap() < 99);
    }

    #[test]
    fn without_a_plan_the_stage_is_named_but_no_percent_is_invented() {
        // Real uv sync never shows Planning even when no plan is available.
        let mut m = UvProgressModel::new(None);
        let s = m.snapshot();
        assert_eq!((s.stage, s.percent), (UvStage::Downloading, None));
        m.on_sample(2, 0);
        let s = m.snapshot();
        assert_eq!((s.stage, s.percent), (UvStage::Downloading, None));
        m.on_sample(2, 5);
        let s = m.snapshot();
        assert_eq!((s.stage, s.percent), (UvStage::Installing, None));
        assert_eq!(s.items_done, Some(5));
        assert_eq!(s.message, "Installing packages (5 so far)");
        // Pre-flight planning model still allows Planning.
        let mut planning = UvProgressModel::for_planning();
        assert_eq!(planning.snapshot().stage, UvStage::Planning);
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
    fn python_stage_comes_from_lines_and_survives_empty_samples() {
        let mut m = UvProgressModel::new(Some(plan_of(2, &["a"])));
        m.on_line("Downloading cpython-3.11.9-windows-x86_64-none (20.1MiB)");
        assert_eq!(m.snapshot().stage, UvStage::Python);
        m.on_line("Using CPython 3.11.9 interpreter at: C:\\py\\python.exe");
        m.on_line("Creating virtual environment at: C:/work/env1");
        assert_eq!(m.snapshot().stage, UvStage::Python);
        // Empty sample must keep python_hint instead of prematurely clearing it.
        m.on_sample(0, 0);
        assert_eq!(m.snapshot().stage, UvStage::Python);
        // Once real download activity arrives, it transitions out of Python.
        m.on_sample(1, 0);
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

    #[test]
    fn real_worker_uv_lock_produces_baseline_plan_over_100_pkgs_and_2gb() {
        let worker_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("worker");
        let plan = plan_from_uv_lock(&worker_dir)
            .expect("worker/uv.lock must parse into a baseline UvPlan");
        assert!(
            plan.install_count > 100,
            "expected >100 packages, got {}",
            plan.install_count
        );
        assert!(
            plan.download > 100,
            "expected >100 downloadable packages, got {}",
            plan.download
        );
        assert!(
            plan.install
                .iter()
                .any(|p| normalize_dist_name(&p.name) == "torch"),
            "torch must be present in worker/uv.lock plan"
        );
        assert!(
            plan.expected_download_bytes > 2 * GIB,
            "expected >2 GiB total bytes, got {}",
            plan.expected_download_bytes
        );
    }

    #[test]
    fn growing_temp_dir_sampler_advances_percent_monotonically_and_never_planning() {
        let d = test_tmp::TestDir::new("uvp-growing-bytes");
        let cache = d.path().join("uv-cache");
        let py_dir = d.path().join("uv-python");
        let env = d.path().join("worker-venv");
        let sp = env.join("Lib").join("site-packages");

        let mut plan = plan_of(3, &["torch", "a", "b"]);
        plan.expected_download_bytes = 10_000;

        let mut sampler =
            FsSampler::with_python_dir(&cache, Some(&py_dir), &env, Some(plan.clone()));
        let mut model = UvProgressModel::new(Some(plan));
        sampler.begin_attempt();

        let mut percents = Vec::new();
        let mut tick = |sampler: &mut FsSampler, model: &mut UvProgressModel| {
            let sample = sampler.sample();
            model.apply_sample(&sample);
            let snap = model.snapshot();
            assert_ne!(snap.stage, UvStage::Planning, "must never be Planning");
            percents.push(snap.percent.expect("percent must be Some with a plan"));
            snap
        };

        // Initial tick before any files exist.
        let s0 = tick(&mut sampler, &mut model);
        assert_eq!(s0.stage, UvStage::Downloading);

        // Managed Python download grows uv-python dir.
        fs::create_dir_all(&py_dir).unwrap();
        fs::write(py_dir.join("cpython.part"), vec![0u8; 1_000]).unwrap();
        let s_py = tick(&mut sampler, &mut model);
        assert_eq!(s_py.stage, UvStage::Python);

        // In-flight wheel download into .tmp inside archive-v0 (zero finished entries, no uv lines).
        let tmp_dir = cache.join("archive-v0").join(".tmpTorch");
        fs::create_dir_all(&tmp_dir).unwrap();
        fs::write(tmp_dir.join("part1"), vec![0u8; 3_000]).unwrap();
        let s1 = tick(&mut sampler, &mut model);
        assert_eq!(s1.stage, UvStage::Downloading);
        assert!(s1.downloaded_bytes.unwrap_or(0) >= 4_000);
        assert_eq!(s1.total_bytes, Some(10_000));

        // Grow in-flight download further: percent must increase with zero uv output.
        fs::write(tmp_dir.join("part2"), vec![0u8; 4_000]).unwrap();
        let s2 = tick(&mut sampler, &mut model);
        assert_eq!(s2.stage, UvStage::Downloading);
        assert!(
            s2.percent.unwrap() > s1.percent.unwrap(),
            "expected percent to grow from {:?} to {:?}",
            s1.percent,
            s2.percent
        );

        // Finish downloads as immutable archive-v0 entries and verify cache hit on re-scan.
        fs::remove_dir_all(&tmp_dir).unwrap();
        for (i, sz) in [(0, 4_000usize), (1, 3_000), (2, 3_000)] {
            let dir = cache.join("archive-v0").join(format!("hash{i}"));
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("wheel.bin"), vec![0u8; sz]).unwrap();
        }
        let s3 = tick(&mut sampler, &mut model);
        assert_eq!(s3.stage, UvStage::Installing);
        assert_eq!(sampler.immutable_dir_sizes.len(), 3);

        // Install packages into site-packages.
        fs::create_dir_all(sp.join("torch-1.0.dist-info")).unwrap();
        fs::create_dir_all(sp.join("a-1.0.dist-info")).unwrap();
        let s4 = tick(&mut sampler, &mut model);
        assert_eq!(s4.stage, UvStage::Installing);
        assert!(s4.percent.unwrap() >= s3.percent.unwrap());

        fs::create_dir_all(sp.join("b-1.0.dist-info")).unwrap();
        let s5 = tick(&mut sampler, &mut model);
        assert_eq!(s5.stage, UvStage::Installing);

        model.on_exit_ok();
        let s6 = model.snapshot();
        assert_eq!(s6.stage, UvStage::Verifying);
        percents.push(s6.percent.unwrap());

        assert!(
            percents.windows(2).all(|w| w[0] <= w[1]),
            "percents must be monotonic: {percents:?}"
        );
    }

    const MINI_LOCK: &str = r#"
version = 1
resolution-markers = ["sys_platform == 'win32'", "sys_platform != 'win32'"]

[[package]]
name = "root"
version = "0.1.0"
source = { editable = "." }
dependencies = [
    { name = "alpha" },
    { name = "fsspec", extra = ["http"] },
]

[package.dev-dependencies]
dev = [
    { name = "devtool" },
]
other = [
    { name = "othertool" },
]

[[package]]
name = "alpha"
version = "1.0"
source = { registry = "https://pypi.org/simple" }
dependencies = [{ name = "beta" }, { name = "emscr", marker = "sys_platform == 'emscripten'" }, { name = "posixonly", marker = "os_name == 'posix'" }]
wheels = [{ url = "https://x/alpha-1.0-py3-none-any.whl", size = 100 }]

[[package]]
name = "beta"
version = "1.0"
source = { registry = "https://pypi.org/simple" }
dependencies = [{ name = "orbranch", marker = "sys_platform == 'darwin' or sys_platform == 'win32'" }]
wheels = [{ url = "https://x/beta-1.0-py3-none-any.whl", size = 200 }]

[[package]]
name = "orbranch"
version = "1.0"
source = { registry = "https://pypi.org/simple" }
wheels = []

[[package]]
name = "emscr"
version = "1.0"
source = { registry = "https://pypi.org/simple" }

[[package]]
name = "posixonly"
version = "1.0"
source = { registry = "https://pypi.org/simple" }

[[package]]
name = "devtool"
version = "1.0"
source = { registry = "https://pypi.org/simple" }
wheels = [{ url = "https://x/devtool-1.0-py3-none-any.whl", size = 300 }]

[[package]]
name = "othertool"
version = "1.0"
source = { registry = "https://pypi.org/simple" }

[[package]]
name = "fsspec"
version = "1.0"
source = { registry = "https://pypi.org/simple" }
wheels = [{ url = "https://x/fsspec-1.0-py3-none-any.whl", size = 400 }]

[package.optional-dependencies]
http = [
    { name = "aiohttp" },
]

[[package]]
name = "aiohttp"
version = "1.0"
source = { registry = "https://pypi.org/simple" }
wheels = [{ url = "https://x/aiohttp-1.0-py3-none-any.whl", size = 500 }]
"#;

    #[test]
    fn lock_parser_counts_dev_group_extras_and_single_line_arrays() {
        let plan = parse_uv_lock_for_platform(MINI_LOCK, true).unwrap();
        let mut names: Vec<String> = plan
            .install
            .iter()
            .map(|p| normalize_dist_name(&p.name))
            .collect();
        names.sort();
        // root + alpha + beta + orbranch (or-branch matches win32) + devtool (dev group)
        // + fsspec + aiohttp (extra `http`). Not: emscripten, posix-only, the `other` group.
        assert_eq!(
            names,
            ["aiohttp", "alpha", "beta", "devtool", "fsspec", "orbranch", "root"]
        );
        assert_eq!(plan.download, 6);
        assert!(plan.expected_download_bytes >= 100 + 200 + 300 + 400 + 500);
        // On Linux the posix-only dependency is installed and win32-only markers are not.
        let linux = parse_uv_lock_for_platform(MINI_LOCK, false).unwrap();
        let lnames: Vec<String> = linux
            .install
            .iter()
            .map(|p| normalize_dist_name(&p.name))
            .collect();
        assert!(lnames.contains(&"posixonly".to_string()), "{lnames:?}");
        assert!(!lnames.contains(&"orbranch".to_string()), "{lnames:?}");
    }

    #[test]
    fn marker_evaluator_handles_or_branches_and_foreign_platforms() {
        let m = |s: &str| marker_matches_target(s, true);
        assert!(m("sys_platform == 'darwin' or sys_platform == 'win32'"));
        assert!(!m("sys_platform == 'emscripten'"));
        assert!(m("sys_platform != 'emscripten'"));
        assert!(!m("os_name == 'posix'"));
        assert!(m("os_name == 'nt'"));
        assert!(!m("platform_system == 'Linux'"));
        assert!(!m("platform_system == 'Darwin'"));
        assert!(m(
            "python_full_version < '3.12' and sys_platform == 'win32'"
        ));
        assert!(!m(
            "python_full_version >= '3.12' and sys_platform == 'win32'"
        ));
        assert!(m(
            "(platform_machine == 'aarch64' and sys_platform == 'linux') or sys_platform == 'win32'"
        ));
        assert!(!m(
            "(platform_machine == 'aarch64' and sys_platform == 'linux') or (platform_machine == 'x86_64' and sys_platform == 'linux')"
        ));
    }

    #[test]
    fn cache_size_does_not_cache_empty_entries() {
        let d = test_tmp::TestDir::new("uvp-cache-empty-entry");
        let cache = d.path().join("uv-cache");
        let entry = cache.join("archive-v0").join("hash0");
        fs::create_dir_all(&entry).unwrap();
        let mut sampler = FsSampler::new(&cache, &d.path().join("venv"), None);
        assert_eq!(sampler.cache_size_bytes(), 0);
        assert!(sampler.immutable_dir_sizes.is_empty());
        fs::write(entry.join("w.bin"), vec![0u8; 500]).unwrap();
        assert_eq!(sampler.cache_size_bytes(), 500);
        assert_eq!(sampler.immutable_dir_sizes.len(), 1);
    }

    #[test]
    fn sampler_skips_byte_walks_when_nothing_is_planned_and_never_walks_the_venv() {
        let d = test_tmp::TestDir::new("uvp-no-changes");
        let cache = d.path().join("uv-cache");
        let env = d.path().join("venv");
        fs::create_dir_all(cache.join("archive-v0").join("h")).unwrap();
        fs::write(cache.join("archive-v0").join("h").join("w"), vec![0u8; 900]).unwrap();
        let mut plan = plan_of(0, &[]);
        plan.no_changes = true;
        let mut sampler = FsSampler::new(&cache, &env, Some(plan));
        sampler.begin_attempt();
        assert!(sampler.immutable_dir_sizes.is_empty(), "no baseline scan");
        fs::create_dir_all(&env).unwrap();
        fs::write(env.join("big.bin"), vec![0u8; 5_000]).unwrap();
        let s = sampler.sample();
        assert_eq!(s.downloaded_bytes, 0);
        assert_eq!(s.env_bytes, 0, "the venv is not walked for bytes");
        assert!(sampler.immutable_dir_sizes.is_empty());
    }

    #[test]
    fn tiny_cache_metadata_does_not_end_the_python_stage() {
        let mut m = UvProgressModel::new(Some(plan_of(2, &["a"])));
        m.on_line("Downloading cpython-3.11.9-windows-x86_64-none (20.1MiB)");
        m.apply_sample(&UvSample {
            downloaded_bytes: 43,
            ..UvSample::default()
        });
        assert_eq!(m.snapshot().stage, UvStage::Python);
    }

    #[test]
    fn real_uv_dry_run_against_worker_produces_matching_plan_and_non_planning_stage() {
        let uv_on_path = std::env::var_os("PATH").and_then(|p| {
            let exe = if cfg!(windows) { "uv.exe" } else { "uv" };
            std::env::split_paths(&p)
                .map(|d| d.join(exe))
                .find(|f| f.is_file())
        });
        let Some(uv) = uv_on_path else {
            // Explicit skip: set BBB_REQUIRE_UV=1 (CI) to turn a missing uv into a failure.
            assert!(
                std::env::var_os("BBB_REQUIRE_UV").is_none(),
                "BBB_REQUIRE_UV is set but uv was not found on PATH"
            );
            eprintln!("SKIPPED real_uv_dry_run_against_worker: uv not found on PATH");
            return;
        };

        let worker_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("worker");
        let tmp = test_tmp::TestDir::new("uvp-dry-run");
        // Non-existent subdirectories inside the TestDir so uv reports a cold dry-run without
        // touching user state (cache, managed Python, environment).
        let env_dir = tmp.path().join("nonexistent-venv");
        let cache_dir = tmp.path().join("nonexistent-cache");
        let python_dir = tmp.path().join("nonexistent-python");

        let out = std::process::Command::new(&uv)
            .args([
                "sync",
                "--frozen",
                "--dry-run",
                "--color",
                "never",
                "--no-progress",
                "--project",
            ])
            .arg(&worker_dir)
            .env_remove("UV_NO_CACHE")
            .env_remove("UV_QUIET")
            .env_remove("UV_OFFLINE")
            .env_remove("UV_NO_PROGRESS")
            .env_remove("FORCE_COLOR")
            .env_remove("CLICOLOR_FORCE")
            .env("UV_PROJECT_ENVIRONMENT", &env_dir)
            .env("UV_CACHE_DIR", &cache_dir)
            .env("UV_PYTHON_INSTALL_DIR", &python_dir)
            .output()
            .expect("failed to spawn real uv");

        let combined = format!(
            "{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            out.status.success(),
            "real uv sync --frozen --dry-run failed ({:?}): {}",
            out.status.code(),
            combined
        );

        let expected_dl = combined
            .lines()
            .find_map(|l| {
                l.trim()
                    .strip_prefix("Would download ")
                    .and_then(leading_package_count)
            })
            .expect("real uv dry-run output should contain 'Would download N packages'");
        let expected_inst = combined
            .lines()
            .find_map(|l| {
                l.trim()
                    .strip_prefix("Would install ")
                    .and_then(leading_package_count)
            })
            .expect("real uv dry-run output should contain 'Would install N packages'");

        let dry_plan = parse_uv_dry_run(&combined)
            .expect("parse_uv_dry_run must parse real uv --dry-run output");
        assert_eq!(dry_plan.download, expected_dl);
        assert_eq!(dry_plan.install_count, expected_inst);

        let baseline = plan_from_uv_lock(&worker_dir);
        // The offline lock parser must agree with what real uv would install (dev group included).
        let base = baseline.as_ref().expect("baseline plan from uv.lock");
        assert_eq!(
            base.install_count, expected_inst,
            "uv.lock baseline package count must match uv's dry run"
        );
        let merged = merge_dry_run_with_baseline(Some(dry_plan), baseline).unwrap();
        assert!(merged.expected_download_bytes > 2 * GIB);

        let mut model = UvProgressModel::new(Some(merged));
        let snap = model.snapshot();
        assert_ne!(snap.stage, UvStage::Planning);
        assert!(snap.percent.is_some(), "expected numeric percent: {snap:?}");
    }
}
