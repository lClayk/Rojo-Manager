//! Pure view logic: how engine state maps onto labels, buttons, and validation. Kept out of the
//! views so it can be tested without a window.

use std::collections::HashSet;

use rojo_manager_core::config::{MAX_IDLE_CLOSE, PlaceLink, Settings};
use rojo_manager_core::manager::{ProjectView, ServerState, SyncSummary};
use rojo_manager_core::pull::Pulled;
use rojo_manager_core::studio::FoundMcp;
use rojo_manager_core::tooling::{StudioPlugin, bridge_outdated};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusColor {
    Idle,
    Yellow,
    Green,
    Blue,
    Red,
}

/// What the main row button does in each state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MainAction {
    Start,
    Stop,
    Cancel,
    Kill,
}

impl MainAction {
    pub fn label(self) -> &'static str {
        match self {
            MainAction::Start => "Start",
            MainAction::Stop => "Stop",
            MainAction::Cancel => "Cancel",
            MainAction::Kill => "Kill",
        }
    }
}

pub struct RowStatus {
    pub label: &'static str,
    pub color: StatusColor,
    pub action: MainAction,
    pub tip: &'static str,
}

pub fn row_status(state: ServerState) -> RowStatus {
    let (label, color, action, tip) = match state {
        ServerState::Off => ("Stopped", StatusColor::Idle, MainAction::Start, "Server stopped."),
        ServerState::Starting => ("Starting", StatusColor::Yellow, MainAction::Cancel, "Rojo is starting."),
        ServerState::Serving => ("Serving", StatusColor::Yellow, MainAction::Stop, "Rojo is waiting for a connection."),
        ServerState::Connected => ("Connected", StatusColor::Green, MainAction::Stop, "Rojo has an active connection."),
        ServerState::External => (
            "Existing",
            StatusColor::Blue,
            MainAction::Stop,
            "Rojo started outside this manager, or kept running through a manager restart.",
        ),
        ServerState::Blocked => (
            "Port busy",
            StatusColor::Red,
            MainAction::Kill,
            "Another application is using this port. Kill it, or change this project's port.",
        ),
    };
    RowStatus { label, color, action, tip }
}

/// A server this app is running or launching; stopping or removing it affects Rojo.
pub fn is_active(state: ServerState) -> bool {
    !matches!(state, ServerState::Off | ServerState::Blocked)
}

pub fn can_start_all(projects: &[ProjectView]) -> bool {
    projects.iter().any(|p| p.state == ServerState::Off)
}

pub fn can_stop_all(projects: &[ProjectView]) -> bool {
    projects.iter().any(|p| is_active(p.state))
}

/// Footer line: "3 projects · 2 running · 1 connected".
pub fn summary(projects: &[ProjectView]) -> String {
    tally(&projects.iter().map(|p| p.state).collect::<Vec<_>>(), "project")
}

/// A group header's line: "2 places · 1 running", with `noun` "place".
pub fn group_summary(projects: &[&ProjectView], noun: &str) -> String {
    tally(&projects.iter().map(|p| p.state).collect::<Vec<_>>(), noun)
}

fn tally(states: &[ServerState], noun: &str) -> String {
    let running = states.iter().filter(|state| state.running()).count();
    let connected = states.iter().filter(|state| **state == ServerState::Connected).count();
    let plural = if states.len() == 1 { "" } else { "s" };
    let mut parts = vec![format!("{} {noun}{plural}", states.len()), format!("{running} running")];
    if connected > 0 {
        parts.push(format!("{connected} connected"));
    }
    parts.join("  ·  ")
}

/// One entry of the project list.
pub enum ListItem<'a> {
    Project(&'a ProjectView),
    /// Two or more projects linked to places of one experience, listed where its first one is.
    Experience {
        universe_id: u64,
        name: String,
        projects: Vec<&'a ProjectView>,
    },
}

