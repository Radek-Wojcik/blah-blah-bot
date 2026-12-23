//! The Discord publisher: a short message per meeting, posted through a webhook.
//!
//! The pieces, in the order they run:
//!
//! 1. [`render_text`] renders the per-target template (the built-in short one, or the cycle
//!    template named in `targets.discord.template`) with the `Chat` variant. An assignee whose
//!    participant has a Discord user or role id is written as a real mention; mention syntax in
//!    text from the model or the transcript is defused, and `@everyone` / `@here` are
//!    neutralised as in every report.
//! 2. [`build_plan`] splits the text into messages of at most 2000 characters (at a line, then
//!    at a word, then anywhere), chunks embeds by 10 and attaches screenshots in batches of at
//!    most 10 files and [`MAX_BATCH_BYTES`], each message with its own `allowed_mentions`
//!    that lists only user and role ids from `cycle.yaml` that the message actually contains.
//! 3. [`send_messages`] posts them one by one (`?wait=true`), as JSON or as a hand-built
//!    `multipart/form-data` body when there are files. A message that is rate limited with a
//!    short wait is retried in place; a longer wait, or any other failure, is returned with
//!    the number of messages already sent, so the outbox can resume from there.
//!
//! # Limits
//!
//! Content is counted in UTF-16 units, which is never less than the number of characters, so
//! a message is never over the limit however Discord counts. The documented limits are 2000
//! characters of content, 10 embeds and 10 attachments per message. Discord's developer
//! documentation gives 20 MiB per uploaded file for all users and no limit for a whole
//! message; reports about webhook uploads disagree, so the publisher stays conservative and
//! sends at most [`MAX_BATCH_BYTES`] (8 MiB) of files per message and skips a single file
//! over that size, with a note in the message.
//!
//! A request that times out after Discord stored the message cannot be told from one that
//! never arrived, and a webhook has no idempotency key, so a retry after such a failure can
//! post a message twice. This is rare and harmless, and cheaper than losing a message.

use std::collections::HashMap;
use std::time::Duration;

use cycle_store::{
    defuse_discord_mentions, is_discord_id, item_line_with, neutralise_mentions, render, Draft,
    Item, ItemType, Language, Participant, RenderOptions, ValidationIssue, Variant,
    SHORT_TEMPLATE_TEXT,
};
use serde_json::{json, Value};
use store::Failure;

use crate::http::{ErrorKind, HttpClient, HttpError, Method, Request, Response};
use crate::webhook::Webhook;

/// Most UTF-16 units of content in one message.
pub const MAX_CONTENT_UNITS: usize = 2000;
/// Most embeds in one message.
pub const MAX_EMBEDS: usize = 10;
/// Most attachments in one message.
pub const MAX_FILES: usize = 10;
/// Most bytes of attachments the publisher puts in one message (conservative, see the module
/// documentation).
pub const MAX_BATCH_BYTES: usize = 8 * 1024 * 1024;
/// Most messages that carry attachments; the rest is left to the full report.
pub const MAX_ATTACHMENT_MESSAGES: usize = 3;
/// Most user ids and most role ids in one `allowed_mentions`.
pub const MAX_ALLOWED_IDS: usize = 100;
/// `SUPPRESS_EMBEDS`: links in the message do not unfurl.
const FLAG_SUPPRESS_EMBEDS: u64 = 1 << 2;

// ----- text ------------------------------------------------------------------------------

/// What to render for one meeting.
pub struct TextSpec<'a> {
    pub draft: &'a Draft,
    pub participants: &'a [Participant],
    /// The detected people `{participants}` lists, as in the published report; empty keeps the
    /// names of `participants`. Mentions always use `participants`.
    pub header_people: &'a [String],
    /// Body of the cycle template named in `targets.discord.template`; `None` for the
    /// built-in short template.
    pub template_body: Option<&'a str>,
    pub title: &'a str,
    /// Address of the published report, for `{report_link}`.
    pub report_link: &'a str,
    /// Lines that link the issues made from the meeting (`Issues:` and a list), already safe
    /// to post; empty when there are none. They follow the template.
    pub issue_links: &'a str,
    /// Whether `report.md` is actually attached to the Discord message(s); controls whether a
    /// relative `[Full report](...)` link becomes `"Full report attached."` or plain `"Full report"`.
    pub report_attached: bool,
}

/// Shown where the short message was cut.
const SHORTENED_NOTE: &str = "_(shortened, the rest is in the full report)_";
/// Starts the paragraph of the built-in template that links the report.
const REPORT_LINK_PARAGRAPH: &str = "[Full report](";
/// Plain-text footer used when no remote URL is available and the report is attached instead.
pub const REPORT_ATTACHED_NOTE: &str = "Full report attached.";

/// Whether `url` is an absolute `http://` or `https://` URL usable as a Discord link.
pub fn is_absolute_http_url(url: &str) -> bool {
    let trimmed = url.trim();
    trimmed.starts_with("https://") || trimmed.starts_with("http://")
}

