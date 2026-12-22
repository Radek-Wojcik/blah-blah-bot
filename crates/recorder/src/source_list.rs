//! Turns the audio sessions of the system into the applications the user can record.
//!
//! Pure logic over [`SessionInfo`] lists: sessions of one program become one source, tied to
//! the topmost process of that program so that helper processes are included. Recognized meeting
//! applications (Discord, Teams, Zoom, browsers, Slack, Skype, WhatsApp, Telegram, Webex) are
//! grouped via their full process tree and prioritized at the top of the source list.

use std::collections::HashMap;

use crate::detect::app_stem;
use crate::sessions::SessionInfo;

/// Label of the whole-browser source.
pub const CHROME_LABEL: &str = "Chrome (whole browser)";

/// What an application source is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppKind {
    Application,
    /// Google Chrome: every tab and extension of the browser, through its top process.
    Chrome,
}

/// One application with an audio session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppSource {
    /// Primary topmost process of the application; its whole process tree is captured.
    pub pid: u32,
    /// Additional disjoint root PIDs belonging to the same application, if any.
    pub extra_pids: Vec<u32>,
    pub label: String,
    /// A session of the application is playing.
    pub active: bool,
    pub kind: AppKind,
    /// True for recognized meeting / communication apps and browsers.
    pub meeting_app: bool,
}

/// Compatibility entry for a known meeting or browser application.
struct MeetingAppEntry {
    /// Lowercase executable stem (without `.exe`).
    stem: &'static str,
    /// Canonical grouping key so helper/alias stems merge into one source.
    canonical: &'static str,
    /// User-visible display name.
    label: &'static str,
    /// Whether this stem can act as a parent process for helper children (e.g. WebView2).
    is_parent_app: bool,
}

/// Known meeting applications and browsers, in priority order.
const MEETING_APPS: &[MeetingAppEntry] = &[
    MeetingAppEntry {
        stem: "discord",
        canonical: "discord",
        label: "Discord",
        is_parent_app: true,
    },
    MeetingAppEntry {
        stem: "discordptb",
        canonical: "discordptb",
        label: "Discord PTB",
        is_parent_app: true,
    },
    MeetingAppEntry {
        stem: "discordcanary",
        canonical: "discordcanary",
        label: "Discord Canary",
        is_parent_app: true,
    },
    MeetingAppEntry {
        stem: "ms-teams",
        canonical: "ms-teams",
        label: "Microsoft Teams",
        is_parent_app: true,
    },
    MeetingAppEntry {
        stem: "teams",
        canonical: "ms-teams",
        label: "Microsoft Teams",
        is_parent_app: true,
    },
    MeetingAppEntry {
        stem: "msedgewebview2",
        canonical: "msedgewebview2",
        label: "WebView2 (Teams / Apps)",
        is_parent_app: false,
    },
    MeetingAppEntry {
        stem: "zoom",
        canonical: "zoom",
        label: "Zoom",
        is_parent_app: true,
    },
    MeetingAppEntry {
        stem: "cpthost",
        canonical: "zoom",
        label: "Zoom",
        is_parent_app: false,
    },
    MeetingAppEntry {
        stem: "chrome",
        canonical: "chrome",
        label: CHROME_LABEL,
        is_parent_app: true,
    },
    MeetingAppEntry {
        stem: "msedge",
        canonical: "msedge",
        label: "Microsoft Edge",
        is_parent_app: true,
    },
    MeetingAppEntry {
        stem: "firefox",
        canonical: "firefox",
        label: "Firefox",
        is_parent_app: true,
    },
    MeetingAppEntry {
        stem: "brave",
        canonical: "brave",
        label: "Brave",
        is_parent_app: true,
    },
    MeetingAppEntry {
        stem: "opera",
        canonical: "opera",
        label: "Opera",
        is_parent_app: true,
    },
    MeetingAppEntry {
        stem: "slack",
        canonical: "slack",
        label: "Slack",
        is_parent_app: true,
    },
    MeetingAppEntry {
        stem: "skype",
        canonical: "skype",
        label: "Skype",
        is_parent_app: true,
    },
    MeetingAppEntry {
        stem: "skypeapp",
        canonical: "skype",
        label: "Skype",
        is_parent_app: true,
    },
    MeetingAppEntry {
        stem: "whatsapp",
        canonical: "whatsapp",
        label: "WhatsApp",
        is_parent_app: true,
    },
    MeetingAppEntry {
        stem: "whatsapp.root",
        canonical: "whatsapp",
        label: "WhatsApp",
        is_parent_app: true,
    },
    MeetingAppEntry {
        stem: "telegram",
        canonical: "telegram",
        label: "Telegram",
        is_parent_app: true,
    },
    MeetingAppEntry {
        stem: "ciscocollabhost",
        canonical: "webex",
        label: "Webex",
        is_parent_app: true,
    },
    MeetingAppEntry {
        stem: "webex",
        canonical: "webex",
        label: "Webex",
        is_parent_app: true,
    },
    MeetingAppEntry {
        stem: "webexmta",
        canonical: "webex",
        label: "Webex",
        is_parent_app: false,
    },
    MeetingAppEntry {
        stem: "atmgr",
        canonical: "webex",
        label: "Webex",
        is_parent_app: false,
    },
];