/// The list in project order; with `group`, places of the same experience gather under one header.
/// Lanes are left out: they show under the project they were made from (see `lanes_of`), or on
/// their own once it is gone.
pub fn list_items(projects: &[ProjectView], group: bool) -> Vec<ListItem<'_>> {
    let has_parent =
        |p: &ProjectView| p.lane.as_ref().is_some_and(|lane| projects.iter().any(|other| other.name == lane.parent));
    let projects: Vec<&ProjectView> = projects.iter().filter(|p| !has_parent(p)).collect();
    let universe = |p: &ProjectView| p.place.as_ref()?.published().map(|place| place.universe_id).filter(|_| group);
    let (mut items, mut grouped) = (Vec::new(), HashSet::new());
    for &project in &projects {
        let Some(id) = universe(project) else {
            items.push(ListItem::Project(project));
            continue;
        };
        if grouped.contains(&id) {
            continue;
        }
        let members: Vec<&ProjectView> = projects.iter().copied().filter(|p| universe(p) == Some(id)).collect();
        if members.len() < 2 {
            items.push(ListItem::Project(project));
            continue;
        }
        grouped.insert(id);
        let name = members.iter().find_map(|p| p.experience.clone()).unwrap_or_else(|| format!("Experience {id}"));
        items.push(ListItem::Experience { universe_id: id, name, projects: members });
    }
    items
}

/// The lanes made from this project.
pub fn lanes_of<'a>(projects: &'a [ProjectView], parent: &str) -> Vec<&'a ProjectView> {
    projects.iter().filter(|p| p.lane.as_ref().is_some_and(|lane| lane.parent == parent)).collect()
}

/// A lane row's label: "Lane", with the label it was made with.
pub fn lane_label(project: &ProjectView) -> Option<String> {
    let lane = project.lane.as_ref()?;
    Some(match &lane.holder {
        Some(holder) => format!("Lane: {holder}"),
        None => "Lane".into(),
    })
}

/// How long ago a Unix time was, for the backups list: "just now", "5 min ago", "3 h ago", "2 days ago".
pub fn ago(now: u64, then: u64) -> String {
    match now.saturating_sub(then) {
        0..60 => "just now".into(),
        seconds @ 60..3600 => format!("{} min ago", seconds / 60),
        seconds @ 3600..86400 => format!("{} h ago", seconds / 3600),
        seconds if seconds < 2 * 86400 => "1 day ago".into(),
        seconds => format!("{} days ago", seconds / 86400),
    }
}

/// A backup's line: "2 instances: Workspace.Map, Workspace.Tree", plus what could not be copied.
pub fn backup_paths(paths: &[String], skipped: &[String]) -> String {
    let shown: Vec<&str> = paths.iter().take(3).map(String::as_str).collect();
    let more = paths.len().saturating_sub(shown.len());
    let noun = if paths.len() == 1 { "instance" } else { "instances" };
    let mut line = format!("{} {noun}: {}", paths.len(), shown.join(", "));
    if more > 0 {
        line.push_str(&format!(", +{more}"));
    }
    if !skipped.is_empty() {
        line.push_str(&format!(" ({} not copied: {})", skipped.len(), skipped.join(", ")));
    }
    line
}

/// The parts of a pending sync's line, each with whether it is a warning: removals first, since
/// they delete what exists only in Studio. An older bridge sends no summary.
pub fn sync_parts(summary: Option<&SyncSummary>) -> Vec<(String, bool)> {
    let Some(summary) = summary else {
        return vec![("update the bridge to see what it changes".into(), false)];
    };
    let mut parts = Vec::new();
    if summary.removed.count > 0 {
        parts.push((format!("{} removed, found only in Studio", summary.removed.count), true));
    }
    for (count, verb) in [(summary.added.count, "added"), (summary.changed.count, "changed")] {
        if count > 0 {
            parts.push((format!("{count} {verb}"), false));
        }
    }
    parts
}