/// Replaces relative or empty Markdown links `[label](target)` so Discord never displays raw
/// relative paths like `[Full report](report.md)`. Absolute `http://`/`https://` links are
/// kept intact. Balanced parentheses inside `target` (e.g. `report(1).md`) are handled.
fn sanitize_relative_links(text: &str, report_attached: bool) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open_bracket) = rest.find('[') {
        out.push_str(&rest[..open_bracket]);
        let after_bracket = &rest[open_bracket + 1..];
        let Some(close_bracket) = after_bracket.find("](") else {
            out.push('[');
            rest = after_bracket;
            continue;
        };
        let label = &after_bracket[..close_bracket];
        if label.contains('\n') || label.contains('[') || label.contains(']') {
            out.push('[');
            rest = after_bracket;
            continue;
        }
        let after_paren = &after_bracket[close_bracket + 2..];
        let mut depth = 0usize;
        let mut close_paren = None;
        for (idx, ch) in after_paren.char_indices() {
            match ch {
                '\n' => break,
                '(' => depth += 1,
                ')' => {
                    if depth == 0 {
                        close_paren = Some(idx);
                        break;
                    }
                    depth -= 1;
                }
                _ => {}
            }
        }
        let Some(close_paren) = close_paren else {
            out.push('[');
            rest = after_bracket;
            continue;
        };
        let target = &after_paren[..close_paren];
        if is_absolute_http_url(target) {
            out.push_str(
                &rest[open_bracket..open_bracket + 1 + close_bracket + 2 + close_paren + 1],
            );
        } else if label.trim().eq_ignore_ascii_case("Full report") && report_attached {
            out.push_str(REPORT_ATTACHED_NOTE);
        } else {
            out.push_str(label);
        }
        rest = &after_paren[close_paren + 1..];
    }
    out.push_str(rest);
    out
}

/// The text of the message, before it is split.
///
/// The built-in short template is meant to be **one short message**: the summary, the
/// decisions and tasks, the link to the full report (and the issue links). When a long meeting
/// makes that more than one message holds, the lists are cut at a line, a note says so, and
/// the link and as many issue links as fit stay at the end: the full report is on GitHub. A
/// template of the cycle is the cycle's own choice and is not cut here; it is split into
/// messages instead (see [`build_plan`]).
pub fn render_text(spec: &TextSpec<'_>) -> Result<String, Vec<ValidationIssue>> {
    let report_link = if is_absolute_http_url(spec.report_link) {
        spec.report_link.trim().to_string()
    } else {
        String::new()
    };
    let opts = RenderOptions {
        title: spec.title.to_string(),
        variant: Variant::Chat,
        report_link,
        discord_mentions: true,
        header_people: (!spec.header_people.is_empty()).then(|| spec.header_people.to_vec()),
        ..RenderOptions::default()
    };
    let rendered = render(
        spec.draft,
        spec.participants,
        spec.template_body.unwrap_or(SHORT_TEMPLATE_TEXT),
        &opts,
    )?;
    let mut text = sanitize_relative_links(&rendered, spec.report_attached);
    let links = spec.issue_links.trim();
    if !links.is_empty() {
        text = format!("{}\n\n{links}", text.trim_end());
    }
    if spec.template_body.is_none() {
        text = fit_in_one_message(&text, MAX_CONTENT_UNITS);
    }
    Ok(text)
}

/// Reference to a GitHub issue associated with a task item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueRef {
    pub number: u64,
    pub url: String,
}

/// Inputs for rendering a concise Discord update changelog.
pub struct UpdateChangelogSpec<'a> {
    pub baseline: &'a Draft,
    pub current: &'a Draft,
    pub participants: &'a [Participant],
    pub title: &'a str,
    pub meeting_line: &'a str,
    /// Map of task `item_id` -> issue reference from `Done` `CreateIssue` outbox ops.
    pub item_issues: &'a HashMap<String, IssueRef>,
    /// Whether `report.md` changed relative to the last delivered Discord state.
    pub report_changed: bool,
    /// URL of the updated (or original) report, if available.
    pub report_link: &'a str,
}

fn format_issue_ref(issue: &IssueRef) -> String {
    let url = issue.url.trim();
    if is_absolute_http_url(url) {
        format!("[#{}]({url})", issue.number)
    } else {
        format!("#{}", issue.number)
    }
}

/// Untrusted text (title, summary, date) as one plain line: whitespace and line breaks are
/// collapsed, `**` cannot open or close bold, relative links are reduced to their label, and
/// mentions are defused.
fn safe_inline(text: &str) -> String {
    let one_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let plain = sanitize_relative_links(&one_line, false).replace("**", "");
    neutralise_mentions(&defuse_discord_mentions(&plain))
}

/// A task line with relative Markdown links reduced to their labels (as in [`render_text`]).
fn task_line(item: &Item, participants: &[Participant], opts: &RenderOptions) -> String {
    sanitize_relative_links(&item_line_with(item, participants, opts), false)
}