fn lookup_meeting_app(stem: &str) -> Option<&'static MeetingAppEntry> {
    MEETING_APPS.iter().find(|e| e.stem == stem)
}

/// True when `process` is a recognized meeting application or browser.
pub fn is_meeting_app(process: &str) -> bool {
    lookup_meeting_app(&app_stem(process)).is_some()
}

/// True for the process of Google Chrome (not Edge, Brave and the other Chromium browsers).
pub fn is_chrome(process: &str) -> bool {
    app_stem(process) == "chrome"
}

/// True when `process` is a Windows system audio host (`audiodg`, `svchost`, `system`).
pub fn is_system_audio_host(process: &str) -> bool {
    matches!(
        app_stem(process).as_str(),
        "audiodg" | "svchost" | "system" | "system idle process"
    )
}

/// True when a Windows audio session display name points to `AudioSrv.dll` (the Windows
/// system-sounds resource string, e.g. `@%SystemRoot%\System32\AudioSrv.Dll,-202`).
pub fn is_audiosrv_display(display_name: &str) -> bool {
    display_name
        .trim()
        .to_ascii_lowercase()
        .contains("audiosrv.dll")
}

/// True when an audio session belongs to Windows system sounds or a system audio host and
/// must not be offered as an application source.
pub fn is_system_audio_session(pid: u32, process: &str, display_name: &str) -> bool {
    pid == 0
        || process.trim().is_empty()
        || is_system_audio_host(process)
        || is_audiosrv_display(display_name)
}