/// A pending sync's paths, for its tooltip: one line per kind of change.
pub fn sync_paths(summary: &SyncSummary) -> String {
    let kinds = [("Removed", &summary.removed), ("Added", &summary.added), ("Changed", &summary.changed)];
    let lines = kinds.iter().filter(|(_, changes)| changes.count > 0).map(|(label, changes)| {
        let more = changes.count.saturating_sub(changes.paths.len() as u64);
        let more = if more > 0 { format!(" and {more} more") } else { String::new() };
        format!("{label}: {}{more}", changes.paths.join(", "))
    });
    lines.collect::<Vec<_>>().join("\n")
}

/// The project's tool badges the person chose to show.
pub fn visible_badges<'a>(badges: &'a [String], settings: &Settings) -> Vec<&'a str> {
    let shown = |badge: &str| match badge {
        "Wally" => settings.show_wally,
        "Rokit" => settings.show_rokit,
        "Aftman" => settings.show_aftman,
        _ => false,
    };
    badges.iter().map(String::as_str).filter(|badge| shown(badge)).collect()
}

pub fn badge_tip(badge: &str) -> &'static str {
    if badge == "Wally" {
        "Install this project's Wally packages"
    } else {
        "Install this project's pinned tools (Rokit also supports Aftman)"
    }
}

/// The place editor's text for a project's place: its ID, "local", or empty.
pub fn place_text(place: Option<&PlaceLink>) -> String {
    match place {
        Some(PlaceLink::Published(place)) => place.place_id.to_string(),
        Some(PlaceLink::Local(_)) => "local".into(),
        None => String::new(),
    }
}

/// Port editor input: whole numbers 1-65535 only.
pub fn parse_port(text: &str) -> Result<u16, &'static str> {
    let text = text.trim();
    match text.parse::<u16>() {
        Ok(port) if port > 0 && text.bytes().all(|b| b.is_ascii_digit()) => Ok(port),
        _ => Err("Port must be 1-65535"),
    }
}

/// The idle close link's text: "Idle close 30 min", or "Idle close off".
pub fn idle_close_label(minutes: Option<u32>) -> String {
    match minutes {
        Some(minutes) => format!("Idle close {minutes} min"),
        None => "Idle close off".into(),
    }
}

/// Idle close editor input: whole minutes up to a week; empty or 0 turns it off.
pub fn parse_idle_close(text: &str) -> Result<u32, &'static str> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(0);
    }
    match text.parse::<u32>() {
        Ok(minutes) if minutes <= MAX_IDLE_CLOSE && text.bytes().all(|b| b.is_ascii_digit()) => Ok(minutes),
        _ => Err("Idle close is a number of minutes, up to 10080"),
    }
}

/// What a pull did: "3 files written, 1 removed", and Rojo's state in Studio when it did not
/// connect again.
pub fn pull_summary(pulled: &Pulled) -> String {
    let files = |count: usize| if count == 1 { "1 file".to_string() } else { format!("{count} files") };
    let summary = match (pulled.written.len(), pulled.removed.len()) {
        (written, 0) => format!("{} written", files(written)),
        (0, removed) => format!("{} removed", files(removed)),
        (written, removed) => format!("{} written, {removed} removed", files(written)),
    };
    match &pulled.rojo {
        Some(rojo) => format!("{summary}. Rojo in Studio: {rojo}"),
        None => summary,
    }
}

/// The question before a pull writes anything, listing the first files; None when nothing would change.
pub fn pull_question(project: &str, preview: &Pulled) -> Option<String> {
    if preview.is_empty() {
        return None;
    }
    let list = |label: &str, paths: &[String]| {
        let shown: Vec<&str> = paths.iter().take(6).map(String::as_str).collect();
        let more = paths.len() - shown.len();
        let more = if more > 0 { format!(", and {more} more") } else { String::new() };
        (!paths.is_empty()).then(|| format!("\n{label}: {}{more}", shown.join(", ")))
    };
    let mut message = format!("Write Studio's version of {project}'s synced folders into its files?");
    message.extend(list("Removed", &preview.removed));
    message.extend(list("Written", &preview.written));
    if !preview.missing.is_empty() {
        message.push_str(&format!("\nNot in Studio, left alone: {}", preview.missing.join(", ")));
    }
    Some(message)
}