/// Renders a concise, structured changelog for a Discord meeting update (`discord-update:<seq>`).
///
/// The output is NOT truncated through [`fit_in_one_message`]; callers pass it to [`build_plan`]
/// so Discord messages split cleanly at [`MAX_CONTENT_UNITS`] UTF-16 units without dropping
/// newly added or changed tasks.
pub fn render_update_changelog(spec: &UpdateChangelogSpec<'_>) -> String {
    let pl = spec.current.language == Language::Pl;
    let delta = crate::update::diff(spec.baseline, "", spec.current, "");
    let item_opts = RenderOptions {
        variant: Variant::Chat,
        discord_mentions: true,
        ..RenderOptions::default()
    };

    let safe_title = safe_inline(spec.title);
    let safe_mline = safe_inline(spec.meeting_line);
    let mut sections: Vec<String> = vec![format!("**{safe_title}**\n{safe_mline}")];

    let current_tasks: HashMap<&str, &Item> = spec
        .current
        .items
        .iter()
        .filter(|i| i.item_type == ItemType::Task)
        .map(|i| (i.id.as_str(), i))
        .collect();
    let baseline_tasks: HashMap<&str, &Item> = spec
        .baseline
        .items
        .iter()
        .filter(|i| i.item_type == ItemType::Task)
        .map(|i| (i.id.as_str(), i))
        .collect();

    if !delta.tasks_added.is_empty() {
        let heading = if pl {
            "**Dodane zadania**"
        } else {
            "**Added tasks**"
        };
        let mut lines = vec![heading.to_string()];
        for id in &delta.tasks_added {
            if let Some(item) = current_tasks.get(id.as_str()) {
                let mut line = task_line(item, spec.participants, &item_opts);
                if let Some(issue) = spec.item_issues.get(id) {
                    line.push(' ');
                    line.push_str(&format_issue_ref(issue));
                }
                lines.push(line);
            }
        }
        sections.push(lines.join("\n"));
    }

    if !delta.tasks_changed.is_empty() {
        let heading = if pl {
            "**Zaktualizowane zadania**"
        } else {
            "**Updated tasks**"
        };
        let mut lines = vec![heading.to_string()];
        for id in &delta.tasks_changed {
            if let Some(item) = current_tasks.get(id.as_str()) {
                let mut line = task_line(item, spec.participants, &item_opts);
                if let Some(issue) = spec.item_issues.get(id) {
                    line.push(' ');
                    line.push_str(&format_issue_ref(issue));
                }
                lines.push(line);
            }
        }
        sections.push(lines.join("\n"));
    }

    if !delta.tasks_removed.is_empty() {
        let heading = if pl {
            "**Usunięte zadania**"
        } else {
            "**Removed tasks**"
        };
        let mut lines = vec![heading.to_string()];
        for id in &delta.tasks_removed {
            if let Some(item) = baseline_tasks.get(id.as_str()) {
                let mut line = task_line(item, spec.participants, &item_opts);
                if let Some(issue) = spec.item_issues.get(id) {
                    let link = format_issue_ref(issue);
                    if pl {
                        line.push_str(&format!(
                            " (zgłoszenie {link} pozostaje otwarte na GitHubie)"
                        ));
                    } else {
                        line.push_str(&format!(" (issue {link} stays open on GitHub)"));
                    }
                }
                lines.push(line);
            }
        }
        sections.push(lines.join("\n"));
    }

    let mut other_lines: Vec<String> = Vec::new();
    if delta.other_changed {
        if spec.baseline.date != spec.current.date {
            let old_date = safe_inline(&spec.baseline.date);
            let new_date = safe_inline(&spec.current.date);
            other_lines.push(if pl {
                format!("- Zmieniono datę: {old_date} -> {new_date}")
            } else {
                format!("- Date changed: {old_date} -> {new_date}")
            });
        }
        if spec.baseline.short_title != spec.current.short_title {
            let new_title = spec
                .current
                .short_title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            other_lines.push(match new_title {
                Some(t) => {
                    let safe_t = safe_inline(t);
                    if pl {
                        format!("- Zaktualizowano tytuł: {safe_t}")
                    } else {
                        format!("- Title updated: {safe_t}")
                    }
                }
                None => {
                    if pl {
                        "- Usunięto tytuł".to_string()
                    } else {
                        "- Title cleared".to_string()
                    }
                }
            });
        }
        if spec.baseline.summary != spec.current.summary {
            let summary = spec.current.summary.trim();
            other_lines.push(if summary.is_empty() {
                if pl {
                    "- Usunięto podsumowanie".to_string()
                } else {
                    "- Summary cleared".to_string()
                }
            } else {
                let safe_s = safe_inline(summary);
                if pl {
                    format!("- Podsumowanie: {safe_s}")
                } else {
                    format!("- Summary: {safe_s}")
                }
            });
        }
        for (kind, en_label, pl_label) in [
            (
                ItemType::Decision,
                "Decisions updated",
                "Zaktualizowano decyzje",
            ),
            (
                ItemType::Topic,
                "Open topics updated",
                "Zaktualizowano otwarte tematy",
            ),
            (ItemType::Note, "Notes updated", "Zaktualizowano notatki"),
            (ItemType::Idea, "Ideas updated", "Zaktualizowano pomysły"),
            (
                ItemType::Budget,
                "Budgets updated",
                "Zaktualizowano budżety",
            ),
        ] {
            if crate::update::items_of_type_changed(spec.baseline, spec.current, kind) {
                other_lines.push(format!("- {}", if pl { pl_label } else { en_label }));
            }
        }
        if spec.baseline.sections != spec.current.sections
            || spec.baseline.mode != spec.current.mode
        {
            other_lines.push(if pl {
                "- Zaktualizowano sekcje".to_string()
            } else {
                "- Sections updated".to_string()
            });
        }
        if other_lines.is_empty() {
            // Only the order of the items, or who or when of a note, changed.
            other_lines.push(if pl {
                "- Zmieniono kolejność lub szczegóły pozycji".to_string()
            } else {
                "- Items reordered or edited".to_string()
            });
        }
    }

    let report_line = if pl {
        "Zaktualizowano treść raportu"
    } else {
        "Report text updated"
    };
    // A report edit alone is a sentence of its own; next to other changes it is a bullet.
    let report_alone = spec.report_changed && other_lines.is_empty() && sections.len() == 1;
    if spec.report_changed && !report_alone {
        other_lines.push(format!("- {report_line}"));
    }
    if !other_lines.is_empty() {
        let heading = if pl {
            "**Inne zmiany**"
        } else {
            "**Other changes**"
        };
        let mut block = vec![heading.to_string()];
        block.extend(other_lines);
        sections.push(block.join("\n"));
    }

    if sections.len() == 1 {
        sections.push(if report_alone {
            format!("{report_line}.")
        } else if pl {
            "Spotkanie zostało zaktualizowane.".to_string()
        } else {
            "Meeting updated.".to_string()
        });
    }

    if is_absolute_http_url(spec.report_link) {
        let label = if pl {
            "Zaktualizowany raport"
        } else {
            "Updated report"
        };
        sections.push(format!("[{label}]({})", spec.report_link.trim()));
    }

    sections.join("\n\n")
}