/// Capitalized executable stem (`Discord.exe` -> `Discord`, `spotify.exe` -> `Spotify`),
/// used when Windows reports an indirect MUI resource string (`@...`) as the session name.
pub fn clean_stem_label(process: &str) -> String {
    let stem = app_stem(process);
    let mut chars = stem.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

/// Choose the user-visible label for an application session.
fn session_label(process: &str, display_name: &str) -> String {
    let trimmed = display_name.trim();
    if trimmed.is_empty() {
        process
            .strip_suffix(".exe")
            .or_else(|| process.strip_suffix(".EXE"))
            .unwrap_or(process)
            .to_string()
    } else if trimmed.starts_with('@') {
        clean_stem_label(process)
    } else {
        trimmed.to_string()
    }
}

/// True when `pid` has `target_pid` anywhere in its parent chain (up to 8 hops).
fn has_ancestor(
    pid: u32,
    target_pid: u32,
    lookup: &impl Fn(u32) -> Option<(String, Option<u32>)>,
) -> bool {
    let mut cur = pid;
    let mut seen = vec![pid];
    for _ in 0..8 {
        let Some((_, Some(parent))) = lookup(cur) else {
            return false;
        };
        if parent == target_pid {
            return true;
        }
        if seen.contains(&parent) {
            return false;
        }
        seen.push(parent);
        cur = parent;
    }
    false
}

/// Walk up the parent chain (up to 8 hops) to find the application stem and topmost PID of
/// `pid`. Once a known parent app is reached (either `pid` itself or the first known parent
/// ancestor of a helper like `CptHost.exe` / `msedgewebview2.exe`), only same-stem ancestors are
/// followed so one known app (e.g. Zoom launched from Chrome) is never absorbed into another.
fn resolve_source_app(
    pid: u32,
    known_parents: &[String],
    lookup: &impl Fn(u32) -> Option<(String, Option<u32>)>,
) -> Option<(String, u32)> {
    let (own_name, mut parent) = lookup(pid)?;
    let own = app_stem(&own_name);
    let mut matched_stem = known_parents.contains(&own).then(|| own.clone());
    let mut matched_top = pid;
    let mut same_name_top = pid;
    let mut same_name_ok = true;
    let mut seen = vec![pid];

    for _ in 0..8 {
        let Some(p) = parent else { break };
        if seen.contains(&p) {
            break;
        }
        seen.push(p);
        let Some((name, next)) = lookup(p) else { break };
        let stem = app_stem(&name);

        if let Some(ref target) = matched_stem {
            if &stem == target {
                matched_top = p;
            } else {
                // Stop at the boundary of the matched known app so a parent launcher
                // (e.g. Chrome/Slack) does not swallow this app.
                break;
            }
        } else if known_parents.contains(&stem) {
            matched_stem = Some(stem.clone());
            matched_top = p;
        } else if same_name_ok {
            if stem == own {
                same_name_top = p;
            } else {
                same_name_ok = false;
            }
        }
        parent = next;
    }

    Some(match matched_stem {
        Some(app) => (app, matched_top),
        None => (own, same_name_top),
    })
}

/// Group `sessions` by application. Sessions of `own_pid` (and its descendants), of the system
/// sounds (`pid == 0`, `AudioSrv.dll`, or system audio hosts) are skipped.
///
/// `lookup` gives the executable name and the parent of a process; it walks up the process tree
/// for every application so multi-process apps (Discord, Teams, Zoom, browsers, Slack, etc.)
/// resolve to their topmost parent process and group into a single source.
pub fn classify_sessions(
    sessions: &[SessionInfo],
    own_pid: u32,
    lookup: impl Fn(u32) -> Option<(String, Option<u32>)>,
) -> Vec<AppSource> {
    let keep = |s: &SessionInfo| {
        s.pid != own_pid
            && !has_ancestor(s.pid, own_pid, &lookup)
            && !is_system_audio_session(s.pid, &s.process, &s.display_name)
    };
    let known_parents: Vec<String> = MEETING_APPS
        .iter()
        .filter(|e| e.is_parent_app)
        .map(|e| e.stem.to_string())
        .collect();

    struct ResolvedSession<'a> {
        session: &'a SessionInfo,
        top_pid: u32,
        resolved_stem: String,
    }

    let mut order: Vec<String> = Vec::new();
    let mut groups: HashMap<String, Vec<ResolvedSession<'_>>> = HashMap::new();

    for s in sessions {
        if !keep(s) {
            continue;
        }
        let own_stem = app_stem(&s.process);
        let (resolved_stem, top_pid) = match resolve_source_app(s.pid, &known_parents, &lookup) {
            Some(r) => r,
            None => {
                // When the OS process table lookup is unavailable, still walk `parent_pid`
                // across sibling sessions of the same executable so child sessions don't become
                // spurious disjoint `extra_pids`.
                let mut cur = s;
                let mut seen = vec![s.pid];
                while let Some(ppid) = cur.parent_pid {
                    if seen.contains(&ppid) {
                        break;
                    }
                    if let Some(parent_sess) = sessions.iter().find(|cand| {
                        cand.pid == ppid && keep(cand) && app_stem(&cand.process) == own_stem
                    }) {
                        seen.push(ppid);
                        cur = parent_sess;
                    } else {
                        break;
                    }
                }
                (own_stem, cur.pid)
            }
        };
        let canonical = lookup_meeting_app(&resolved_stem)
            .map_or_else(|| resolved_stem.clone(), |e| e.canonical.to_string());
        if !groups.contains_key(&canonical) {
            order.push(canonical.clone());
        }
        groups.entry(canonical).or_default().push(ResolvedSession {
            session: s,
            top_pid,
            resolved_stem,
        });
    }

    let mut out = Vec::with_capacity(order.len());
    for key in order {
        let group = &groups[&key];
        let root = group
            .iter()
            .find(|x| {
                !group.iter().any(|y| {
                    Some(y.session.pid) == x.session.parent_pid
                        || Some(y.top_pid) == x.session.parent_pid
                })
            })
            .unwrap_or(&group[0]);
        let active = group
            .iter()
            .any(|x| x.session.state.eq_ignore_ascii_case("active"));
        let mut unique_pids: Vec<u32> = vec![root.top_pid];
        for item in group {
            if !unique_pids.contains(&item.top_pid) {
                unique_pids.push(item.top_pid);
            }
        }
        let extra_pids = unique_pids.split_off(1);
        let primary_pid = unique_pids[0];
        let entry = lookup_meeting_app(&root.resolved_stem).or_else(|| lookup_meeting_app(&key));

        if key == "chrome" {
            out.push(AppSource {
                pid: primary_pid,
                extra_pids,
                label: CHROME_LABEL.into(),
                active,
                kind: AppKind::Chrome,
                meeting_app: true,
            });
            continue;
        }

        let (label, meeting_app) = if let Some(entry) = entry {
            (entry.label.to_string(), true)
        } else {
            let first = group[0].session;
            let chosen_display = group
                .iter()
                .map(|x| x.session.display_name.trim())
                .find(|d| !d.is_empty() && !d.starts_with('@'))
                .unwrap_or_else(|| first.display_name.trim());
            (session_label(&first.process, chosen_display), false)
        };

        out.push(AppSource {
            pid: primary_pid,
            extra_pids,
            label,
            active,
            kind: AppKind::Application,
            meeting_app,
        });
    }

    // Prioritize recognized meeting apps at the top of the list while preserving relative order.
    out.sort_by_key(|a| !a.meeting_app);
    out
}