/// Split a path so the parent can truncate while the folder name (with its separator) stays visible.
pub fn split_path(path: &str) -> (&str, &str) {
    let trimmed = path.trim_end_matches(['\\', '/']);
    match trimmed.rfind(['\\', '/']) {
        Some(cut) => trimmed.split_at(cut),
        None => ("", trimmed),
    }
}

pub const LOG_CAP: usize = 2000;

/// Append lines newer than the last one held (backlog and live events overlap), keeping the newest `cap`.
pub fn merge_log(lines: &mut Vec<(u64, String)>, added: impl IntoIterator<Item = (u64, String)>, cap: usize) {
    let last = lines.last().map(|(seq, _)| *seq);
    lines.extend(added.into_iter().filter(|(seq, _)| last.is_none_or(|last| *seq > last)));
    if lines.len() > cap {
        lines.drain(..lines.len() - cap);
    }
}

/// Which notice goes when too many show, given whether each stays until dismissed (a problem or an
/// update), oldest first: the oldest info, even a new one, so info never pushes out one that stays;
/// with none, the oldest.
pub fn notice_to_drop(lasting: impl IntoIterator<Item = bool>) -> usize {
    lasting.into_iter().position(|lasting| !lasting).unwrap_or(0)
}

/// The Studio plugin row in Settings > Agents.
#[derive(Debug, PartialEq, Eq)]
pub struct PluginRow {
    pub hint: String,
    /// The hint is a problem to fix.
    pub warn: bool,
    pub button: &'static str,
    /// The button is the suggested next step.
    pub primary: bool,
}

/// `rojo` is the installed Rojo's `--version` output, once read.
pub fn plugin_row(plugin: &StudioPlugin, rojo: Option<&str>, installing: bool) -> PluginRow {
    let row = |hint: String, warn, button, primary| PluginRow { hint, warn, button, primary };
    if installing {
        return row("Installing. Follow the terminal window.".into(), false, "Installing", false);
    }
    match plugin {
        StudioPlugin::Missing => {
            row("Lets agents connect and disconnect Rojo in Studio.".into(), false, "Install", true)
        }
        StudioPlugin::Official => row(
            "The plain Rojo plugin is installed. Add the bridge so agents can use it.".into(),
            false,
            "Add bridge",
            true,
        ),
        StudioPlugin::Bridge { built } => match (bridge_outdated(plugin, rojo), built) {
            (Some(hint), _) => row(hint, true, "Update", true),
            (None, built) => row(
                format!(
                    "Installed for Rojo {}. Updating Rojo here updates it too.",
                    built.as_ref().map_or("", |built| built.rojo.as_str())
                ),
                false,
                "Reinstall",
                false,
            ),
        },
    }
}

/// "Rojo 7.4.4" -> "7.4.4": the `--version` output without the tool name.
pub fn version_number(output: &str) -> &str {
    let output = output.trim();
    output.split_once(char::is_whitespace).map_or(output, |(_, rest)| rest.trim_start())
}

/// Which of the other Studio MCPs agents have offer a tool like Rojo Manager's agent tool `tool`:
/// "Also in robloxstudio-mcp", or "Also in both" (or "all") when every one does. None when none does.
pub fn overlap(tool: &str, mcps: &[FoundMcp]) -> Option<String> {
    let names: Vec<&str> =
        mcps.iter().filter(|found| found.mcp.counterpart(tool).is_some()).map(|found| found.mcp.name()).collect();
    match names.len() {
        0 => None,
        count if count == mcps.len() && count > 1 => {
            Some(format!("Also in {}", if count == 2 { "both" } else { "all" }))
        }
        _ => Some(format!("Also in {}", names.join(" and "))),
    }
}