/// `text` cut to one message of at most `limit` units: see [`render_text`]. Text that fits,
/// or that has no report link paragraph to keep, is returned as it is.
pub fn fit_in_one_message(text: &str, limit: usize) -> String {
    if content_units(text) <= limit {
        return text.to_string();
    }
    let Some(at) = text
        .rfind(&format!("\n\n{REPORT_LINK_PARAGRAPH}"))
        .or_else(|| text.rfind(&format!("\n\n{REPORT_ATTACHED_NOTE}")))
    else {
        return text.to_string();
    };
    let head = &text[..at];
    let tail = &text[at + 2..];
    // The link is kept; the issue links take at most half of the message, a line at a time.
    let half = limit / 2;
    let mut tail_lines = tail.lines();
    let link = tail_lines.next().unwrap_or_default();
    if content_units(link) > half {
        return text.to_string();
    }
    let mut kept_tail = link.to_string();
    let rest: Vec<&str> = tail_lines.collect();
    let mut taken = 0;
    for line in &rest {
        // A line, its break and room for the "and N more" line that may follow.
        if content_units(&kept_tail) + 1 + content_units(line) + 40 > half {
            break;
        }
        kept_tail.push('\n');
        kept_tail.push_str(line);
        taken += 1;
    }
    if taken < rest.len() {
        let more = rest
            .iter()
            .skip(taken)
            .filter(|l| l.starts_with("- "))
            .count();
        kept_tail.push_str(&format!("\n- and {more} more in the full report"));
    }
    let budget = limit
        .saturating_sub(content_units(&kept_tail))
        .saturating_sub(content_units(SHORTENED_NOTE))
        .saturating_sub(4);
    let mut cut = split_content(head, budget.max(2))
        .into_iter()
        .next()
        .unwrap_or_default();
    // A heading without the lines under it says nothing.
    while let Some((before, last)) = cut.rsplit_once('\n') {
        if last.trim().is_empty() || last.starts_with('#') {
            cut = before.trim_end().to_string();
        } else {
            break;
        }
    }
    let fitted = format!("{cut}\n{SHORTENED_NOTE}\n\n{kept_tail}");
    if content_units(&fitted) <= limit {
        fitted
    } else {
        text.to_string()
    }
}

/// Length of `text` as Discord could count it: UTF-16 units.
pub fn content_units(text: &str) -> usize {
    text.encode_utf16().count()
}

/// Splits `text` into pieces of at most `limit` UTF-16 units. A piece ends at the last line
/// break that fits, else at the last space, else at the limit (never inside a mention such as
/// `<@123>`). The break that was cut at is dropped; pieces that are only whitespace are left
/// out, so no piece is empty.
pub fn split_content(text: &str, limit: usize) -> Vec<String> {
    let limit = limit.max(2);
    let mut pieces = Vec::new();
    let mut rest = text.trim_matches(|c: char| c == '\n' || c == '\r');
    while content_units(rest) > limit {
        // The longest prefix that fits.
        let mut units = 0;
        let mut end = 0;
        for (i, c) in rest.char_indices() {
            let next = units + c.len_utf16();
            if next > limit {
                break;
            }
            units = next;
            end = i + c.len_utf8();
        }
        let window = &rest[..end];
        let next = rest[end..].chars().next();
        let (cut, skip) = if let Some(i) = window.rfind('\n').filter(|&i| i > 0) {
            // A section heading (`**Added tasks**`) stays with the lines under it.
            (before_trailing_heading(window, i), 1)
        } else if let Some((i, c)) = window
            .char_indices()
            .rev()
            .find(|(i, c)| *i > 0 && c.is_whitespace())
        {
            let at = before_open_link(window, i);
            (at, if at == i { c.len_utf8() } else { 0 })
        } else {
            (before_open_link(window, hard_cut(window, next)), 0)
        };
        let piece = rest[..cut].trim_end();
        if !piece.trim().is_empty() {
            pieces.push(piece.to_string());
        }
        rest = rest[cut + skip..].trim_start_matches(['\n', '\r']);
    }
    if !rest.trim().is_empty() {
        pieces.push(rest.trim_end().to_string());
    }
    pieces
}

