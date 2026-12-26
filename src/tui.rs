use crate::{
    Choice, InstanceState, Profile, Result, choices, delete_instance, entry_directory,
    new_ephemeral_id, parse_name, prepare_deletion, request_stop,
    storage::SavedInstance,
    tui_colors::ProfilePalette,
    usage::{Usage, UsageMonitor},
};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Clear, HighlightSpacing, List, ListItem, ListState, Paragraph, Wrap},
};
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    io::{Errno, read},
};
use std::{
    borrow::Cow,
    io::{self, IsTerminal},
    ops::Range,
    os::fd::AsFd,
    path::Path,
    time::{Duration, Instant},
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

struct NamePrompt {
    profile: usize,
    name: String,
    error: Option<String>,
}

struct DeletePrompt {
    choice: Choice,
    saved: SavedInstance,
    error: Option<String>,
}

pub(crate) mod completion;
mod directory_prompt;
pub(crate) mod exit_screen;
use completion::{guest_completion, instance_control};
use directory_prompt::{DirectoryPrompt, Outcome};

/// Bound both time and bytes while a terminal query owns raw input.
/// The caller decides which bytes to replay to the event reader.
pub(crate) fn read_terminal_reply(
    replies: &mut [u8],
    timeout: Duration,
    complete: impl Fn(&[u8]) -> bool,
) -> io::Result<usize> {
    let input = io::stdin();
    let input = input.as_fd();
    let deadline = Instant::now() + timeout;
    let mut used = 0;
    while used < replies.len() {
        let Some(left) = deadline.checked_duration_since(Instant::now()) else {
            break;
        };
        let Ok(timeout) = Timespec::try_from(left) else {
            break;
        };
        match poll(&mut [PollFd::new(&input, PollFlags::IN)], Some(&timeout)) {
            Ok(0) => break,
            Ok(_) => (),
            Err(Errno::INTR) => continue,
            Err(error) => return Err(error.into()),
        }
        match read(input, &mut replies[used..]) {
            Ok(0) => break,
            Ok(count) => {
                used += count;
                if complete(&replies[..used]) {
                    break;
                }
            }
            Err(Errno::INTR | Errno::AGAIN) => (),
            Err(error) => return Err(error.into()),
        }
    }
    Ok(used)
}

const STATUS_WIDTH: usize = 11;

fn status_span(state: InstanceState) -> Span<'static> {
    let (label, style) = if state.stopping {
        ("◌ stopping…", Style::new().fg(Color::Yellow))
    } else if state.running {
        ("● running", Style::new().fg(Color::Green))
    } else {
        ("○ stopped", Style::new().add_modifier(Modifier::DIM))
    };
    Span::styled(format!(" {label:<STATUS_WIDTH$}"), style)
}

fn group_summary(entries: &[Choice], usage: &[Usage]) -> (Span<'static>, Usage) {
    let active = entries
        .iter()
        .zip(usage)
        .filter(|(entry, _)| entry.state.running)
        .map(|(_, sample)| sample);
    let running = active.clone().count();
    let (dot, style) = if entries.iter().any(|entry| entry.state.stopping) {
        ("◌", Style::new().fg(Color::Yellow))
    } else if running > 0 {
        ("●", Style::new().fg(Color::Green))
    } else {
        ("○", Style::new().add_modifier(Modifier::DIM))
    };
    let status = Span::styled(format!(" {dot} {running}/{} running", entries.len()), style);
    if running == 0 {
        return (status, Usage::default());
    }

    // Sum before formatting. A missing sample makes only that metric unknown.
    let total_bytes = |field: fn(&Usage) -> Option<u64>| {
        active
            .clone()
            .try_fold(0_u64, |sum, sample| sum.checked_add(field(sample)?))
    };
    let totals = Usage {
        ram_bytes: total_bytes(|u| u.ram_bytes),
        swap_bytes: total_bytes(|u| u.swap_bytes),
        cpu_percent: active.clone().map(|u| u.cpu_percent).sum(),
        uptime_seconds: active
            .clone()
            .try_fold(0, |oldest, u| Some(oldest.max(u.uptime_seconds?))),
        ..Usage::default()
    };
    (status, totals)
}

struct Columns {
    name: usize,
    stat_width: usize,
    stats_count: usize,
    /// Cells for the entry directory, `None` while the column is hidden.
    directory: Option<usize>,
}

impl Columns {
    const STAT_WIDTH: usize = 10;
    /// RAM, swap, uptime and CPU.
    const STATS: usize = 4;
    const DIRECTORY_HEADER: &str = "Directory";
    const DIRECTORY_GAP: &str = "  ";