/// The other Studio MCPs agents have, for a sentence, grouped by agent: "robloxstudio-mcp and
/// Studio's built-in MCP in Claude Code". None when there are none.
pub fn found_mcps(mcps: &[FoundMcp]) -> Option<String> {
    let mut agents: Vec<(&str, Vec<&str>)> = Vec::new();
    for found in mcps {
        match agents.iter_mut().find(|(agent, _)| *agent == found.agent) {
            Some((_, names)) => names.push(found.mcp.name()),
            None => agents.push((&found.agent, vec![found.mcp.name()])),
        }
    }
    let parts: Vec<String> =
        agents.iter().map(|(agent, names)| format!("{} in {agent}", names.join(" and "))).collect();
    (!parts.is_empty()).then(|| parts.join(", and "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rojo_manager_core::config::{Lane, LocalPlace, Place};
    use rojo_manager_core::studio::StudioMcp;
    use rojo_manager_core::tooling::BRIDGE_VERSION;

    fn project(state: ServerState) -> ProjectView {
        ProjectView {
            name: "A".into(),
            path: "C:\\Games\\A".into(),
            project_file: "default.project.json".into(),
            port: 34872,
            autostart: false,
            auto_connect: false,
            place: None,
            sourcemap: false,
            lane: None,
            pending_sync: None,
            idle_close: None,
            studio_open: false,
            studio_hidden: false,
            backups: vec![],
            experience: None,
            state,
            badges: vec![],
        }
    }

    #[test]
    fn places_of_one_experience_share_a_header_where_the_first_one_was() {
        let linked = |name: &str, universe_id, experience: Option<&str>| ProjectView {
            name: name.into(),
            place: Some(PlaceLink::Published(Place { place_id: 1, universe_id })),
            experience: experience.map(Into::into),
            ..project(ServerState::Off)
        };
        let lane = |name: &str, parent: &str| ProjectView {
            name: name.into(),
            place: Some(PlaceLink::Local(LocalPlace { file: format!("{name}.rbxl") })),
            lane: Some(Lane { parent: parent.into(), holder: Some("lane B".into()) }),
            ..project(ServerState::Off)
        };
        let projects = [
            project(ServerState::Off),
            lane("Lobby-fix", "Lobby"),
            lane("Orphan", "Gone"),
            linked("Lobby", 7, None),
            linked("Solo", 8, None),
            linked("Arena", 7, Some("Game")),
        ];
        let shape = |group| -> Vec<String> {
            list_items(&projects, group)
                .iter()
                .map(|item| match item {
                    ListItem::Project(p) => p.name.clone(),
                    ListItem::Experience { name, projects, .. } => {
                        format!("{name}: {}", projects.iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join(", "))
                    }
                })
                .collect()
        };
        assert_eq!(shape(true), ["A", "Orphan", "Game: Lobby, Arena", "Solo"]);
        assert_eq!(shape(false), ["A", "Orphan", "Lobby", "Solo", "Arena"]);
        let lanes = lanes_of(&projects, "Lobby");
        assert_eq!(lanes.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["Lobby-fix"]);
        assert_eq!(lane_label(lanes[0]).as_deref(), Some("Lane: lane B"));
    }

    #[test]
    fn backups_read_as_age_and_paths() {
        assert_eq!(
            [ago(1000, 990), ago(1000, 700), ago(10000, 2000), ago(200000, 0)],
            ["just now", "5 min ago", "2 h ago", "2 days ago"]
        );
        let paths: Vec<String> = ["Workspace.A", "Workspace.B", "Workspace.C", "Workspace.D"].map(Into::into).into();
        assert_eq!(
            backup_paths(&paths, &["Workspace.Terrain".into()]),
            "4 instances: Workspace.A, Workspace.B, Workspace.C, +1 (1 not copied: Workspace.Terrain)"
        );
        assert_eq!(backup_paths(&paths[..1], &[]), "1 instance: Workspace.A");
    }

    #[test]
    fn summary_counts_running_and_connected() {
        let projects = [project(ServerState::Serving), project(ServerState::Connected), project(ServerState::Off)];
        assert_eq!(summary(&projects), "3 projects  ·  2 running  ·  1 connected");
        assert_eq!(summary(&projects[2..]), "1 project  ·  0 running");
    }

    #[test]
    fn start_and_stop_all_follow_states() {
        assert!(can_start_all(&[project(ServerState::Off)]));
        assert!(!can_start_all(&[project(ServerState::Blocked)]));
        assert!(can_stop_all(&[project(ServerState::Starting)]));
        assert!(!can_stop_all(&[project(ServerState::Off), project(ServerState::Blocked)]));
    }

    #[test]
    fn blocked_rows_offer_kill() {
        assert_eq!(row_status(ServerState::Blocked).action, MainAction::Kill);
        assert_eq!(row_status(ServerState::Starting).action.label(), "Cancel");
    }

    #[test]
    fn ports_are_whole_numbers_in_range() {
        assert_eq!(parse_port(" 34872 "), Ok(34872));
        for text in ["0", "65536", "-1", "+80", "8.5", "", "abc"] {
            assert!(parse_port(text).is_err(), "{text}");
        }
    }

    #[test]
    fn idle_close_is_whole_minutes_and_empty_or_zero_turns_it_off() {
        assert_eq!((parse_idle_close(""), parse_idle_close(" 0 "), parse_idle_close("30")), (Ok(0), Ok(0), Ok(30)));
        for text in ["-1", "1.5", "10081", "soon"] {
            assert!(parse_idle_close(text).is_err(), "{text}");
        }
    }

    #[test]
    fn a_pull_asks_with_removals_first_and_not_at_all_when_nothing_changes() {
        let paths = |count: usize| (0..count).map(|n| format!("src/{n}.luau")).collect::<Vec<_>>();
        let pulled = |written, removed| Pulled {
            preview: true,
            written,
            removed,
            missing: vec!["Workspace.Map".into()],
            rojo: None,
        };
        assert_eq!(pull_question("Game", &pulled(vec![], vec![])), None);
        let question = pull_question("Game", &pulled(paths(8), paths(1))).unwrap();
        let lines: Vec<&str> = question.lines().collect();
        assert_eq!(lines[1], "Removed: src/0.luau");
        assert!(lines[2].starts_with("Written: src/0.luau") && lines[2].ends_with(", and 2 more"));
        assert_eq!(lines[3], "Not in Studio, left alone: Workspace.Map");
        assert_eq!(pull_summary(&pulled(paths(3), paths(1))), "3 files written, 1 removed");
        assert_eq!(pull_summary(&pulled(paths(1), vec![])), "1 file written");
        let waiting = Pulled { rojo: Some("Confirming".into()), ..pulled(vec![], paths(2)) };
        assert_eq!(pull_summary(&waiting), "2 files removed. Rojo in Studio: Confirming");
    }

    #[test]
    fn paths_split_before_the_folder() {
        assert_eq!(split_path("C:\\Games\\Lobby\\"), ("C:\\Games", "\\Lobby"));
        assert_eq!(split_path("Lobby"), ("", "Lobby"));
    }

    #[test]
    fn logs_merge_by_sequence_and_cap() {
        let mut lines = vec![(1, "a".to_string()), (2, "b".to_string())];
        merge_log(&mut lines, [(2, "b".to_string()), (3, "c".to_string()), (4, "d".to_string())], 3);
        assert_eq!(lines.iter().map(|(seq, _)| *seq).collect::<Vec<_>>(), [2, 3, 4]);
    }

    #[test]
    fn info_goes_before_lasting_notices() {
        assert_eq!(notice_to_drop([true, false, false, false]), 1);
        assert_eq!(notice_to_drop([true, true, true, false]), 3);
        assert_eq!(notice_to_drop([true, true, true, true]), 0);
    }

    #[test]
    fn badges_follow_settings() {
        let settings = Settings { show_wally: false, ..Settings::default() };
        assert_eq!(visible_badges(&["Wally".into(), "Rokit".into()], &settings), ["Rokit"]);
    }

    #[test]
    fn the_plugin_row_asks_for_an_update_when_rojo_or_the_bridge_changed() {
        let bridge = |rojo: &str, bridge| StudioPlugin::Bridge {
            built: Some(rojo_manager_core::tooling::BridgeBuild { rojo: rojo.into(), bridge }),
        };
        let row = plugin_row(&bridge("7.6.1", BRIDGE_VERSION), Some("Rojo 7.7.0"), false);
        assert_eq!(
            (row.hint.as_str(), row.button, row.warn),
            (
                "The Studio bridge was built for Rojo 7.6.1, but Rojo 7.7.0 is installed. Update to match.",
                "Update",
                true
            )
        );
        assert_eq!(plugin_row(&bridge("7.7.0", BRIDGE_VERSION - 1), Some("Rojo 7.7.0"), false).button, "Update");
        assert_eq!(plugin_row(&bridge("7.7.0", BRIDGE_VERSION), Some("Rojo 7.7.0"), false).button, "Reinstall");
        assert_eq!(plugin_row(&bridge("7.7.0", BRIDGE_VERSION), None, false).button, "Reinstall");
    }

    #[test]
    fn a_pending_sync_lists_removals_first_and_counts_what_is_not_listed() {
        use rojo_manager_core::manager::Changes;
        let changes = |count, paths: &[&str]| Changes { count, paths: paths.iter().map(|p| p.to_string()).collect() };
        let summary = SyncSummary {
            removed: changes(3, &["Workspace.Map", "Workspace.Spawn"]),
            added: changes(12, &["ServerScriptService.Main"]),
            changed: changes(0, &[]),
        };
        let parts = sync_parts(Some(&summary));
        assert_eq!(parts, [("3 removed, found only in Studio".to_string(), true), ("12 added".to_string(), false)]);
        assert_eq!(
            sync_paths(&summary),
            "Removed: Workspace.Map, Workspace.Spawn and 1 more\nAdded: ServerScriptService.Main and 11 more"
        );
        assert_eq!(sync_parts(None)[0].0, "update the bridge to see what it changes");
    }

    #[test]
    fn version_drops_the_tool_name() {
        assert_eq!(version_number("Rojo 7.4.4\n"), "7.4.4");
        assert_eq!(version_number("7.4.4"), "7.4.4");
    }

    #[test]
    fn overlaps_name_the_other_studio_mcps_with_the_tool() {
        let found = |mcp| FoundMcp { mcp, agent: "Codex".into() };
        let both = [found(StudioMcp::RobloxstudioMcp), found(StudioMcp::BuiltIn)];
        assert_eq!(overlap("studio_output", &both).as_deref(), Some("Also in both"));
        assert_eq!(overlap("studio_output", &both[..1]).as_deref(), Some("Also in robloxstudio-mcp"));
        assert_eq!(overlap("close_studio", &both).as_deref(), Some("Also in robloxstudio-mcp"));
        assert_eq!(overlap("close_studio", &both[1..]), None);
        assert_eq!(found_mcps(&both).as_deref(), Some("robloxstudio-mcp and Studio's built-in MCP in Codex"));
        let claude = FoundMcp { mcp: StudioMcp::BuiltIn, agent: "Claude Code".into() };
        assert_eq!(
            found_mcps(&[both[0].clone(), claude]).as_deref(),
            Some("robloxstudio-mcp in Codex, and Studio's built-in MCP in Claude Code")
        );
        assert_eq!(found_mcps(&[]), None);
    }
}