/// `cut` (the index of a line break in `window`), moved before the last line of the piece when
/// that line is a bold section heading and there is something before it.
fn before_trailing_heading(window: &str, cut: usize) -> usize {
    let piece = &window[..cut];
    let start = piece.rfind('\n').map_or(0, |i| i + 1);
    let last = piece[start..].trim();
    if start > 0 && last.len() > 4 && last.starts_with("**") && last.ends_with("**") {
        start - 1
    } else {
        cut
    }
}

/// `cut` moved before a Markdown link `[label](url)` that the cut would split in two, when
/// there is something before it.
fn before_open_link(window: &str, cut: usize) -> usize {
    let piece = &window[..cut];
    let Some(open) = piece.rfind('[') else {
        return cut;
    };
    let tail = &piece[open..];
    let closed = tail.find("](").is_some_and(|i| tail[i..].contains(')'));
    if open > 0 && !closed && tail.len() <= 300 && !tail.contains('\n') {
        open
    } else {
        cut
    }
}

fn is_extending(c: char) -> bool {
    matches!(c,
        '\u{200D}' | '\u{FE00}'..='\u{FE0F}' | '\u{0300}'..='\u{036F}'
        | '\u{20D0}'..='\u{20FF}' | '\u{1F3FB}'..='\u{1F3FF}' | '\u{E0020}'..='\u{E007F}')
}

fn is_regional_indicator(c: char) -> bool {
    ('\u{1F1E6}'..='\u{1F1FF}').contains(&c)
}

/// Where to cut a window that has no line break and no space: at its end, or before a mention
/// (`<@...`) that would be cut in two, and never inside one emoji or letter with its marks
/// (a joiner sequence, a variation selector, a skin tone, a combining mark, a flag).
/// `next` is the character after the window.
fn hard_cut(window: &str, next: Option<char>) -> usize {
    let mut end = window.len();
    if let Some(open) = window.rfind('<') {
        let tail = &window[open..];
        if open > 0 && tail.len() <= 30 && !tail.contains('>') {
            end = open;
        }
    }
    while end > 0 {
        let Some(prev) = window[..end].chars().next_back() else {
            break;
        };
        let after = if end == window.len() {
            next
        } else {
            window[end..].chars().next()
        };
        let flags = window[..end]
            .chars()
            .rev()
            .take_while(|c| is_regional_indicator(*c))
            .count();
        let inside = after.is_some_and(is_extending)
            || prev == '\u{200D}'
            || (after.is_some_and(is_regional_indicator) && flags % 2 == 1);
        if !inside {
            return end;
        }
        end -= prev.len_utf8();
    }
    window.len()
}

// ----- mentions --------------------------------------------------------------------------

/// The mentions (`<@id>`, `<@!id>`, `<@&id>`) in a text: users and roles, in order, without
/// repetition.
fn mentions_in(text: &str) -> (Vec<String>, Vec<String>) {
    let mut users: Vec<String> = Vec::new();
    let mut roles: Vec<String> = Vec::new();
    let mut rest = text;
    while let Some(open) = rest.find("<@") {
        rest = &rest[open + 2..];
        let (is_role, body) = match rest.strip_prefix('&') {
            Some(b) => (true, b),
            None => (false, rest.strip_prefix('!').unwrap_or(rest)),
        };
        let digits = body.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 || body.as_bytes().get(digits) != Some(&b'>') {
            continue;
        }
        let id = &body[..digits];
        let list = if is_role { &mut roles } else { &mut users };
        if !list.iter().any(|x| x == id) {
            list.push(id.to_string());
        }
    }
    (users, roles)
}

/// The `allowed_mentions` of a message: nothing is parsed from the text, and only the user and
/// role ids that `cycle.yaml` gives to a participant and that the content contains may notify
/// anybody. `@everyone` and `@here` can never be allowed: `parse` is always empty.
pub fn allowed_mentions(content: &str, participants: &[Participant]) -> Value {
    let (users, roles) = mentions_in(content);
    let known = |id: &String, pick: fn(&cycle_store::DiscordRef) -> Option<&str>| {
        is_discord_id(id)
            && participants
                .iter()
                .filter_map(|p| p.discord.as_ref())
                .any(|d| pick(d) == Some(id.as_str()))
    };
    let users: Vec<&String> = users
        .iter()
        .filter(|id| known(id, |d| d.user_id.as_deref()))
        .take(MAX_ALLOWED_IDS)
        .collect();
    let roles: Vec<&String> = roles
        .iter()
        .filter(|id| known(id, |d| d.role_id.as_deref()))
        .take(MAX_ALLOWED_IDS)
        .collect();
    let mut value = json!({"parse": []});
    if !users.is_empty() {
        value["users"] = json!(users);
    }
    if !roles.is_empty() {
        value["roles"] = json!(roles);
    }
    value
}