    fn fit(
        width: usize,
        profiles: &[Profile],
        entries: &[Choice],
        visible: &[VisibleRow<'_>],
        directories: &[Option<&str>],
        status_width: usize,
        has_summaries: bool,
    ) -> Self {
        let name = entries
            .iter()
            .map(|entry| {
                if entry.instance == "main" {
                    profiles[entry.profile].values["name"].len()
                } else {
                    Branch::Child.prefix().chars().count() + entry.instance.len()
                }
            })
            .chain(
                visible
                    .iter()
                    .map(|row| row.branch.prefix().chars().count() + row.label.width()),
            )
            .max()
            .unwrap_or(0)
            .max("Sandbox".len());
        // Reserve two cells for the selection marker.
        let base_width = 2 + name + 1 + status_width;
        // Count only the stats `stats` shows, so the rest is left to the
        // directory: RAM and swap come as a pair, and there are four at most.
        let stat_width = Self::STAT_WIDTH + if has_summaries { 2 } else { 0 };
        let stats_count = match width.saturating_sub(base_width) / (1 + stat_width) {
            0 | 1 => 0,
            fitting => fitting.min(Self::STATS),
        };
        let used = base_width + stats_count * (1 + stat_width) + Self::DIRECTORY_GAP.len();
        Self {
            name,
            stat_width,
            stats_count,
            directory: Self::directory_width(width.saturating_sub(used), directories),
        }
    }

    /// The directory column takes what the stats leave. It is shown only when
    /// its header fits and so does every saved directory, or at least its last
    /// component after `…/`: a shortened path still tells which directory it
    /// is. A long last component hides the column rather than all of them
    /// becoming an unreadable `…`.
    fn directory_width(available: usize, directories: &[Option<&str>]) -> Option<usize> {
        let needed = directories.iter().flatten().map(|d| narrowest(d)).max()?;
        (available >= needed.max(Self::DIRECTORY_HEADER.len())).then_some(available)
    }

    fn directory_header(&self) -> String {
        self.directory.map_or_else(String::new, |_| {
            format!("{}{}", Self::DIRECTORY_GAP, Self::DIRECTORY_HEADER)
        })
    }

    fn directory(&self, directory: Option<&str>) -> Option<String> {
        let width = self.directory?;
        Some(format!(
            "{}{}",
            Self::DIRECTORY_GAP,
            shorten_start(directory?, width)
        ))
    }

    fn stats(
        &self,
        ram: &str,
        swap: &str,
        uptime: &str,
        cpu: &str,
        summary: bool,
        selected: bool,
    ) -> String {
        let mut text = String::new();
        let mut append = |value: &str, symbol: &str| {
            use std::fmt::Write;
            let prefix = if summary && value != "—" {
                symbol
            } else {
                ""
            };
            let padding = self
                .stat_width
                .saturating_sub(prefix.width() + value.width());
            let _ = write!(text, " {:padding$}{prefix}{value}", "");
        };
        if self.stats_count >= 3 {
            // Some terminal fonts draw ↑ with the same stroke at both weights.
            append(uptime, if selected { "⬆ " } else { "↑ " });
        }
        if self.stats_count >= 4 {
            append(cpu, "∑ ");
        }
        if self.stats_count >= 2 {
            append(ram, "∑ ");
            append(swap, "∑ ");
        }
        text
    }
}

fn format_bytes(bytes: Option<u64>) -> String {
    let Some(bytes) = bytes else {
        return "—".into();
    };
    let mut value = bytes as f64;
    for unit in ["B", "KiB", "MiB", "GiB", "TiB", "PiB", "EiB"] {
        if value < 1024.0 || unit == "EiB" {
            return if unit == "B" {
                format!("{bytes} B")
            } else {
                format!("{value:.1} {unit}")
            };
        }
        value /= 1024.0;
    }
    unreachable!()
}

fn format_uptime(uptime: Option<u64>) -> String {
    let Some(seconds) = uptime else {
        return "—".into();
    };
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}m {}s", seconds / 60, seconds % 60),
        3600..86400 => format!("{}h {}m", seconds / 3600, seconds / 60 % 60),
        _ => format!("{}d {}h", seconds / 86400, seconds / 3600 % 24),
    }
}

/// The fewest cells a directory can be shortened to while its last component
/// stays readable: `…/name`, or the whole path when that is no wider.
fn narrowest(directory: &str) -> usize {
    let full = directory.width();
    match directory.trim_end_matches('/').rfind('/') {
        Some(slash) => full.min("…".width() + directory[slash..].width()),
        None => full,
    }
}

/// Fit `text` into `width` cells, dropping its start for `…`: the end of a
/// path names the directory. Whole components go, so no name shows cut,
/// unless not even the last one fits.
fn shorten_start(text: &str, width: usize) -> Cow<'_, str> {
    if text.width() <= width {
        return text.into();
    }
    let room = width.saturating_sub("…".width());
    // The first slash from the left leaves the most that fits. A trailing
    // slash would leave no name, so only slashes before the last one count.
    if let Some((slash, _)) = text
        .trim_end_matches('/')
        .match_indices('/')
        .find(|&(index, _)| text[index..].width() <= room)
    {
        return format!("…{}", &text[slash..]).into();
    }
    let mut used = 0;
    let mut start = text.len();
    for (index, character) in text.char_indices().rev() {
        used += character.width().unwrap_or(0);
        if used > room {
            break;
        }
        start = index;
    }
    format!("…{}", &text[start..]).into()
}

type Refreshed = (Vec<Choice>, Vec<Usage>, Vec<Option<String>>);

fn refresh(profiles: &[Profile], monitor: &mut UsageMonitor) -> Result<Refreshed> {
    let entries = choices(profiles)?;
    let usage = monitor.sample(profiles, &entries);
    let directories = entries
        .iter()
        .map(|entry| {
            let profile = &profiles[entry.profile];
            let saved = profile.entry_directory(&entry.instance).unwrap_or(None)?;
            Some(match profile.get("home") {
                Ok(home) => entry_directory::display(Path::new(home), &saved),
                Err(_) => saved,
            })
        })
        .collect();
    Ok((entries, usage, directories))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Branch {
    Profile,
    Child,
    LastChild,
}

impl Branch {
    fn prefix(self) -> &'static str {
        match self {
            Self::Profile => "",
            Self::Child => "  ├─ ",
            Self::LastChild => "  └─ ",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct VisibleRow<'a> {
    entry: usize,
    branch: Branch,
    matches: bool,
    label: Cow<'a, str>,
    highlights: Vec<Range<usize>>,
}

fn visible_rows<'a>(
    entries: &'a [Choice],
    profiles: &'a [Profile],
    query: &str,
) -> Vec<VisibleRow<'a>> {
    let query = query.to_ascii_lowercase();
    let mut rows = Vec::new();
    let mut first = 0;
    // The catalog lists each profile's main instance first, followed by its children.
    for group in entries.chunk_by(|left, right| left.profile == right.profile) {
        let name = profiles[group[0].profile].values["name"].as_str();
        // Search the full identity, then project matching byte ranges onto the
        // two labels the tree actually displays. Catalog names and IDs are ASCII.
        let hits = |instance: &str| -> Vec<Range<usize>> {
            if query.is_empty() {
                return Vec::new();
            }
            format!("{name} {instance}")
                .to_ascii_lowercase()
                .match_indices(&query)
                .map(|(start, found)| start..start + found.len())
                .collect()
        };
        let mut parent_hits = hits(&group[0].instance);
        let parent_matches = query.is_empty() || !parent_hits.is_empty();
        // The main instance ID is normally implicit. Show it during a search
        // that matched it so the highlighted text explains the result.
        let parent_label = if parent_hits.iter().any(|hit| hit.end > name.len()) {
            Cow::Owned(format!("{name} {}", group[0].instance))
        } else {
            Cow::Borrowed(name)
        };
        let parent = rows.len();
        rows.push(VisibleRow {
            entry: first,
            branch: Branch::Profile,
            matches: parent_matches,
            label: parent_label,
            highlights: Vec::new(),
        });
        for (index, child) in group.iter().enumerate().skip(1) {
            let child_hits = hits(&child.instance);
            if query.is_empty() || !child_hits.is_empty() {
                parent_hits.extend(
                    child_hits
                        .iter()
                        .filter_map(|hit| highlight_in(hit, 0..name.len())),
                );
                let start = name.len() + 1;
                rows.push(VisibleRow {
                    entry: first + index,
                    branch: Branch::Child,
                    matches: true,
                    label: Cow::Borrowed(&child.instance),
                    highlights: child_hits
                        .iter()
                        .filter_map(|hit| highlight_in(hit, start..start + child.instance.len()))
                        .collect(),
                });
            }
        }
        if rows.len() > parent + 1 {
            rows.last_mut().unwrap().branch = Branch::LastChild;
        } else if !parent_matches {
            rows.pop();
        }
        if let Some(row) = rows.get_mut(parent) {
            parent_hits.sort_unstable_by_key(|range| range.start);
            row.highlights = parent_hits;
        }
        first += group.len();
    }
    rows
}