/// The applications with an audio session on this computer, as sources to record.
pub fn list_apps() -> crate::Result<Vec<AppSource>> {
    let sessions = crate::sessions::list_sessions()?;
    let mut sys = sysinfo::System::new();
    sys.refresh_processes(sysinfo::ProcessesToUpdate::All, true);
    let lookup = |pid: u32| {
        sys.process(sysinfo::Pid::from_u32(pid)).map(|p| {
            (
                p.name().to_string_lossy().into_owned(),
                p.parent().map(sysinfo::Pid::as_u32),
            )
        })
    };
    Ok(classify_sessions(&sessions, std::process::id(), lookup))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use crate::detect::Flow;

    fn session(pid: u32, parent: Option<u32>, process: &str, state: &str) -> SessionInfo {
        SessionInfo {
            pid,
            parent_pid: parent,
            process: process.into(),
            display_name: String::new(),
            state: state.into(),
            device: "Speakers".into(),
            volume: Some(1.0),
            muted: Some(false),
            peak: Some(0.0),
            flow: Flow::Render,
        }
    }

    /// A process table: pid -> (name, parent).
    fn table(rows: &[(u32, &str, Option<u32>)]) -> impl Fn(u32) -> Option<(String, Option<u32>)> {
        let map: HashMap<u32, (String, Option<u32>)> = rows
            .iter()
            .map(|(pid, name, parent)| (*pid, ((*name).to_string(), *parent)))
            .collect();
        move |pid| map.get(&pid).cloned()
    }

    #[test]
    fn chrome_is_one_whole_browser_source_on_its_top_process() {
        // The audio service plays; the browser process (100) and its parent explorer do not.
        let sessions = [
            session(300, Some(100), "chrome.exe", "active"),
            session(310, Some(100), "chrome.exe", "inactive"),
        ];
        let lookup = table(&[
            (300, "chrome.exe", Some(100)),
            (310, "chrome.exe", Some(100)),
            (100, "chrome.exe", Some(50)),
            (50, "explorer.exe", None),
        ]);
        let out = classify_sessions(&sessions, 1, lookup);
        assert_eq!(
            out,
            vec![AppSource {
                pid: 100,
                extra_pids: vec![],
                label: CHROME_LABEL.into(),
                active: true,
                kind: AppKind::Chrome,
                meeting_app: true,
            }]
        );
    }

    #[test]
    fn chrome_is_recognized_by_name_in_any_case_and_only_chrome() {
        assert!(is_chrome("chrome.exe"));
        assert!(is_chrome("Chrome.EXE"));
        assert!(is_chrome("chrome"));
        for other in [
            "msedge.exe",
            "brave.exe",
            "firefox.exe",
            "chromedriver.exe",
            "",
        ] {
            assert!(!is_chrome(other), "{other}");
        }
    }

    #[test]
    fn chrome_falls_back_to_the_session_top_when_the_process_is_unknown() {
        let sessions = [
            session(300, Some(100), "chrome.exe", "inactive"),
            session(100, Some(50), "chrome.exe", "inactive"),
        ];
        // No process table: the topmost of the sessions is used.
        let out = classify_sessions(&sessions, 1, |_| None);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].pid, 100);
        assert_eq!(out[0].kind, AppKind::Chrome);
        assert!(!out[0].active);
    }

    #[test]
    fn other_browsers_and_applications_stay_applications() {
        let mut discord = session(500, Some(1), "Discord.exe", "active");
        discord.display_name = "Discord".into();
        let sessions = [
            session(200, Some(10), "msedge.exe", "inactive"),
            discord,
            session(510, Some(500), "Discord.exe", "inactive"),
            session(600, Some(1), "vlc.exe", "inactive"),
        ];
        let out = classify_sessions(&sessions, 1, |_| None);
        let summary: Vec<(u32, &str, bool, AppKind)> = out
            .iter()
            .map(|s| (s.pid, s.label.as_str(), s.active, s.kind))
            .collect();
        assert_eq!(
            summary,
            vec![
                (200, "Microsoft Edge", false, AppKind::Application),
                // The helper is included through the topmost process, which is the parent.
                (500, "Discord", true, AppKind::Application),
                (600, "vlc", false, AppKind::Application),
            ]
        );
    }

    #[test]
    fn this_application_and_the_system_sounds_are_not_listed() {
        let sessions = [
            session(0, None, "", "active"),
            session(0, None, "System", "active"),
            session(42, Some(1), "blah-blah-bot.exe", "active"),
            session(7, Some(1), "vlc.exe", "inactive"),
        ];
        let out = classify_sessions(&sessions, 42, |_| None);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].pid, 7);
    }

    #[test]
    fn audiosrv_and_system_audio_hosts_are_filtered_out() {
        let mut audiosrv_on_svchost = session(1040, Some(1), "svchost.exe", "inactive");
        audiosrv_on_svchost.display_name = r"@%SystemRoot%\System32\AudioSrv.Dll,-202".into();

        let mut audiosrv_on_custom = session(1050, Some(1), "SomeHost.exe", "active");
        audiosrv_on_custom.display_name = r"@%systemroot%\system32\audiosrv.dll,-202".into();

        let audiodg = session(1060, Some(1), "audiodg.exe", "active");
        let system_proc = session(4, None, "System", "inactive");
        let pid_zero = session(0, None, "explorer.exe", "active");
        let spotify = session(2000, Some(1), "Spotify.exe", "active");

        let sessions = [
            audiosrv_on_svchost,
            audiosrv_on_custom,
            audiodg,
            system_proc,
            pid_zero,
            spotify,
        ];
        let out = classify_sessions(&sessions, 1, |_| None);
        assert_eq!(
            out,
            vec![AppSource {
                pid: 2000,
                extra_pids: vec![],
                label: "Spotify".into(),
                active: true,
                kind: AppKind::Application,
                meeting_app: false,
            }]
        );
    }

    #[test]
    fn indirect_mui_resource_names_fall_back_to_capitalized_process_stem() {
        let mut discord = session(300, Some(1), "discord.exe", "active");
        discord.display_name = r"@%ProgramFiles%\Discord\Discord.exe,-101".into();

        let mut teams = session(400, Some(1), "Teams.exe", "inactive");
        teams.display_name = r"@%ProgramFiles%\Microsoft\Teams\current\Teams.exe,-204".into();

        let mut spotify = session(500, Some(1), "spotify.exe", "active");
        spotify.display_name = r"@C:\Program Files\WindowsApps\SpotifyAB\Spotify.exe,-1".into();

        let sessions = [discord, teams, spotify];
        let out = classify_sessions(&sessions, 1, |_| None);
        let summary: Vec<(u32, &str, bool)> = out
            .iter()
            .map(|s| (s.pid, s.label.as_str(), s.active))
            .collect();
        assert_eq!(
            summary,
            vec![
                (300, "Discord", true),
                (400, "Microsoft Teams", false),
                (500, "Spotify", true),
            ]
        );
    }

    #[test]
    fn multiprocess_discord_resolves_to_topmost_parent_and_groups_into_one_source() {
        // Parent Discord.exe (1000) has no audio session; UI mute sound (2864) and WebRTC
        // voice (3456) are sibling children. Both must group into one source on PID 1000.
        let sessions = [
            session(2864, Some(1000), "Discord.exe", "inactive"),
            session(3456, Some(1000), "Discord.exe", "active"),
        ];
        let lookup = table(&[
            (2864, "Discord.exe", Some(1000)),
            (3456, "Discord.exe", Some(1000)),
            (1000, "Discord.exe", Some(50)),
            (50, "explorer.exe", None),
        ]);
        let out = classify_sessions(&sessions, 1, lookup);
        assert_eq!(
            out,
            vec![AppSource {
                pid: 1000,
                extra_pids: vec![],
                label: "Discord".into(),
                active: true,
                kind: AppKind::Application,
                meeting_app: true,
            }]
        );
    }

    #[test]
    fn teams_webview2_and_zoom_cpthost_resolve_to_parent_meeting_app() {
        let sessions = [
            session(900, Some(1), "Spotify.exe", "active"),
            session(2100, Some(2000), "msedgewebview2.exe", "active"),
            session(3100, Some(3000), "CptHost.exe", "active"),
            session(4100, Some(4000), "msedge.exe", "active"),
            session(5100, Some(5000), "slack.exe", "inactive"),
        ];
        let lookup = table(&[
            (900, "Spotify.exe", Some(50)),
            (2100, "msedgewebview2.exe", Some(2000)),
            (2000, "ms-teams.exe", Some(50)),
            (3100, "CptHost.exe", Some(3000)),
            (3000, "Zoom.exe", Some(50)),
            (4100, "msedge.exe", Some(4000)),
            (4000, "msedge.exe", Some(50)),
            (5100, "slack.exe", Some(5000)),
            (5000, "slack.exe", Some(50)),
            (50, "explorer.exe", None),
        ]);
        let out = classify_sessions(&sessions, 1, lookup);
        let summary: Vec<(u32, &str, bool)> = out
            .iter()
            .map(|s| (s.pid, s.label.as_str(), s.meeting_app))
            .collect();
        assert_eq!(
            summary,
            vec![
                (2000, "Microsoft Teams", true),
                (3000, "Zoom", true),
                (4000, "Microsoft Edge", true),
                (5000, "Slack", true),
                (900, "Spotify", false),
            ]
        );
    }

    #[test]
    fn own_pid_descendants_are_excluded_from_source_list() {
        let sessions = [
            session(99, Some(42), "msedgewebview2.exe", "active"),
            session(100, Some(99), "msedgewebview2.exe", "active"),
            session(500, Some(50), "Discord.exe", "active"),
        ];
        let lookup = table(&[
            (42, "blah-blah-bot.exe", Some(50)),
            (99, "msedgewebview2.exe", Some(42)),
            (100, "msedgewebview2.exe", Some(99)),
            (500, "Discord.exe", Some(50)),
            (50, "explorer.exe", None),
        ]);
        let out = classify_sessions(&sessions, 42, lookup);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].pid, 500);
    }

    #[test]
    fn disjoint_process_trees_of_same_app_collect_all_root_pids() {
        let sessions = [
            session(1001, Some(1000), "Discord.exe", "inactive"),
            session(2001, Some(2000), "Discord.exe", "active"),
            session(300, Some(50), "msedgewebview2.exe", "active"),
        ];
        let lookup = table(&[
            (1001, "Discord.exe", Some(1000)),
            (1000, "Discord.exe", Some(50)),
            (2001, "Discord.exe", Some(2000)),
            (2000, "Discord.exe", Some(50)),
            (300, "msedgewebview2.exe", Some(50)),
            (50, "explorer.exe", None),
        ]);
        let out = classify_sessions(&sessions, 1, lookup);
        assert_eq!(
            out,
            vec![
                AppSource {
                    pid: 1000,
                    extra_pids: vec![2000],
                    label: "Discord".into(),
                    active: true,
                    kind: AppKind::Application,
                    meeting_app: true,
                },
                AppSource {
                    pid: 300,
                    extra_pids: vec![],
                    label: "WebView2 (Teams / Apps)".into(),
                    active: true,
                    kind: AppKind::Application,
                    meeting_app: true,
                },
            ]
        );
    }

    #[test]
    fn zoom_launched_by_chrome_is_not_absorbed_into_chrome() {
        let sessions = [
            session(300, Some(100), "chrome.exe", "inactive"),
            session(510, Some(500), "CptHost.exe", "active"),
        ];
        let lookup = table(&[
            (300, "chrome.exe", Some(100)),
            (100, "chrome.exe", Some(50)),
            (510, "CptHost.exe", Some(500)),
            (500, "Zoom.exe", Some(100)),
            (50, "explorer.exe", None),
        ]);
        let out = classify_sessions(&sessions, 1, lookup);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].pid, 100);
        assert_eq!(out[0].label, CHROME_LABEL);
        assert_eq!(out[1].pid, 500);
        assert_eq!(out[1].label, "Zoom");
        assert_eq!(out[1].extra_pids, Vec::<u32>::new());
    }

    #[test]
    fn child_session_with_parent_in_sessions_is_not_added_to_extra_pids_when_lookup_is_none() {
        let sessions = [
            session(510, Some(500), "Discord.exe", "active"),
            session(500, Some(50), "Discord.exe", "inactive"),
        ];
        let out = classify_sessions(&sessions, 1, |_| None);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].pid, 500);
        assert_eq!(out[0].extra_pids, Vec::<u32>::new());
    }
}