// ----- attachments -----------------------------------------------------------------------

/// A file to attach, a screenshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attachment {
    pub filename: String,
    pub bytes: Vec<u8>,
}

impl Attachment {
    /// The file name is reduced to ASCII letters, digits, `.`, `-` and `_`, so it cannot
    /// break the multipart headers.
    pub fn new(filename: &str, bytes: Vec<u8>) -> Self {
        Self {
            filename: sanitize_filename(filename),
            bytes,
        }
    }

    fn content_type(&self) -> &'static str {
        let ext = self
            .filename
            .rsplit_once('.')
            .map(|(_, e)| e.to_ascii_lowercase());
        match ext.as_deref() {
            Some("png") => "image/png",
            Some("jpg" | "jpeg") => "image/jpeg",
            Some("gif") => "image/gif",
            Some("webp") => "image/webp",
            Some("md" | "markdown") => "text/markdown; charset=utf-8",
            _ => "application/octet-stream",
        }
    }
}

fn sanitize_filename(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let clean: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let clean = clean.trim_start_matches('.');
    if clean.is_empty() {
        "file".to_string()
    } else {
        clean.to_string()
    }
}

/// Why a file is not attached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipReason {
    /// Larger than [`MAX_BATCH_BYTES`] on its own.
    TooLarge,
    Empty,
    /// More than [`MAX_ATTACHMENT_MESSAGES`] messages of files would be needed.
    TooMany,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedFile {
    pub filename: String,
    pub reason: SkipReason,
}

/// Groups files, in order, into batches of at most [`MAX_FILES`] files and
/// [`MAX_BATCH_BYTES`] bytes, at most [`MAX_ATTACHMENT_MESSAGES`] batches. A file that is
/// empty or alone over the byte limit is skipped, and so is everything that does not fit in
/// the last batch.
pub fn plan_attachments(files: Vec<Attachment>) -> (Vec<Vec<Attachment>>, Vec<SkippedFile>) {
    let mut batches: Vec<Vec<Attachment>> = Vec::new();
    let mut skipped = Vec::new();
    let mut bytes = 0usize;
    let skip = |f: &Attachment, reason| SkippedFile {
        filename: f.filename.clone(),
        reason,
    };
    for file in files {
        if file.bytes.is_empty() {
            skipped.push(skip(&file, SkipReason::Empty));
            continue;
        }
        if file.bytes.len() > MAX_BATCH_BYTES {
            skipped.push(skip(&file, SkipReason::TooLarge));
            continue;
        }
        let fits = batches
            .last()
            .is_some_and(|b| b.len() < MAX_FILES && bytes + file.bytes.len() <= MAX_BATCH_BYTES);
        if !fits {
            if batches.len() == MAX_ATTACHMENT_MESSAGES {
                skipped.push(skip(&file, SkipReason::TooMany));
                continue;
            }
            batches.push(Vec::new());
            bytes = 0;
        }
        bytes += file.bytes.len();
        if let Some(batch) = batches.last_mut() {
            batch.push(file);
        }
    }
    (batches, skipped)
}

/// A line for the end of the message when screenshots were left out.
fn skipped_note(skipped: &[SkippedFile]) -> Option<String> {
    if skipped.is_empty() {
        return None;
    }
    let n = skipped.len();
    let what = if n == 1 { "screenshot" } else { "screenshots" };
    Some(format!(
        "_{n} {what} not attached (too large or too many), see the full report._"
    ))
}

// ----- messages --------------------------------------------------------------------------

/// One message to post.
#[derive(Debug, Clone, PartialEq)]
pub struct OutMessage {
    pub content: String,
    pub allowed_mentions: Value,
    pub embeds: Vec<Value>,
    pub files: Vec<Attachment>,
}

impl OutMessage {
    /// The JSON of the message; with files it is the `payload_json` part.
    pub fn payload(&self) -> Value {
        let mut payload = json!({
            "allowed_mentions": self.allowed_mentions,
            "flags": FLAG_SUPPRESS_EMBEDS,
        });
        if !self.content.is_empty() {
            payload["content"] = json!(self.content);
        }
        if !self.embeds.is_empty() {
            payload["embeds"] = json!(self.embeds);
        }
        if !self.files.is_empty() {
            payload["attachments"] = self
                .files
                .iter()
                .enumerate()
                .map(|(i, f)| json!({"id": i, "filename": f.filename}))
                .collect::<Vec<_>>()
                .into();
        }
        payload
    }
}

/// The title of the Discord message of a meeting: `Spotkanie <cycle> <date>` or
/// `Meeting <cycle> <date>`, by the language of the draft.
pub fn meeting_title(draft: &Draft) -> String {
    let word = match draft.language {
        cycle_store::Language::Pl => "Spotkanie",
        cycle_store::Language::En => "Meeting",
    };
    format!("{word} {} {}", draft.cycle, draft.date)
}