/// Keep the search and fold hints on one line, so the other keys' help fits below.
fn search_help(width: usize) -> &'static str {
    let full = "/: search by profile or instance   ←/→: collapse/expand   Space: toggle all";
    if full.width() <= width {
        full
    } else {
        "/: search   ←/→: collapse/expand   Space: toggle all"
    }
}

fn fold_rows(rows: &mut Vec<VisibleRow<'_>>, entries: &[Choice], collapsed: &[bool]) {
    rows.retain_mut(|row| {
        let entry = &entries[row.entry];
        if !collapsed[entry.profile] {
            return true;
        }
        if row.branch != Branch::Profile {
            return false;
        }
        if entries
            .get(row.entry + 1)
            .is_some_and(|next| next.profile == entry.profile)
        {
            row.label = Cow::Owned(format!("▸ {}", row.label));
        }
        true
    });
}

/// The row of an entry without a search, or its group's row if collapsed.
fn folded_row(entries: &[Choice], index: usize, collapsed: &[bool]) -> usize {
    // Every group starts with its main instance, which is always visible.
    entries[..=index]
        .iter()
        .filter(|entry| entry.instance == "main" || !collapsed[entry.profile])
        .count()
        - 1
}

fn fold_key(key: KeyCode, entries: &[Choice], profile: usize, collapsed: &mut [bool]) -> usize {
    match key {
        KeyCode::Left => collapsed[profile] = true,
        KeyCode::Right => collapsed[profile] = false,
        KeyCode::Char(' ') => {
            let any_open = entries
                .iter()
                .any(|entry| entry.instance != "main" && !collapsed[entry.profile]);
            collapsed.fill(any_open);
        }
        _ => unreachable!(),
    }
    // Folding earlier groups also moves the selected profile's row.
    entries
        .iter()
        .take_while(|entry| entry.profile != profile)
        .filter(|entry| entry.instance == "main" || !collapsed[entry.profile])
        .count()
}

fn highlight_in(hit: &Range<usize>, label: Range<usize>) -> Option<Range<usize>> {
    let start = hit.start.max(label.start);
    let end = hit.end.min(label.end);
    (start < end).then(|| start - label.start..end - label.start)
}

fn name_spans<'a>(row: &'a VisibleRow<'_>, width: usize, color: Color) -> Vec<Span<'a>> {
    let style = Style::new().fg(color);
    let highlight = style
        .add_modifier(Modifier::UNDERLINED)
        .remove_modifier(Modifier::DIM);
    let label = row.label.as_ref();
    let mut spans = Vec::new();
    let mut cursor = 0;
    for hit in &row.highlights {
        // Several children can match the same piece of their shared profile name.
        if hit.end <= cursor {
            continue;
        }
        if cursor < hit.start {
            spans.push(Span::styled(&label[cursor..hit.start], style));
        }
        spans.push(Span::styled(
            &label[cursor.max(hit.start)..hit.end],
            highlight,
        ));
        cursor = hit.end;
    }
    spans.push(Span::styled(
        format!("{:<width$}", &label[cursor..], width = width - cursor),
        style,
    ));
    spans
}

impl NamePrompt {
    fn submit(&self, entries: &[Choice]) -> std::result::Result<Choice, String> {
        let name = parse_name(&self.name)?;
        let instance = format!("n-{name}");
        if entries
            .iter()
            .any(|entry| entry.profile == self.profile && entry.instance == instance)
        {
            return Err(
                "That name already exists for this template; select it from the list.".into(),
            );
        }
        Ok(Choice {
            profile: self.profile,
            instance,
            state: InstanceState::default(),
        })
    }
}

/// Reopen on the previous instance, or its collapsed group, if it still exists.
/// `collapsed` has one entry per profile and is updated for the next visit.
pub fn select(
    profiles: &[Profile],
    previous: Option<&Choice>,
    collapsed: &mut [bool],
) -> Result<Option<Choice>> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err("use nk list, or nk launch PROFILE [--ephemeral] [-- COMMAND ...]".into());
    }
    // Ratatui restores raw mode, cursor visibility and the alternate screen
    // after normal errors and panics, before a selected shell takes over.
    // Each run wraps the current panic hook. Keep repeated visits with
    // --stay from building up a chain of terminal restorations.
    let hook = std::panic::take_hook();
    let result = ratatui::run(|terminal| {
        let palette = ProfilePalette::detect()?;
        let profile_colors: Vec<_> = profiles
            .iter()
            .map(|profile| palette.color(&profile.values["name"]))
            .collect();
        let mut monitor = UsageMonitor::default();
        let (mut entries, mut usage, mut directories) = refresh(profiles, &mut monitor)?;
        let first = previous
            .and_then(|last| {
                entries.iter().position(|entry| {
                    entry.profile == last.profile && entry.instance == last.instance
                })
            })
            .map_or(0, |index| folded_row(&entries, index, collapsed));
        let mut selection = ListState::default().with_selected(Some(first));
        let mut refreshed = Instant::now();
        let mut prompt: Option<NamePrompt> = None;
        let mut deletion: Option<DeletePrompt> = None;
        let mut directory_prompt: Option<DirectoryPrompt> = None;
        let mut status: Option<String> = None;
        let mut query = String::new();
        let mut search_draft: Option<String> = None;
        loop {
            if entries.is_empty() {
                return Err("no sandbox profiles are configured".into());
            }
            if let Some(prompt) = &mut directory_prompt {
                prompt.poll();
            }
            let active_query = search_draft.as_deref().unwrap_or(&query);
            let mut visible = visible_rows(&entries, profiles, active_query);
            if active_query.is_empty() {
                fold_rows(&mut visible, &entries, collapsed);
            }
            // Context rows show where a match lives but never receive launch or stop actions.
            let selectable: Vec<_> = visible
                .iter()
                .enumerate()
                .filter_map(|(index, row)| row.matches.then_some(index))
                .collect();
            let cursor = selection
                .selected()
                .and_then(|selected| selectable.iter().position(|&index| index == selected))
                .or_else(|| (!selectable.is_empty()).then_some(0));
            let selected = cursor.map(|index| selectable[index]);
            selection.select(selected);
            let selected_choice = selected.map(|index| &entries[visible[index].entry]);
            let (summaries, row_directories): (Vec<_>, Vec<_>) = visible
                .iter()
                .map(|row| {
                    let i = row.entry;
                    let profile = entries[i].profile;
                    if !active_query.is_empty() || !collapsed[profile] {
                        return (None, directories[i].as_deref());
                    }
                    let count = entries[i..]
                        .iter()
                        .take_while(|e| e.profile == profile)
                        .count();
                    if count == 1 {
                        return (None, directories[i].as_deref());
                    }
                    let group = i..i + count;
                    let directory = directories[group.clone()]
                        .iter()
                        .any(Option::is_some)
                        .then_some("…");
                    (
                        Some(group_summary(&entries[group.clone()], &usage[group])),
                        directory,
                    )
                })
                .unzip();
            let on_group = selected.is_some_and(|i| summaries[i].is_some());
            let status_width = summaries
                .iter()
                .flatten()
                .map(|(span, _)| span.width() - 1)
                .max()
                .unwrap_or(STATUS_WIDTH);
            terminal.draw(|frame| {
                let [list_area, help_area] =
                    Layout::vertical([Constraint::Min(3), Constraint::Length(3)])
                        .areas(frame.area());
                let border = Block::bordered().title(format!(" Nook ({}/{}) ", selectable.len(), entries.len()));
                let [header_area, rows_area] = Layout::vertical([Constraint::Length(1), Constraint::Min(0)])
                    .areas(border.inner(list_area));
                frame.render_widget(border, list_area);
                let columns = Columns::fit(
                    header_area.width.into(),
                    profiles,
                    &entries,
                    &visible,
                    &row_directories,
                    status_width,
                    summaries.iter().any(Option::is_some),
                );
                let header = format!(
                    "  {:<width$} {:<status_width$}{}{}",
                    "Sandbox",
                    "Status",
                    columns.stats("RAM", "Swap", "Uptime", "CPU", false, false),
                    columns.directory_header(),
                    width = columns.name,
                );
                frame.render_widget(Line::styled(header, Style::new().add_modifier(Modifier::BOLD)), header_area);

                let rows = visible.iter().zip(&summaries).enumerate().map(|(index, (row, summary))| {
                    let choice = &entries[row.entry];
                    let (status, usage) = match summary {
                        Some((status, totals)) => (status.clone(), totals),
                        None => (status_span(choice.state), &usage[row.entry]),
                    };
                    let prefix = row.branch.prefix();
                    let name_width = columns.name - prefix.chars().count();
                    let cpu = usage.cpu_percent.map_or_else(
                        || "—".into(),
                        |percent| format!("{percent:.1}%"),
                    );
                    let metrics = columns.stats(
                        &format_bytes(usage.ram_bytes),
                        &format_bytes(usage.swap_bytes),
                        &format_uptime(usage.uptime_seconds),
                        &cpu,
                        summary.is_some(),
                        selected == Some(index),
                    );
                    let mut spans = vec![Span::raw(prefix)];
                    spans.extend(name_spans(row, name_width, profile_colors[choice.profile]));
                    let padding = status_width + 1 - status.width();
                    spans.push(status);
                    spans.push(Span::raw(" ".repeat(padding)));
                    spans.push(Span::raw(metrics));
                    if let Some(directory) = columns.directory(row_directories[index]) {
                        spans.push(Span::styled(
                            directory,
                            Style::new().add_modifier(Modifier::DIM),
                        ));
                    }
                    let line = Line::from(spans);
                    if row.matches {
                        ListItem::new(line)
                    } else {
                        ListItem::new(line).style(Style::new().add_modifier(Modifier::DIM))
                    }
                });
                let list = List::new(rows)
                    .highlight_symbol("› ")
                    .highlight_spacing(HighlightSpacing::Always)
                    .highlight_style(Style::new().add_modifier(Modifier::BOLD));
                frame.render_stateful_widget(list, rows_area, &mut selection);
                let search_line = if search_draft.is_some() {
                    format!("/{active_query}_   Enter: apply   Esc: cancel   Ctrl+U: clear")
                } else if query.is_empty() {
                    search_help(help_area.width.into()).into()
                } else {
                    format!("/{query}   /: edit   Esc: clear")
                };
                let help = status.as_deref().unwrap_or(if visible.is_empty() {
                    "No matching instances"
                } else if on_group {
                    "↑/↓ j/k: select   Enter/s: expand   n: named   e: ephemeral   c: cwd   q: quit"
                } else {
                    "↑/↓ j/k: select   Enter: launch/enter   n: named   e: ephemeral   c: cwd   s: stop   d: delete   q: quit"
                });
                frame.render_widget(
                    Paragraph::new(format!("{search_line}\n{help}")).wrap(Wrap { trim: false }),
                    help_area,
                );
                if let Some(prompt) = &prompt {
                    let area = frame.area();
                    let width = area.width.saturating_sub(4).min(76);
                    let height = area.height.min(9);
                    let popup = Rect::new(
                        area.x + (area.width - width) / 2,
                        area.y + (area.height - height) / 2,
                        width,
                        height,
                    );
                    frame.render_widget(Clear, popup);
                    let template = &profiles[prompt.profile].values["name"];
                    let help = prompt.error.as_deref().unwrap_or(
                        "1–24 lowercase letters, digits or hyphens. Enter: create; Esc: cancel.",
                    );
                    frame.render_widget(
                        Paragraph::new(format!(
                            "Name: {}_\n\n{help}\n\nClean persistent home; explicit template mounts stay shared.",
                            prompt.name,
                        ))
                        .block(Block::bordered().title(format!(
                            " New persistent instance · template: {template} "
                        )))
                        .wrap(Wrap { trim: false }),
                        popup,
                    );
                }
                if let Some(deletion) = &deletion {
                    let area = frame.area();
                    let width = area.width.saturating_sub(4).min(76);
                    let height = area.height.min(9);
                    let popup = Rect::new(
                        area.x + (area.width - width) / 2,
                        area.y + (area.height - height) / 2,
                        width,
                        height,
                    );
                    let choice = &deletion.choice;
                    let help = deletion.error.as_deref().unwrap_or(
                        "All saved data will be permanently removed. y: delete; n/Esc: cancel.",
                    );
                    frame.render_widget(Clear, popup);
                    frame.render_widget(
                        Paragraph::new(format!(
                            "{}/{}\n{:?}\n\n{help}",
                            profiles[choice.profile].get("name").unwrap_or("?"),
                            choice.instance,
                            deletion.saved.path,
                        ))
                        .block(Block::bordered().title(" Delete saved instance? "))
                        .wrap(Wrap { trim: false }),
                        popup,
                    );
                }
                if let Some(directory_prompt) = &directory_prompt {
                    let choice = &directory_prompt.choice;
                    let title = format!(
                        " Entry directory · {}/{} ",
                        profiles[choice.profile].get("name").unwrap_or("?"),
                        choice.instance,
                    );
                    let area = frame.area();
                    directory_prompt.render(title, area, frame.buffer_mut());
                }
            })?;
            // Wake up sooner while Tab waits for the guest or for the
            // instance to come up, to show the outcome.
            let waiting = directory_prompt
                .as_ref()
                .is_some_and(|prompt| prompt.completion.waiting());
            let tick = Duration::from_millis(if waiting { 50 } else { 250 });
            if event::poll(tick)?
                && let Event::Key(key) = event::read()?
            {
                if key.kind != KeyEventKind::Press {
                    continue;
                }
                if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
                    return Ok(None);
                }
                if let Some(input) = &mut directory_prompt {
                    match input.key(key) {
                        Outcome::Stay => (),
                        Outcome::Cancel => {
                            status = Some(format!(
                                "Entry directory of {}/{} unchanged",
                                profiles[input.choice.profile].get("name").unwrap_or("?"),
                                input.choice.instance
                            ));
                            directory_prompt = None;
                        }
                        Outcome::Save => match input.save(&profiles[input.choice.profile]) {
                            Ok(message) => {
                                status = Some(message);
                                directory_prompt = None;
                                (entries, usage, directories) = refresh(profiles, &mut monitor)?;
                                refreshed = Instant::now();
                            }
                            Err(error) => input.error = Some(error.to_string()),
                        },
                    }
                    continue;
                }
                if let Some(input) = &mut deletion {
                    match key.code {
                        KeyCode::Esc | KeyCode::Char('n') => deletion = None,
                        KeyCode::Char('y')
                            if !key
                                .modifiers
                                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                        {
                            let choice = &input.choice;
                            match delete_instance(&profiles[choice.profile], &choice.instance) {
                                Ok(()) => {
                                    deletion = None;
                                    (entries, usage, directories) =
                                        refresh(profiles, &mut monitor)?;
                                    refreshed = Instant::now();
                                }
                                Err(error) => input.error = Some(error.to_string()),
                            }
                        }
                        _ => (),
                    }
                    continue;
                }
                if let Some(input) = &mut prompt {
                    match key.code {
                        KeyCode::Esc => prompt = None,
                        KeyCode::Enter => match input.submit(&entries) {
                            Ok(choice) => return Ok(Some(choice)),
                            Err(error) => input.error = Some(error),
                        },
                        KeyCode::Backspace => {
                            input.name.pop();
                            input.error = None;
                        }
                        KeyCode::Char(character)
                            if !key
                                .modifiers
                                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                        {
                            input.name.push(character);
                            input.error = None;
                        }
                        _ => (),
                    }
                    continue;
                }
                if let Some(draft) = &mut search_draft {
                    match key.code {
                        KeyCode::Esc => search_draft = None,
                        KeyCode::Enter => {
                            query = std::mem::take(draft);
                            search_draft = None;
                        }
                        KeyCode::Backspace => {
                            if draft.pop().is_none() {
                                query.clear();
                                search_draft = None;
                            }
                            selection.select(Some(0));
                        }
                        KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                            draft.clear();
                            selection.select(Some(0));
                        }
                        KeyCode::Char(character)
                            if !key
                                .modifiers
                                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                        {
                            draft.push(character);
                            selection.select(Some(0));
                        }
                        _ => (),
                    }
                    continue;
                }
                status = None;
                match key.code {
                    KeyCode::Char('q') => return Ok(None),
                    KeyCode::Esc if !query.is_empty() => {
                        query.clear();
                        selection.select(Some(0));
                    }
                    KeyCode::Esc => return Ok(None),
                    KeyCode::Char('/') => search_draft = Some(query.clone()),
                    KeyCode::Left | KeyCode::Right | KeyCode::Char(' ') if query.is_empty() => {
                        if let Some(choice) = selected_choice {
                            if key.code == KeyCode::Right && !collapsed[choice.profile] {
                                continue;
                            }
                            selection.select(Some(fold_key(
                                key.code,
                                &entries,
                                choice.profile,
                                collapsed,
                            )));
                        }
                    }
                    KeyCode::Down | KeyCode::Char('j') => {
                        if let Some(cursor) = cursor {
                            selection.select(Some(selectable[(cursor + 1) % selectable.len()]));
                        }
                    }
                    KeyCode::Up | KeyCode::Char('k') => {
                        if let Some(cursor) = cursor {
                            let previous = (cursor + selectable.len() - 1) % selectable.len();
                            selection.select(Some(selectable[previous]));
                        }
                    }
                    // Stopping only main here could look like stopping the group.
                    KeyCode::Enter | KeyCode::Char('s') if on_group => {
                        if let Some(choice) = selected_choice {
                            collapsed[choice.profile] = false;
                        }
                    }
                    KeyCode::Enter => {
                        if let Some(choice) = selected_choice {
                            return Ok(Some(choice.clone()));
                        }
                    }
                    KeyCode::Char('n') => {
                        if let Some(choice) = selected_choice {
                            prompt = Some(NamePrompt {
                                // The selected profile is the template, even when
                                // the cursor is on one of its existing instances.
                                profile: choice.profile,
                                name: String::new(),
                                error: None,
                            });
                        }
                    }
                    KeyCode::Char('e') => {
                        if let Some(choice) = selected_choice {
                            return Ok(Some(Choice {
                                profile: choice.profile,
                                instance: new_ephemeral_id()?,
                                state: InstanceState::default(),
                            }));
                        }
                    }
                    KeyCode::Char('s') => {
                        if let Some(choice) = selected_choice
                            && !choice.state.stopping
                        {
                            let profile = &profiles[choice.profile];
                            if !request_stop(profile, &choice.instance)?.success() {
                                status = Some(format!(
                                    "Failed to request stop for {}/{}",
                                    profile.get("name")?,
                                    choice.instance
                                ));
                                continue;
                            }
                            (entries, usage, directories) = refresh(profiles, &mut monitor)?;
                            refreshed = Instant::now();
                        }
                    }
                    KeyCode::Char('d') => {
                        if let Some(choice) = selected_choice {
                            match prepare_deletion(&profiles[choice.profile], &choice.instance) {
                                Ok(saved) => {
                                    deletion = Some(DeletePrompt {
                                        choice: choice.clone(),
                                        saved,
                                        error: None,
                                    })
                                }
                                Err(error) => status = Some(error.to_string()),
                            }
                        }
                    }
                    KeyCode::Char('c') => {
                        if let Some(choice) = selected_choice {
                            if choice.instance.starts_with("e-") {
                                status = Some(
                                    "Ephemeral instances have no saved entry directory; \
                                     use `nk launch --cwd DIR`"
                                        .into(),
                                );
                                continue;
                            }
                            let profile = &profiles[choice.profile];
                            match DirectoryPrompt::open(
                                profile,
                                choice,
                                guest_completion(profile, choice),
                                instance_control(profile, choice),
                            ) {
                                Ok(input) => directory_prompt = Some(input),
                                Err(error) => status = Some(error.to_string()),
                            }
                        }
                    }
                    _ => (),
                }
            }
            // Avoid re-querying systemd for every frame or cursor movement.
            if prompt.is_none()
                && deletion.is_none()
                && directory_prompt.is_none()
                && refreshed.elapsed() >= Duration::from_secs(2)
            {
                (entries, usage, directories) = refresh(profiles, &mut monitor)?;
                refreshed = Instant::now();
            }
        }
    });
    std::panic::set_hook(hook);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn child_search_keeps_a_nonselectable_parent_for_context() {
        let profile = |name: &str| Profile {
            dir: Default::default(),
            values: [("name".into(), name.into())].into(),
            mounts: vec![],
            host_environment: vec![],
            session_rules: vec![],
            system_rules: vec![],
            pasta: vec![],
        };
        let profiles = [profile("dev"), profile("Steam")];
        let entries = [
            Choice {
                profile: 0,
                instance: "main".into(),
                state: InstanceState {
                    running: true,
                    stopping: false,
                },
            },
            Choice {
                profile: 0,
                instance: "n-project".into(),
                state: InstanceState::default(),
            },
            Choice {
                profile: 1,
                instance: "main".into(),
                state: InstanceState::default(),
            },
        ];

        let steam = visible_rows(&entries, &profiles, "STEAM");
        assert_eq!(steam[0].entry, 2);
        assert_eq!(steam[0].highlights, vec![0..5]);
        for (query, parent_hits, child_hit) in [
            ("project", vec![], 2..9),
            ("dev n-pro", std::iter::once(0..3).collect(), 0..5),
        ] {
            assert_eq!(
                visible_rows(&entries, &profiles, query),
                [
                    VisibleRow {
                        entry: 0,
                        branch: Branch::Profile,
                        matches: false,
                        label: Cow::Borrowed("dev"),
                        highlights: parent_hits,
                    },
                    VisibleRow {
                        entry: 1,
                        branch: Branch::LastChild,
                        matches: true,
                        label: Cow::Borrowed("n-project"),
                        highlights: vec![child_hit],
                    },
                ]
            );
        }
        let mains = visible_rows(&entries, &profiles, "main");
        assert_eq!(mains[0].label, "dev main");
        assert_eq!(mains[0].highlights, vec![4..8]);
        assert!(visible_rows(&entries, &profiles, "missing").is_empty());
    }

    #[test]
    fn folding_keeps_the_selected_profile_and_marks_only_hidden_children() {
        let entries =
            [(0, "main"), (0, "n-project"), (1, "main")].map(|(profile, instance)| Choice {
                profile,
                instance: instance.into(),
                state: InstanceState::default(),
            });
        let mut collapsed = [false; 2];
        let row = |entry, branch, label| VisibleRow {
            entry,
            branch,
            label: Cow::Borrowed(label),
            matches: true,
            highlights: vec![],
        };
        let mut rows = vec![
            row(0, Branch::Profile, "dev"),
            row(1, Branch::LastChild, "n-project"),
            row(2, Branch::Profile, "Steam"),
        ];
        let expected = [
            row(0, Branch::Profile, "▸ dev"),
            row(2, Branch::Profile, "Steam"),
        ];
        assert_eq!(fold_key(KeyCode::Left, &entries, 0, &mut collapsed), 0);
        fold_rows(&mut rows, &entries, &collapsed);
        assert_eq!(rows, expected);
        assert_eq!(fold_key(KeyCode::Right, &entries, 0, &mut collapsed), 0);
        assert_eq!(collapsed, [false, false]);
        assert_eq!(fold_key(KeyCode::Char(' '), &entries, 1, &mut collapsed), 1);
        assert_eq!(collapsed, [true, true]);
        assert_eq!(fold_key(KeyCode::Char(' '), &entries, 1, &mut collapsed), 2);
        assert_eq!(collapsed, [false, false]);
    }

    #[test]
    fn a_previous_instance_maps_to_its_row_or_collapsed_group() {
        let entries = [
            (0, "main"),
            (0, "n-a"),
            (1, "main"),
            (1, "n-b"),
            (2, "main"),
        ]
        .map(|(profile, instance)| Choice {
            profile,
            instance: instance.into(),
            state: InstanceState::default(),
        });
        for (collapsed, rows) in [
            ([false, false, false], [0, 1, 2, 3, 4]),
            ([true, false, false], [0, 0, 1, 2, 3]),
            ([true, true, true], [0, 0, 1, 1, 2]),
        ] {
            assert_eq!(
                [0, 1, 2, 3, 4].map(|index| folded_row(&entries, index, &collapsed)),
                rows
            );
        }
    }

    #[test]
    fn named_instance_uses_the_selected_template_and_checks_duplicates() {
        let mut prompt = NamePrompt {
            profile: 1,
            name: "my-project".into(),
            error: None,
        };
        let existing = Choice {
            profile: 0,
            instance: "n-my-project".into(),
            state: InstanceState::default(),
        };
        let choice = prompt.submit(&[existing]).unwrap();
        assert_eq!(choice.profile, 1);
        assert_eq!(choice.instance, "n-my-project");
        assert!(!choice.state.running);
        assert!(prompt.submit(&[choice]).is_err());

        for invalid in [
            "",
            "../escape",
            "two words",
            "Uppercase",
            "0123456789012345678901234",
        ] {
            prompt.name = invalid.into();
            assert!(prompt.submit(&[]).is_err(), "{invalid}");
        }
    }

    #[test]
    fn collapsed_usage_counts_children_and_rounds_only_after_summing() {
        let mut entries = ["main", "n-a", "n-b"].map(|instance| Choice {
            profile: 0,
            instance: instance.into(),
            state: InstanceState {
                running: instance != "main",
                stopping: false,
            },
        });
        let mut samples = [0, 60, 90].map(|seconds| Usage {
            uptime_seconds: Some(seconds),
            cpu_percent: Some(0.04),
            ram_bytes: Some(1065),
            swap_bytes: Some(512),
            ..Usage::default()
        });
        let (status, total) = group_summary(&entries, &samples);
        assert_eq!(
            status,
            Span::styled(" ● 2/3 running", Style::new().fg(Color::Green))
        );
        assert_eq!(total.uptime_seconds, Some(90));
        assert_eq!(total.cpu_percent, Some(0.08));
        assert_eq!(total.ram_bytes, Some(2130));
        assert_eq!(format_bytes(total.ram_bytes), "2.1 KiB");
        assert_eq!(total.swap_bytes, Some(1024));

        entries[0].state.running = true;
        samples[0].cpu_percent = None;
        samples[0].ram_bytes = Some(u64::MAX);
        let (status, total) = group_summary(&entries, &samples);
        assert_eq!(status.content, " ● 3/3 running");
        assert_eq!(total.cpu_percent, None);
        assert_eq!(total.ram_bytes, None);
        assert_eq!(total.swap_bytes, Some(1536));
        for entry in &mut entries {
            entry.state.running = false;
        }
        let (status, total) = group_summary(&entries, &samples);
        assert_eq!(status.content, " ○ 0/3 running");
        assert_eq!(total.cpu_percent, None);
        assert_eq!(total.swap_bytes, None);
        assert_eq!(total.ram_bytes, None);
        assert_eq!(total.uptime_seconds, None);
    }

    #[test]
    fn collapsed_status_shows_a_stopping_member_in_any_state() {
        // A queued stop is still running; a deactivating unit is not.
        for (running, status) in [(true, " ◌ 2/2 running"), (false, " ◌ 1/2 running")] {
            let entries = [("main", true, false), ("n-a", running, true)].map(
                |(instance, running, stopping)| Choice {
                    profile: 0,
                    instance: instance.into(),
                    state: InstanceState { running, stopping },
                },
            );
            assert_eq!(
                group_summary(&entries, &[Usage::default(), Usage::default()]).0,
                Span::styled(status, Style::new().fg(Color::Yellow))
            );
        }
    }

    #[test]
    fn status_markers_take_the_same_space() {
        let states = [
            (
                InstanceState {
                    running: true,
                    stopping: false,
                },
                "● running",
            ),
            (
                InstanceState {
                    running: true,
                    stopping: true,
                },
                "◌ stopping…",
            ),
            (InstanceState::default(), "○ stopped"),
        ];
        for (state, label) in states {
            let span = status_span(state);
            assert_eq!(span.content.trim(), label);
            assert_eq!(span.width(), STATUS_WIDTH + 1);
        }
    }

    #[test]
    fn a_wide_list_leaves_the_directory_what_the_stats_do_not_show() {
        let profiles = [Profile {
            dir: Default::default(),
            values: [("name".into(), "dev".into())].into(),
            mounts: vec![],
            host_environment: vec![],
            session_rules: vec![],
            system_rules: vec![],
            pasta: vec![],
        }];
        let entries = [Choice {
            profile: 0,
            instance: "main".into(),
            state: InstanceState::default(),
        }];
        let directories = [Some("~/infrastructure")];
        // Marker, "Sandbox", gap, status and the four stats take
        // 2 + 7 + 1 + 11 + 4 × 11 = 65 cells. The directory gets the rest,
        // however many more stats would fit in it.
        for width in [65 + 2 + 16, 120, 300] {
            let columns = Columns::fit(
                width,
                &profiles,
                &entries,
                &[],
                &directories,
                STATUS_WIDTH,
                false,
            );
            assert_eq!(columns.stats_count, 4, "{width}");
            let row = format!(
                "  {:<7} {:<STATUS_WIDTH$}{}{}",
                "dev",
                "",
                columns.stats("1", "2", "3", "4", false, false),
                columns.directory(directories[0]).unwrap(),
            );
            assert_eq!(row.width(), 65 + 2 + 16, "{width}");
            assert!(row.ends_with("  ~/infrastructure"), "{width}");
        }
    }

    #[test]
    fn the_fold_marker_takes_two_cells_of_the_name_column() {
        let row = VisibleRow {
            entry: 0,
            branch: Branch::Profile,
            matches: true,
            label: "▸ long-profile".into(),
            highlights: vec![],
        };
        let columns = Columns::fit(100, &[], &[], &[row], &[], 13, true);
        assert_eq!(columns.name, "▸ long-profile".width());
    }

    #[test]
    fn summary_symbols_align_with_unmarked_values_and_skip_missing_samples() {
        let columns = Columns::fit(100, &[], &[], &[], &[], 14, true);
        assert_eq!(
            columns.stats("1023.9 MiB", "0 B", "24m 17s", "6.7%", true, true),
            "    ⬆ 24m 17s       ∑ 6.7% ∑ 1023.9 MiB        ∑ 0 B"
        );
        assert_eq!(
            columns.stats("1023.9 MiB", "0 B", "24m 17s", "6.7%", true, false),
            "    ↑ 24m 17s       ∑ 6.7% ∑ 1023.9 MiB        ∑ 0 B"
        );
        assert_eq!(
            columns.stats("1023.9 MiB", "0 B", "24m 17s", "6.7%", false, true),
            "      24m 17s         6.7%   1023.9 MiB          0 B"
        );
        assert_eq!(
            columns.stats("—", "—", "—", "—", true, true),
            "            —".repeat(4)
        );
    }

    #[test]
    fn long_directories_lose_their_start_to_an_ellipsis() {
        for (directory, width, expected) in [
            ("~/infrastructure", 16, "~/infrastructure"),
            ("~/infrastructure", 30, "~/infrastructure"),
            ("~/infrastructure", 15, "…infrastructure"),
            ("~/infrastructure", 11, "…astructure"),
            ("/srv/café", 6, "…/café"),
            // Whole components go first, so no name shows cut.
            ("~/a/bcdef/project", 16, "…/bcdef/project"),
            ("~/a/bcdef/project", 12, "…/project"),
            ("~/a/bcdef/project", 9, "…/project"),
            ("~/a/project/", 10, "…/project/"),
            // Only when not even the last component fits are characters cut.
            // A wide character that does not fit leaves its cells empty.
            ("~/日本語", 6, "…本語"),
            ("~/日本語", 4, "…語"),
            ("~/日本語", 5, "…本語"),
        ] {
            assert_eq!(
                shorten_start(directory, width),
                expected,
                "{directory} {width}"
            );
        }
    }

    #[test]
    fn a_directory_shortens_to_its_last_component_at_most() {
        for (directory, expected) in [
            ("~/infrastructure", "…/infrastructure".width()),
            ("~/a/b/project", "…/project".width()),
            ("~/a/project/", "…/project/".width()),
            ("/etc", "/etc".width()),
            ("~/cv", "~/cv".width()),
            ("~", 1),
            ("/", 1),
            ("relative", "relative".len()),
        ] {
            assert_eq!(narrowest(directory), expected, "{directory}");
        }
    }

    #[test]
    fn the_directory_column_needs_its_header_and_every_last_component() {
        // Nothing saved: no column.
        assert_eq!(Columns::directory_width(80, &[None, None]), None);
        // Short values still need room for the header.
        assert_eq!(Columns::directory_width(8, &[Some("~/cv"), None]), None);
        assert_eq!(Columns::directory_width(9, &[Some("~/cv"), None]), Some(9));
        // `~/a/b/project` may shorten to `…/project`; `~/infrastructure` may not.
        let directories = [Some("~/a/b/project"), Some("~/infrastructure"), None];
        assert_eq!(Columns::directory_width(15, &directories), None);
        assert_eq!(Columns::directory_width(16, &directories), Some(16));
        let columns = Columns {
            name: 0,
            stat_width: Columns::STAT_WIDTH,
            stats_count: 0,
            directory: Some(10),
        };
        assert_eq!(
            columns.directory(Some("~/a/b/project")).as_deref(),
            Some("  …/project")
        );
        assert_eq!(columns.directory(None), None);
        assert_eq!(columns.directory_header(), "  Directory");
    }
}