/// The messages that a post of the meeting consists of, shared by the real post and the
/// preview so both show the same thing. Without `thread` (a webhook, or a bot without a
/// thread) the text, with the issue links after it, is split into messages and the files
/// follow. With `thread` (a bot) the summary comes first without the issue links, and the
/// issue links and the files follow in the thread. The second value is the number of files
/// that were left out.
pub fn meeting_messages(
    spec: &TextSpec<'_>,
    thread: bool,
    files: Vec<Attachment>,
) -> Result<(Vec<OutMessage>, usize), Vec<ValidationIssue>> {
    if !thread {
        let text = render_text(spec)?;
        let plan = build_plan(&text, Vec::new(), files, spec.participants);
        return Ok((plan.messages, plan.skipped.len()));
    }
    let summary_text = render_text(&TextSpec {
        draft: spec.draft,
        participants: spec.participants,
        header_people: spec.header_people,
        template_body: spec.template_body,
        title: spec.title,
        report_link: spec.report_link,
        issue_links: "",
        report_attached: spec.report_attached,
    })?;
    let summary_plan = build_plan(&summary_text, Vec::new(), Vec::new(), spec.participants);
    let thread_plan = build_plan(spec.issue_links, Vec::new(), files, spec.participants);
    let mut messages = summary_plan.messages;
    if messages.is_empty() {
        messages.push(OutMessage {
            content: spec.title.to_string(),
            allowed_mentions: json!({"parse": []}),
            embeds: Vec::new(),
            files: Vec::new(),
        });
    }
    messages.extend(thread_plan.messages);
    Ok((messages, thread_plan.skipped.len()))
}

/// Everything to post for a meeting, in order, and the files that were left out.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub messages: Vec<OutMessage>,
    pub skipped: Vec<SkippedFile>,
}

/// Splits a text, embeds and files into messages that respect the limits. The result depends
/// only on the arguments, so a retry rebuilds the same messages and can resume by count.
///
/// Text pieces come first and carry the embeds (10 per message, after the pieces if there are
/// more embeds than pieces); the files follow in messages of their own, captioned
/// `Screenshots 1/2`. Every message has its own `allowed_mentions`.
pub fn build_plan(
    text: &str,
    embeds: Vec<Value>,
    files: Vec<Attachment>,
    participants: &[Participant],
) -> Plan {
    let (batches, skipped) = plan_attachments(files);
    let mut text = text.trim().to_string();
    if let Some(note) = skipped_note(&skipped) {
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        text.push_str(&note);
    }
    let pieces = split_content(&text, MAX_CONTENT_UNITS);
    let mut embed_chunks: Vec<Vec<Value>> =
        embeds.chunks(MAX_EMBEDS).map(<[Value]>::to_vec).collect();
    embed_chunks.reverse();

    let mut messages = Vec::new();
    for piece in pieces {
        messages.push(OutMessage {
            allowed_mentions: allowed_mentions(&piece, participants),
            content: piece,
            embeds: embed_chunks.pop().unwrap_or_default(),
            files: Vec::new(),
        });
    }
    while let Some(chunk) = embed_chunks.pop() {
        messages.push(OutMessage {
            content: String::new(),
            allowed_mentions: json!({"parse": []}),
            embeds: chunk,
            files: Vec::new(),
        });
    }
    let total = batches.len();
    for (i, batch) in batches.into_iter().enumerate() {
        let content = if total > 1 {
            format!("Screenshots {}/{total}", i + 1)
        } else {
            "Screenshots".to_string()
        };
        messages.push(OutMessage {
            allowed_mentions: json!({"parse": []}),
            content,
            embeds: Vec::new(),
            files: batch,
        });
    }
    Plan { messages, skipped }
}

// ----- multipart -------------------------------------------------------------------------

/// A boundary that occurs in none of the parts.
pub fn pick_boundary(payload: &[u8], files: &[Attachment]) -> String {
    let occurs = |b: &str| {
        let needle = b.as_bytes();
        let hit = |hay: &[u8]| hay.windows(needle.len()).any(|w| w == needle);
        hit(payload) || files.iter().any(|f| hit(&f.bytes))
    };
    let mut n = 0u32;
    loop {
        let candidate = format!("bbb-boundary-{n:04}");
        if !occurs(&candidate) {
            return candidate;
        }
        n += 1;
    }
}

/// The `multipart/form-data` body Discord expects: a `payload_json` part and a `files[n]`
/// part per file, built by hand.
pub fn multipart_body(boundary: &str, payload: &Value, files: &[Attachment]) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"payload_json\"\r\nContent-Type: application/json\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(payload.to_string().as_bytes());
    body.extend_from_slice(b"\r\n");
    for (i, file) in files.iter().enumerate() {
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"files[{i}]\"; filename=\"{}\"\r\nContent-Type: {}\r\n\r\n",
                file.filename,
                file.content_type()
            )
            .as_bytes(),
        );
        body.extend_from_slice(&file.bytes);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    body
}

/// The content type and the bytes of the request body for a message: JSON, or a hand-built
/// `multipart/form-data` body when there are files. Shared by the webhook and the bot.
pub fn message_request_body(message: &OutMessage) -> (String, Vec<u8>) {
    payload_request_body(&message.payload(), &message.files)
}

/// Like [`message_request_body`] for a payload that was built (or extended) by the caller.
pub fn payload_request_body(payload: &Value, files: &[Attachment]) -> (String, Vec<u8>) {
    if files.is_empty() {
        return (
            "application/json".to_string(),
            payload.to_string().into_bytes(),
        );
    }
    let boundary = pick_boundary(payload.to_string().as_bytes(), files);
    (
        format!("multipart/form-data; boundary={boundary}"),
        multipart_body(&boundary, payload, files),
    )
}

fn request_for(hook: &Webhook, message: &OutMessage) -> Request {
    let url = format!("{}?wait=true", hook.url());
    let (content_type, body) = message_request_body(message);
    Request::new(Method::Post, url).bytes(&content_type, body)
}

// ----- sending ---------------------------------------------------------------------------

/// How the sender deals with rate limits.
pub struct Pacing {
    /// A wait up to this long is slept through in place; a longer one is handed back as the
    /// failure so the outbox can schedule the retry.
    pub max_inline_wait: Duration,
    /// How often one message is retried in place after a rate limit.
    pub max_inline_retries: u32,
    pub sleep: Box<dyn Fn(Duration) + Send + Sync>,
}

impl Default for Pacing {
    fn default() -> Self {
        Self {
            max_inline_wait: Duration::from_secs(5),
            max_inline_retries: 2,
            sleep: Box::new(std::thread::sleep),
        }
    }
}

/// What a completed send did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendReport {
    /// Messages sent in total, including those sent before the resume point.
    pub sent: usize,
    /// Ids of the messages sent by this call (empty strings when Discord sent none back).
    pub message_ids: Vec<String>,
}

/// A send that stopped. `sent` is how many messages are out, the index to resume from.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{error} (after {sent} messages)")]
pub struct SendFailure {
    pub error: HttpError,
    pub sent: usize,
}

/// The wait of a rate-limit error, when it names one.
pub fn rate_limit_wait(error: &HttpError) -> Option<Duration> {
    match (error.kind, error.failure) {
        (
            ErrorKind::RateLimited,
            Failure::Transient {
                retry_after_ms: Some(ms),
            },
        ) => Some(Duration::from_millis(ms.max(0) as u64)),
        _ => None,
    }
}

/// The wait Discord announces before the next request, when this one used up the bucket.
pub fn bucket_wait(response: &Response) -> Option<Duration> {
    if response.header("x-ratelimit-remaining")? != "0" {
        return None;
    }
    let secs: f64 = response
        .header("x-ratelimit-reset-after")?
        .trim()
        .parse()
        .ok()?;
    (secs.is_finite() && secs > 0.0).then(|| Duration::from_secs_f64(secs))
}

/// Runs `attempt`; a rate limit with a short wait is slept through and the attempt repeated
/// (at most [`Pacing::max_inline_retries`] times), anything else is returned as it is.
pub fn retry_rate_limited<T>(
    pacing: &Pacing,
    mut attempt: impl FnMut() -> Result<T, HttpError>,
) -> Result<T, HttpError> {
    let mut retries = 0;
    loop {
        match attempt() {
            Ok(value) => return Ok(value),
            Err(error) => match rate_limit_wait(&error) {
                Some(wait)
                    if wait <= pacing.max_inline_wait && retries < pacing.max_inline_retries =>
                {
                    retries += 1;
                    (pacing.sleep)(wait);
                }
                _ => return Err(error),
            },
        }
    }
}

/// Sends one request; a rate limit with a short wait is slept through and the request is
/// repeated, see [`retry_rate_limited`].
pub fn send_with_pacing(
    client: &HttpClient,
    request: &Request,
    pacing: &Pacing,
) -> Result<Response, HttpError> {
    retry_rate_limited(pacing, || client.send(request))
}

fn send_one(
    client: &HttpClient,
    hook: &Webhook,
    message: &OutMessage,
    pacing: &Pacing,
) -> Result<Response, HttpError> {
    send_with_pacing(client, &request_for(hook, message), pacing)
}

/// Posts `messages[start..]` in order. `on_sent(count, id)` is called after each message that
/// Discord accepted, with the number of messages that are out, so progress can be stored
/// before the next request.
///
/// `client` should be [`Webhook::client`], which scrubs the webhook from error texts.
pub fn send_messages(
    client: &HttpClient,
    hook: &Webhook,
    messages: &[OutMessage],
    start: usize,
    pacing: &Pacing,
    on_sent: &mut dyn FnMut(usize, &str),
) -> Result<SendReport, SendFailure> {
    let mut sent = start.min(messages.len());
    let mut ids = Vec::new();
    for (i, message) in messages.iter().enumerate().skip(sent) {
        let response =
            send_one(client, hook, message, pacing).map_err(|error| SendFailure { error, sent })?;
        let id = response
            .json()
            .ok()
            .and_then(|v| v.get("id").and_then(Value::as_str).map(String::from))
            .unwrap_or_default();
        sent = i + 1;
        on_sent(sent, &id);
        ids.push(id);
        if sent < messages.len() {
            if let Some(wait) = bucket_wait(&response).filter(|w| *w <= pacing.max_inline_wait) {
                (pacing.sleep)(wait);
            }
        }
    }
    Ok(SendReport {
        sent,
        message_ids: ids,
    })
}

#[cfg(test)]
mod tests;
