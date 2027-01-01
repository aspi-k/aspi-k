// SPDX-License-Identifier: AGPL-3.0-or-later

//! Saved window session: the tabs, their split layout, and each pane's profile
//! and working directory.
//!
//! Plain text, one tab per line, so it is easy to inspect and cannot break the
//! app if hand-edited:
//!
//! ```text
//! tab (leaf "profile" "cwd")
//! tab (split h 0.5 (leaf - "/tmp") (leaf - "/"))
//! ```
//!
//! Quoted strings use `\"` and `\\` escapes; `-` means "none".

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::split::Direction;

/// Maximum bytes persisted per pane's scrollback. Older lines are trimmed from
/// the front at a line boundary.
pub const MAX_SCROLLBACK_BYTES: usize = 2 * 1024 * 1024;

static NEXT_PANE_ID: AtomicU64 = AtomicU64::new(0);

/// Generate a fresh stable pane id used to link persisted scrollback and shell
/// state to a restored session leaf.
#[must_use]
pub fn new_pane_id() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let counter = NEXT_PANE_ID.fetch_add(1, Ordering::Relaxed);
    format!("p{}-{nanos}-{counter}", std::process::id())
}

/// Ids become file stems under the config directory; only accept our strict
/// character set so a hand-edited session cannot escape the directory.
#[must_use]
pub fn valid_pane_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 96
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

/// Trim persisted scrollback to the newest `MAX_SCROLLBACK_BYTES`, starting at a
/// complete line and dropping the partial first line after truncation.
#[must_use]
pub fn truncate_scrollback_for_storage(text: &str) -> &str {
    if text.len() <= MAX_SCROLLBACK_BYTES {
        return text;
    }
    let mut start = text.len() - MAX_SCROLLBACK_BYTES;
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    if let Some(newline) = text[start..].find('\n') {
        start += newline + 1;
    }
    &text[start..]
}

/// Directory holding per-pane shell history files (next to config/session).
#[must_use]
pub fn history_dir() -> PathBuf {
    aspi_k_config::default_path().with_file_name("history")
}

/// File extension used for portable per-pane command history restored from
/// cloud sync. It stores a JSON array of command strings and is materialized
/// into the target shell's history file when that pane next spawns.
pub const SYNCED_HISTORY_EXTENSION: &str = "synced_history";

/// Directory holding persisted pane scrollback files (next to config/session).
#[must_use]
pub fn scrollback_dir() -> PathBuf {
    aspi_k_config::default_path().with_file_name("scrollback")
}

fn prepare_private_dir(dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir)
        .map_err(|err| format!("could not create {}: {err}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

/// Write a pane's scrollback text atomically with owner-only permissions.
///
/// # Errors
///
/// Returns a message suitable for logging when the file cannot be written.
pub fn save_scrollback_in(dir: &Path, id: &str, text: &str) -> Result<(), String> {
    if !valid_pane_id(id) {
        return Err(format!("invalid pane id {id:?}"));
    }
    let text = truncate_scrollback_for_storage(text);
    if text.trim().is_empty() {
        let _ = std::fs::remove_file(dir.join(id));
        return Ok(());
    }
    prepare_private_dir(dir)?;
    let path = dir.join(id);
    let tmp = dir.join(format!(".{id}.tmp"));
    {
        use std::io::Write as _;
        #[cfg(unix)]
        use std::os::unix::fs::OpenOptionsExt as _;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        options.mode(0o600);
        let mut file = options
            .open(&tmp)
            .map_err(|err| format!("could not write {}: {err}", tmp.display()))?;
        file.write_all(text.as_bytes())
            .map_err(|err| format!("could not write {}: {err}", tmp.display()))?;
    }
    std::fs::rename(&tmp, &path)
        .map_err(|err| format!("could not replace {}: {err}", path.display()))
}

/// Read a pane's persisted scrollback, bounded to the storage limit.
#[must_use]
pub fn load_scrollback_in(dir: &Path, id: &str) -> Option<String> {
    if !valid_pane_id(id) {
        return None;
    }
    let path = dir.join(id);
    let metadata = std::fs::metadata(&path).ok()?;
    if !metadata.is_file() || metadata.len() > (MAX_SCROLLBACK_BYTES as u64) * 2 {
        return None;
    }
    let text = std::fs::read_to_string(path).ok()?;
    Some(truncate_scrollback_for_storage(&text).to_string())
}

/// Remove every persisted scrollback file whose pane id is not in `keep`.
pub fn cleanup_scrollbacks_in(dir: &Path, keep: &std::collections::BTreeSet<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if name.starts_with('.') {
            let _ = std::fs::remove_file(&path);
            continue;
        }
        if !keep.contains(name) {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn write_private_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write as _;
    #[cfg(unix)]
    use std::os::unix::fs::OpenOptionsExt as _;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options
        .open(path)
        .map_err(|err| format!("could not write {}: {err}", path.display()))?;
    file.write_all(bytes)
        .map_err(|err| format!("could not write {}: {err}", path.display()))?;
    Ok(())
}

/// Return the canonical path for a pane's portable synced history seed.
#[must_use]
pub fn synced_history_path(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.{SYNCED_HISTORY_EXTENSION}"))
}

/// Persist a pane's portable command list (JSON array) for cloud sync/restore.
///
/// # Errors
///
/// Returns a message when the pane id is invalid or writing fails.
pub fn save_synced_history_in(dir: &Path, id: &str, commands: &[String]) -> Result<(), String> {
    if !valid_pane_id(id) {
        return Err(format!("invalid history id {id:?}"));
    }
    prepare_private_dir(dir)?;
    let bytes = serde_json::to_vec(commands)
        .map_err(|err| format!("could not serialize history for {id}: {err}"))?;
    let path = synced_history_path(dir, id);
    let tmp = dir.join(format!(".{id}.synced.tmp"));
    write_private_file(&tmp, &bytes)?;
    std::fs::rename(&tmp, &path)
        .map_err(|err| format!("could not replace {}: {err}", path.display()))
}

/// Load a pane's portable command list saved by cloud sync.
#[must_use]
pub fn load_synced_history_in(dir: &Path, id: &str) -> Option<Vec<String>> {
    if !valid_pane_id(id) {
        return None;
    }
    let path = synced_history_path(dir, id);
    let metadata = std::fs::metadata(&path).ok()?;
    if !metadata.is_file() || metadata.len() > 8 * 1024 * 1024 {
        return None;
    }
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str::<Vec<String>>(&text).ok()
}

/// Remove the portable synced history seed for `id` (after materializing it).
pub fn remove_synced_history_in(dir: &Path, id: &str) {
    if !valid_pane_id(id) {
        return;
    }
    let _ = std::fs::remove_file(synced_history_path(dir, id));
}

/// Remove shell-specific history files for `id`, keeping the portable synced
/// seed (if present).
pub fn remove_pane_shell_history_files_in(dir: &Path, id: &str) {
    if !valid_pane_id(id) {
        return;
    }
    let prefix = format!("{id}.");
    let synced = format!("{id}.{SYNCED_HISTORY_EXTENSION}");
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if name.starts_with(&prefix) && name != synced {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Remove every per-pane history artifact for `id` (shell history files and the
/// portable synced seed), used when a cloud pull replaces local history.
pub fn remove_pane_history_files_in(dir: &Path, id: &str) {
    if !valid_pane_id(id) {
        return;
    }
    remove_pane_shell_history_files_in(dir, id);
    remove_synced_history_in(dir, id);
}

pub(crate) fn format_plain_history(extension: &str, commands: &[String]) -> Vec<u8> {
    let mut out = String::new();
    for command in commands {
        let line = command.replace('\r', "");
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if extension == "zsh_history" && line.contains('\n') {
            let mut parts = line.lines();
            if let Some(first) = parts.next() {
                out.push_str(first);
                for part in parts {
                    out.push_str("\\\n");
                    out.push_str(part);
                }
                out.push('\n');
            }
        } else {
            out.push_str(&line.replace('\n', " "));
            out.push('\n');
        }
    }
    out.into_bytes()
}

/// Prepare a private per-pane shell history file. New files are seeded once
/// from a cloud-restored portable command list, otherwise from `seed` (the
/// user's existing shell history) when present.
///
/// # Errors
///
/// Returns a message when the directory/file cannot be created.
pub fn prepare_history_file_in(
    dir: &Path,
    id: &str,
    extension: &str,
    seed: Option<&Path>,
) -> Result<PathBuf, String> {
    if !valid_pane_id(id) || extension.is_empty() || extension.contains(['/', '\\']) {
        return Err(format!("invalid history id {id:?}"));
    }
    prepare_private_dir(dir)?;
    let path = dir.join(format!("{id}.{extension}"));
    let synced = if extension == SYNCED_HISTORY_EXTENSION {
        None
    } else {
        load_synced_history_in(dir, id).filter(|commands| !commands.is_empty())
    };
    if let Some(commands) = synced {
        // A cloud pull writes the seed before the pane spawns. Always replace
        // any stale local shell file with it, then consume the seed so future
        // launches keep the shell's newly written history.
        write_private_file(&path, &format_plain_history(extension, &commands))?;
        remove_synced_history_in(dir, id);
    } else if !path.exists() {
        let seed_bytes = seed.and_then(|seed| std::fs::read(seed).ok());
        write_private_file(&path, seed_bytes.as_deref().unwrap_or(&[]))?;
    }
    Ok(path)
}

/// Remove per-pane history files whose pane id is not in `keep`.
pub fn cleanup_history_in(dir: &Path, keep: &std::collections::BTreeSet<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if name.starts_with('.') {
            let _ = std::fs::remove_file(&path);
            continue;
        }
        let id = name.split('.').next().unwrap_or(name);
        if !keep.contains(id) {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Where the session is written between runs.
#[must_use]
pub fn default_path() -> PathBuf {
    aspi_k_config::default_path().with_file_name("session")
}

/// Persisted window geometry (logical pixels) plus maximized state.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowGeometry {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub maximized: bool,
}

impl WindowGeometry {
    fn encode_line(&self) -> String {
        format!(
            "window {:.1} {:.1} {:.1} {:.1} {}\n",
            self.x,
            self.y,
            self.width,
            self.height,
            u8::from(self.maximized)
        )
    }

    fn parse(line: &str) -> Option<Self> {
        let mut parts = line.split_whitespace();
        if parts.next()? != "window" {
            return None;
        }
        let x: f32 = parts.next()?.parse().ok()?;
        let y: f32 = parts.next()?.parse().ok()?;
        let width: f32 = parts.next()?.parse().ok()?;
        let height: f32 = parts.next()?.parse().ok()?;
        let maximized = matches!(parts.next(), Some("1"));
        if !x.is_finite() || !y.is_finite() || !width.is_finite() || !height.is_finite() {
            return None;
        }
        Some(Self {
            x,
            y,
            width: width.max(320.0),
            height: height.max(240.0),
            maximized,
        })
    }
}

/// Write a session/workspace state file atomically via a sibling temp file.
fn write_state_atomic(path: &Path, text: &str) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|err| format!("could not create {}: {err}", parent.display()))?;
    }
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("state");
    let tmp = path.with_file_name(format!(".{file_name}.tmp"));
    std::fs::write(&tmp, text)
        .map_err(|err| format!("could not write {}: {err}", tmp.display()))?;
    std::fs::rename(&tmp, path)
        .map_err(|err| format!("could not replace {}: {err}", path.display()))
}

/// Encode tabs with optional window geometry and active workspace name.
#[must_use]
pub fn encode_with_bounds_and_workspace(
    tabs: &[SessionNode],
    geometry: Option<&WindowGeometry>,
    workspace: Option<&str>,
) -> String {
    let mut out = String::new();
    if let Some(geometry) = geometry {
        out.push_str(&geometry.encode_line());
    }
    if let Some(name) = workspace {
        out.push_str("workspace ");
        encode_opt(Some(name), &mut out);
        out.push('\n');
    }
    out.push_str(&encode(tabs));
    out
}

/// Decode tabs, optional window geometry and the active workspace name.
#[must_use]
pub fn decode_with_bounds_and_workspace(
    text: &str,
) -> (Vec<SessionNode>, Option<WindowGeometry>, Option<String>) {
    let geometry = text.lines().find_map(WindowGeometry::parse);
    let workspace = text.lines().find_map(|line| {
        let rest = line.trim().strip_prefix("workspace ")?;
        let tokens = tokenize(rest);
        tokens.first().and_then(|token| parse_opt(token))
    });
    (decode(text), geometry, workspace)
}

/// Read a session file with its optional window geometry.
#[must_use]
pub fn load_with_bounds(path: &Path) -> (Vec<SessionNode>, Option<WindowGeometry>) {
    let (tabs, geometry, _) = load_with_bounds_and_workspace(path);
    (tabs, geometry)
}

/// Read a session file with optional window geometry and active workspace.
#[must_use]
pub fn load_with_bounds_and_workspace(
    path: &Path,
) -> (Vec<SessionNode>, Option<WindowGeometry>, Option<String>) {
    match std::fs::read_to_string(path) {
        Ok(text) => decode_with_bounds_and_workspace(&text),
        Err(_) => (Vec::new(), None, None),
    }
}

/// Write tabs, optional window geometry and active workspace name.
///
/// # Errors
///
/// Returns a message suitable for showing to the user.
pub fn save_with_bounds_and_workspace(
    path: &Path,
    tabs: &[SessionNode],
    geometry: Option<&WindowGeometry>,
    workspace: Option<&str>,
) -> Result<(), String> {
    write_state_atomic(
        path,
        &encode_with_bounds_and_workspace(tabs, geometry, workspace),
    )
}

/// Directory holding one session file per secondary window.
#[must_use]
pub fn windows_dir() -> PathBuf {
    aspi_k_config::default_path().with_file_name("windows")
}

/// Pick a fresh path for a new secondary window (`windows/window-N`).
#[must_use]
pub fn next_window_path() -> PathBuf {
    let dir = windows_dir();
    let mut max = 0_u32;
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            if let Some(name) = entry.file_name().to_str()
                && let Some(number) = name
                    .strip_prefix("window-")
                    .and_then(|n| n.parse::<u32>().ok())
            {
                max = max.max(number);
            }
        }
    }
    dir.join(format!("window-{}", max + 1))
}

/// Read all saved secondary window layouts, sorted by file name.
#[must_use]
pub fn load_window_sessions() -> Vec<(PathBuf, Vec<SessionNode>, Option<WindowGeometry>)> {
    let dir = windows_dir();
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_file())
        .collect();
    paths.sort();
    paths
        .into_iter()
        .filter_map(|path| {
            let (tabs, geometry) = load_with_bounds(&path);
            (!tabs.is_empty()).then_some((path, tabs, geometry))
        })
        .collect()
}

/// One pane of a saved layout.
#[derive(Debug, Clone, PartialEq)]
pub enum SessionNode {
    Leaf {
        profile: Option<String>,
        cwd: Option<String>,
        /// Stable pane id linking persisted scrollback/shell state; omitted in
        /// old session files and saved layouts.
        pane_id: Option<String>,
        /// Last observed conda/venv environment spec (restored only when
        /// `restore_shell_env` is enabled).
        shell_env: Option<String>,
    },
    /// A tab with a user-chosen title wrapping its pane/split tree.
    Titled {
        title: String,
        node: Box<SessionNode>,
    },
    Split {
        direction: Direction,
        ratio: f32,
        first: Box<SessionNode>,
        second: Box<SessionNode>,
    },
}

impl SessionNode {
    /// Clear runtime-only pane ids/shell state before exporting a reusable layout.
    pub fn strip_runtime_state(&mut self) {
        match self {
            SessionNode::Leaf {
                pane_id, shell_env, ..
            } => {
                *pane_id = None;
                *shell_env = None;
            }
            SessionNode::Titled { node, .. } => node.strip_runtime_state(),
            SessionNode::Split { first, second, .. } => {
                first.strip_runtime_state();
                second.strip_runtime_state();
            }
        }
    }

    /// Clear only detected shell environment state, preserving pane ids for
    /// cloud sync and per-pane history continuity.
    pub fn strip_shell_env_state(&mut self) {
        match self {
            SessionNode::Leaf { shell_env, .. } => *shell_env = None,
            SessionNode::Titled { node, .. } => node.strip_shell_env_state(),
            SessionNode::Split { first, second, .. } => {
                first.strip_shell_env_state();
                second.strip_shell_env_state();
            }
        }
    }

    fn collect_pane_ids(&self, out: &mut std::collections::BTreeSet<String>) {
        match self {
            SessionNode::Leaf { pane_id, .. } => {
                if let Some(id) = pane_id.as_deref()
                    && valid_pane_id(id)
                {
                    out.insert(id.to_string());
                }
            }
            SessionNode::Titled { node, .. } => node.collect_pane_ids(out),
            SessionNode::Split { first, second, .. } => {
                first.collect_pane_ids(out);
                second.collect_pane_ids(out);
            }
        }
    }
}

/// Pane ids referenced by saved layouts, so their history/scrollback files
/// survive quit-time orphan cleanup even when that layout is not currently open.
#[must_use]
pub fn referenced_pane_ids(
    layouts: &[(String, Vec<SessionNode>)],
) -> std::collections::BTreeSet<String> {
    let mut ids = std::collections::BTreeSet::new();
    for (_, tabs) in layouts {
        for node in tabs {
            node.collect_pane_ids(&mut ids);
        }
    }
    ids
}

/// Strip runtime state from workspace trees before exporting/importing them
/// so shared workspaces stay portable (no machine-local pane ids or conda envs).
pub fn strip_workspaces_runtime_state(workspaces: &mut [(String, Vec<SessionNode>)]) {
    for (_, tabs) in workspaces {
        for node in tabs {
            node.strip_runtime_state();
        }
    }
}

/// Strip detected conda/venv shell state for cloud sync while preserving pane
/// ids so restored workspaces keep their per-pane command history mapping.
pub fn strip_workspaces_shell_env(workspaces: &mut [(String, Vec<SessionNode>)]) {
    for (_, tabs) in workspaces {
        for node in tabs {
            node.strip_shell_env_state();
        }
    }
}

/// Serialise tabs to the session text format.
#[must_use]
pub fn encode(tabs: &[SessionNode]) -> String {
    let mut out = String::new();
    for node in tabs {
        out.push_str("tab ");
        encode_node(node, &mut out);
        out.push('\n');
    }
    out
}

fn encode_node(node: &SessionNode, out: &mut String) {
    match node {
        SessionNode::Leaf {
            profile,
            cwd,
            pane_id,
            shell_env,
        } => {
            out.push_str("(leaf ");
            encode_opt(profile.as_deref(), out);
            out.push(' ');
            encode_opt(cwd.as_deref(), out);
            if pane_id.is_some() || shell_env.is_some() {
                out.push(' ');
                encode_opt(pane_id.as_deref(), out);
                out.push(' ');
                encode_opt(shell_env.as_deref(), out);
            }
            out.push(')');
        }
        SessionNode::Titled { title, node } => {
            out.push_str("(titled ");
            encode_opt(Some(title), out);
            out.push(' ');
            encode_node(node, out);
            out.push(')');
        }
        SessionNode::Split {
            direction,
            ratio,
            first,
            second,
        } => {
            out.push_str("(split ");
            out.push(match direction {
                Direction::Horizontal => 'h',
                Direction::Vertical => 'v',
            });
            out.push(' ');
            out.push_str(&format!("{ratio:.2}"));
            out.push(' ');
            encode_node(first, out);
            out.push(' ');
            encode_node(second, out);
            out.push(')');
        }
    }
}

fn encode_opt(value: Option<&str>, out: &mut String) {
    match value {
        None => out.push('-'),
        Some(text) => {
            out.push('"');
            for ch in text.chars() {
                match ch {
                    '"' => out.push_str("\\\""),
                    '\\' => out.push_str("\\\\"),
                    _ => out.push(ch),
                }
            }
            out.push('"');
        }
    }
}

/// Parse session text. Malformed lines are skipped rather than failing the load.
#[must_use]
pub fn decode(text: &str) -> Vec<SessionNode> {
    let mut tabs = Vec::new();
    for line in text.lines() {
        let tokens = tokenize(line);
        let mut iter = tokens.iter().peekable();
        if iter.next().map(String::as_str) != Some("tab") {
            continue;
        }
        if let Some(node) = parse_node(&mut iter) {
            tabs.push(node);
        }
    }
    tabs
}

fn tokenize(line: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            c if c.is_whitespace() => i += 1,
            '(' | ')' => {
                tokens.push(chars[i].to_string());
                i += 1;
            }
            '"' => {
                i += 1;
                let mut value = String::new();
                while i < chars.len() && chars[i] != '"' {
                    if chars[i] == '\\' && i + 1 < chars.len() {
                        i += 1;
                        value.push(chars[i]);
                    } else {
                        value.push(chars[i]);
                    }
                    i += 1;
                }
                i += 1; // closing quote
                tokens.push(value);
            }
            _ => {
                let start = i;
                while i < chars.len()
                    && !chars[i].is_whitespace()
                    && chars[i] != '('
                    && chars[i] != ')'
                {
                    i += 1;
                }
                tokens.push(chars[start..i].iter().collect());
            }
        }
    }
    tokens
}

fn parse_node<'a>(tokens: &mut impl Iterator<Item = &'a String>) -> Option<SessionNode> {
    if tokens.next()?.as_str() != "(" {
        return None;
    }
    match tokens.next()?.as_str() {
        "leaf" => {
            let profile = parse_opt(tokens.next()?);
            let cwd = parse_opt(tokens.next()?);
            let mut pane_id = None;
            let mut shell_env = None;
            let mut next = tokens.next()?;
            if next != ")" {
                pane_id = parse_opt(next.as_str());
                next = tokens.next()?;
                if next != ")" {
                    shell_env = parse_opt(next.as_str());
                    if tokens.next()?.as_str() != ")" {
                        return None;
                    }
                }
            }
            Some(SessionNode::Leaf {
                profile,
                cwd,
                pane_id,
                shell_env,
            })
        }
        "titled" => {
            let title = tokens.next()?.clone();
            let node = parse_node(tokens)?;
            if tokens.next()?.as_str() != ")" {
                return None;
            }
            Some(SessionNode::Titled {
                title,
                node: Box::new(node),
            })
        }
        "split" => {
            let direction = match tokens.next()?.as_str() {
                "h" => Direction::Horizontal,
                "v" => Direction::Vertical,
                _ => return None,
            };
            let ratio: f32 = tokens.next()?.parse().ok()?;
            let first = parse_node(tokens)?;
            let second = parse_node(tokens)?;
            if tokens.next()?.as_str() != ")" {
                return None;
            }
            Some(SessionNode::Split {
                direction,
                ratio: ratio.clamp(0.05, 0.95),
                first: Box::new(first),
                second: Box::new(second),
            })
        }
        _ => None,
    }
}

fn parse_opt(token: &str) -> Option<String> {
    if token == "-" {
        None
    } else {
        Some(token.to_string())
    }
}

/// Where named workspaces are stored.
#[must_use]
pub fn workspaces_path() -> PathBuf {
    aspi_k_config::default_path().with_file_name("workspaces")
}

/// Legacy named-layout path, read once when migrating old installs.
#[must_use]
pub fn legacy_layouts_path() -> PathBuf {
    aspi_k_config::default_path().with_file_name("layouts")
}

/// Encode named workspaces: a `workspace "name"` header followed by its `tab`
/// lines.
#[must_use]
pub fn encode_workspaces(entries: &[(String, Vec<SessionNode>)]) -> String {
    let mut out = String::new();
    for (name, tabs) in entries {
        out.push_str("workspace ");
        encode_opt(Some(name), &mut out);
        out.push('\n');
        out.push_str(&encode(tabs));
    }
    out
}

/// Parse named workspaces from text. Accepts legacy `layout "name"` headers
/// and skips malformed lines.
#[must_use]
pub fn decode_workspaces(text: &str) -> Vec<(String, Vec<SessionNode>)> {
    let mut out: Vec<(String, Vec<SessionNode>)> = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(rest) = trimmed
            .strip_prefix("workspace ")
            .or_else(|| trimmed.strip_prefix("layout "))
        {
            let tokens = tokenize(rest);
            if let Some(name) = tokens.first() {
                out.push((name.clone(), Vec::new()));
            }
            continue;
        }
        if trimmed == "tab" || trimmed.starts_with("tab ") {
            let tokens = tokenize(line);
            let mut iter = tokens.iter().peekable();
            if iter.next().map(String::as_str) == Some("tab")
                && let Some(node) = parse_node(&mut iter)
                && let Some(last) = out.last_mut()
            {
                last.1.push(node);
            }
        }
    }
    out
}

/// Merge imported workspaces into existing ones by name: imported entries
/// replace same-named existing workspaces in place (preserving order), new
/// ones append.
#[must_use]
pub fn merge_workspaces(
    existing: &[(String, Vec<SessionNode>)],
    imported: &[(String, Vec<SessionNode>)],
) -> Vec<(String, Vec<SessionNode>)> {
    let mut out = existing.to_vec();
    for (name, tabs) in imported {
        if let Some(slot) = out.iter_mut().find(|(existing, _)| existing == name) {
            slot.1 = tabs.clone();
        } else {
            out.push((name.clone(), tabs.clone()));
        }
    }
    out
}

/// Rename a saved workspace, preserving order. If `new` already exists it is
/// overwritten (same semantics as saving a workspace under an existing name).
/// Returns `None` when `old` does not exist.
#[must_use]
pub fn rename_workspace(
    entries: &[(String, Vec<SessionNode>)],
    old: &str,
    new: &str,
) -> Option<Vec<(String, Vec<SessionNode>)>> {
    if old == new {
        return slots_contains(entries, old).then(|| entries.to_vec());
    }
    let pos = entries.iter().position(|(name, _)| name == old)?;
    let mut out = entries.to_vec();
    let entry = out.remove(pos);
    if let Some(existing) = out.iter().position(|(name, _)| name == new) {
        out[existing] = (new.to_string(), entry.1);
    } else {
        let insert_at = pos.min(out.len());
        out.insert(insert_at, (new.to_string(), entry.1));
    }
    Some(out)
}

fn slots_contains(entries: &[(String, Vec<SessionNode>)], name: &str) -> bool {
    entries.iter().any(|(existing, _)| existing == name)
}

/// Read named workspaces from an arbitrary path (used for import/export).
/// Missing or unreadable files are empty.
#[must_use]
pub fn load_workspaces(path: &Path) -> Vec<(String, Vec<SessionNode>)> {
    match std::fs::read_to_string(path) {
        Ok(text) => decode_workspaces(&text),
        Err(_) => Vec::new(),
    }
}

/// Read a workspace store, falling back to the legacy `layouts` file only when
/// the new store does not exist yet. An existing empty store stays empty.
#[must_use]
pub fn load_workspace_store_from(
    path: &Path,
    legacy_path: &Path,
) -> Vec<(String, Vec<SessionNode>)> {
    match std::fs::read_to_string(path) {
        Ok(text) => decode_workspaces(&text),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => load_workspaces(legacy_path),
        Err(_) => Vec::new(),
    }
}

/// Read the active workspace store, migrating legacy `layouts` on first use.
#[must_use]
pub fn load_workspace_store() -> Vec<(String, Vec<SessionNode>)> {
    load_workspace_store_from(&workspaces_path(), &legacy_layouts_path())
}

/// Write named workspaces to an arbitrary path.
///
/// # Errors
///
/// Returns a message suitable for showing to the user.
pub fn save_workspaces(path: &Path, entries: &[(String, Vec<SessionNode>)]) -> Result<(), String> {
    write_state_atomic(path, &encode_workspaces(entries))
}

/// Write the active workspace store.
///
/// # Errors
///
/// Returns a message suitable for showing to the user.
pub fn save_workspace_store(entries: &[(String, Vec<SessionNode>)]) -> Result<(), String> {
    save_workspaces(&workspaces_path(), entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn leaf(profile: Option<&str>, cwd: Option<&str>) -> SessionNode {
        SessionNode::Leaf {
            profile: profile.map(str::to_string),
            cwd: cwd.map(str::to_string),
            pane_id: None,
            shell_env: None,
        }
    }

    #[test]
    fn round_trips_tabs_and_splits() {
        let tabs = vec![
            leaf(None, Some("/home/user")),
            SessionNode::Split {
                direction: Direction::Horizontal,
                ratio: 0.5,
                first: Box::new(leaf(Some("work"), Some("/tmp"))),
                second: Box::new(SessionNode::Split {
                    direction: Direction::Vertical,
                    ratio: 0.25,
                    first: Box::new(leaf(None, None)),
                    second: Box::new(leaf(None, Some("/"))),
                }),
            },
        ];
        let text = encode(&tabs);
        assert_eq!(decode(&text), tabs);
    }

    #[test]
    fn pane_state_round_trips_and_layout_strip_clears_it() {
        let mut node = SessionNode::Leaf {
            profile: Some("dev".into()),
            cwd: Some("/tmp".into()),
            pane_id: Some("p123-456-0".into()),
            shell_env: Some("conda=inference;venv=".into()),
        };
        let tabs = vec![node.clone()];
        let text = encode(&tabs);
        assert!(text.contains("p123-456-0"), "{text}");
        assert_eq!(decode(&text), tabs);
        node.strip_runtime_state();
        assert_eq!(node, leaf(Some("dev"), Some("/tmp")));
    }

    #[test]
    fn quotes_and_backslashes_survive() {
        let tabs = vec![leaf(Some("a \"b\""), Some("/tmp/odd\\dir"))];
        assert_eq!(decode(&encode(&tabs)), tabs);
    }

    #[test]
    fn titled_tabs_round_trip_and_old_format_still_loads() {
        let tabs = vec![
            SessionNode::Titled {
                title: "work \"build\"".to_string(),
                node: Box::new(leaf(Some("dev"), Some("/tmp"))),
            },
            leaf(None, None),
        ];
        assert_eq!(decode(&encode(&tabs)), tabs);
        let old = "tab (leaf - \"/tmp\")\n";
        assert_eq!(decode(old), vec![leaf(None, Some("/tmp"))]);
    }

    #[test]
    fn window_geometry_round_trips_and_old_sessions_have_none() {
        let tabs = vec![leaf(None, Some("/tmp"))];
        let geometry = WindowGeometry {
            x: 100.5,
            y: 80.0,
            width: 900.0,
            height: 560.0,
            maximized: true,
        };
        let text = encode_with_bounds_and_workspace(&tabs, Some(&geometry), None);
        assert!(text.starts_with("window "));
        let (decoded, decoded_geometry, _) = decode_with_bounds_and_workspace(&text);
        assert_eq!(decoded, tabs);
        let geometry = decoded_geometry.unwrap();
        assert_eq!(geometry.width, 900.0);
        assert!(geometry.maximized);

        let old = encode(&tabs);
        let (decoded, geometry, _) = decode_with_bounds_and_workspace(&old);
        assert_eq!(decoded, tabs);
        assert!(geometry.is_none());

        // Tiny or malformed geometry is clamped or ignored.
        let tiny = decode_with_bounds_and_workspace("window 0 0 10 10 0\ntab (leaf - -)\n")
            .1
            .unwrap();
        assert_eq!((tiny.width, tiny.height), (320.0, 240.0));
        assert!(
            decode_with_bounds_and_workspace("window nan 0 500 400 0\n")
                .1
                .is_none()
        );
    }

    #[test]
    fn session_workspace_header_round_trips_and_old_files_have_none() {
        let tabs = vec![leaf(None, Some("/tmp"))];
        let geometry = WindowGeometry {
            x: 10.0,
            y: 20.0,
            width: 800.0,
            height: 500.0,
            maximized: false,
        };
        let text = encode_with_bounds_and_workspace(&tabs, Some(&geometry), Some("moderust"));
        assert!(text.contains("workspace \"moderust\""), "{text}");
        let (decoded, decoded_geometry, workspace) = decode_with_bounds_and_workspace(&text);
        assert_eq!(decoded, tabs);
        assert_eq!(decoded_geometry, Some(geometry));
        assert_eq!(workspace.as_deref(), Some("moderust"));
        let legacy = encode_with_bounds_and_workspace(&tabs, None, None);
        assert_eq!(decode_with_bounds_and_workspace(&legacy).2, None);
    }

    #[test]
    fn malformed_lines_are_skipped() {
        let text = "tab (leaf - \"/tmp\")\ntab (leaf\nnot a tab\n";
        let tabs = decode(text);
        assert_eq!(tabs.len(), 1);
        assert_eq!(tabs[0], leaf(None, Some("/tmp")));
    }
}

#[cfg(test)]
mod workspace_tests {
    use super::*;

    fn leaf(profile: Option<&str>, cwd: Option<&str>) -> SessionNode {
        SessionNode::Leaf {
            profile: profile.map(str::to_string),
            cwd: cwd.map(str::to_string),
            pane_id: None,
            shell_env: None,
        }
    }

    #[test]
    fn workspaces_round_trip_with_multiple_tabs_and_splits() {
        let entries = vec![
            (
                "work".to_string(),
                vec![
                    SessionNode::Split {
                        direction: Direction::Vertical,
                        ratio: 0.4,
                        first: Box::new(SessionNode::Leaf {
                            profile: Some("dev".into()),
                            cwd: Some("/tmp".into()),
                            pane_id: None,
                            shell_env: None,
                        }),
                        second: Box::new(SessionNode::Leaf {
                            profile: None,
                            cwd: Some("/".into()),
                            pane_id: None,
                            shell_env: None,
                        }),
                    },
                    SessionNode::Leaf {
                        profile: None,
                        cwd: None,
                        pane_id: None,
                        shell_env: None,
                    },
                ],
            ),
            (
                "home".to_string(),
                vec![SessionNode::Leaf {
                    profile: None,
                    cwd: Some("/home/user".into()),
                    pane_id: None,
                    shell_env: None,
                }],
            ),
        ];
        let text = encode_workspaces(&entries);
        assert_eq!(decode_workspaces(&text), entries);
    }

    #[test]
    fn merge_workspaces_replaces_matching_names_and_appends_new() {
        let existing = vec![
            ("a".to_string(), vec![leaf(None, None)]),
            ("b".to_string(), vec![leaf(Some("dev"), None)]),
        ];
        let imported = vec![
            ("b".to_string(), vec![leaf(None, Some("/tmp"))]),
            ("c".to_string(), vec![leaf(None, None)]),
        ];
        let merged = merge_workspaces(&existing, &imported);
        let names: Vec<&str> = merged.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, vec!["a", "b", "c"]);
        assert_eq!(merged[1].1, imported[0].1);
    }

    #[test]
    fn rename_workspace_preserves_order_and_overwrites_target() {
        let entries = vec![
            ("a".to_string(), vec![leaf(None, None)]),
            ("b".to_string(), vec![leaf(Some("dev"), None)]),
            ("c".to_string(), vec![leaf(None, Some("/tmp"))]),
        ];
        let renamed = rename_workspace(&entries, "b", "work").unwrap();
        let names: Vec<&str> = renamed.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, vec!["a", "work", "c"]);
        assert_eq!(renamed[1].1, entries[1].1);

        // Renaming onto an existing name replaces it, keeping the new content.
        let overwritten = rename_workspace(&entries, "c", "a").unwrap();
        assert_eq!(overwritten.len(), 2);
        assert_eq!(overwritten[0].0, "a");
        assert_eq!(overwritten[0].1, entries[2].1);

        assert!(rename_workspace(&entries, "missing", "x").is_none());
        assert_eq!(rename_workspace(&entries, "a", "a").unwrap(), entries);
    }

    #[test]
    fn workspace_store_saves_atomically_and_reads_back() {
        let dir = std::env::temp_dir().join(format!(
            "aspi-k-session-workspaces-{}-{}",
            std::process::id(),
            NEXT_PANE_ID.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("workspaces");
        let entries = vec![(
            "moderust".to_string(),
            vec![SessionNode::Leaf {
                profile: Some("home".into()),
                cwd: Some("/tmp".into()),
                pane_id: Some("p1-2-3".into()),
                shell_env: Some("conda=inference;venv=".into()),
            }],
        )];
        save_workspaces(&path, &entries).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("workspace \"moderust\"\n"), "{text}");
        assert_eq!(load_workspaces(&path), entries);
        assert!(!dir.join(".workspaces.tmp").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn workspace_store_falls_back_to_legacy_layouts_only_when_missing() {
        let dir = std::env::temp_dir().join(format!(
            "aspi-k-session-legacy-{}-{}",
            std::process::id(),
            NEXT_PANE_ID.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let legacy = dir.join("layouts");
        let store = dir.join("workspaces");
        std::fs::write(
            &legacy,
            "layout \"moderust\"\ntab (leaf - \"/tmp\" \"p1-2-3\" \"conda=inference;venv=\")\n",
        )
        .unwrap();
        let migrated = load_workspace_store_from(&store, &legacy);
        assert_eq!(migrated.len(), 1);
        assert_eq!(migrated[0].0, "moderust");
        // Once the new store exists (even empty), the legacy file is ignored.
        std::fs::write(&store, "").unwrap();
        assert!(load_workspace_store_from(&store, &legacy).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn malformed_workspace_lines_are_skipped() {
        let text = "workspace \"a\"\ntab (leaf - \"/\")\nlayout \"legacy\"\ntab (leaf - \"/tmp\")\nworkspace\ntab (leaf\n";
        let layouts = decode_workspaces(text);
        assert_eq!(layouts.len(), 2);
        assert_eq!(layouts[0].0, "a");
        assert_eq!(layouts[0].1.len(), 1);
        assert_eq!(layouts[1].0, "legacy");
    }

    #[test]
    fn layout_runtime_state_round_trips_and_collects_pane_ids() {
        let mut layouts = vec![(
            "work".to_string(),
            vec![SessionNode::Split {
                direction: Direction::Horizontal,
                ratio: 0.5,
                first: Box::new(SessionNode::Leaf {
                    profile: Some("dev".into()),
                    cwd: Some("/tmp".into()),
                    pane_id: Some("p123-456-0".into()),
                    shell_env: Some("conda=inference;venv=".into()),
                }),
                second: Box::new(SessionNode::Leaf {
                    profile: None,
                    cwd: None,
                    pane_id: Some("p123-456-1".into()),
                    shell_env: None,
                }),
            }],
        )];
        let text = encode_workspaces(&layouts);
        assert!(text.contains("p123-456-0"), "{text}");
        assert!(text.contains("conda=inference;venv="), "{text}");
        assert_eq!(decode_workspaces(&text), layouts);
        let ids = referenced_pane_ids(&layouts);
        assert_eq!(
            ids.into_iter().collect::<Vec<_>>(),
            vec!["p123-456-0".to_string(), "p123-456-1".to_string()]
        );
        strip_workspaces_runtime_state(&mut layouts);
        assert_eq!(
            layouts[0].1,
            vec![SessionNode::Split {
                direction: Direction::Horizontal,
                ratio: 0.5,
                first: Box::new(leaf(Some("dev"), Some("/tmp"))),
                second: Box::new(leaf(None, None)),
            }]
        );
    }
}

#[cfg(test)]
mod scrollback_store_tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "aspi-k-session-{name}-{}-{}",
            std::process::id(),
            NEXT_PANE_ID.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn scrollback_round_trips_and_rejects_path_traversal() {
        let dir = temp_dir("roundtrip");
        assert!(valid_pane_id("p1-2-3"));
        assert!(!valid_pane_id("../escape"));
        let text = "old line\nsecond line\n";
        save_scrollback_in(&dir, "p1-2-3", text).unwrap();
        assert_eq!(load_scrollback_in(&dir, "p1-2-3").as_deref(), Some(text));
        assert!(load_scrollback_in(&dir, "../escape").is_none());
        assert!(save_scrollback_in(&dir, "../escape", "nope").is_err());
        save_scrollback_in(&dir, "p1-2-3", "").unwrap();
        assert!(load_scrollback_in(&dir, "p1-2-3").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn per_pane_history_seeds_once_and_cleans_up() {
        let dir = temp_dir("history");
        let seed = dir.join("seed_history");
        std::fs::write(&seed, "old command\n").unwrap();
        let hist_dir = dir.join("hist");
        let path =
            prepare_history_file_in(&hist_dir, "pane-1", "bash_history", Some(&seed)).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "old command\n");
        std::fs::write(&path, "pane command\n").unwrap();
        // Re-preparing an existing file must not overwrite it with the seed.
        let again =
            prepare_history_file_in(&hist_dir, "pane-1", "bash_history", Some(&seed)).unwrap();
        assert_eq!(again, path);
        assert_eq!(std::fs::read_to_string(&again).unwrap(), "pane command\n");
        let empty = prepare_history_file_in(&hist_dir, "pane-2", "zsh_history", None).unwrap();
        assert_eq!(std::fs::read_to_string(&empty).unwrap(), "");
        assert!(prepare_history_file_in(&hist_dir, "../bad", "bash_history", None).is_err());
        let mut keep = std::collections::BTreeSet::new();
        keep.insert("pane-1".to_string());
        cleanup_history_in(&hist_dir, &keep);
        assert!(path.exists());
        assert!(!empty.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn synced_history_seeds_new_pane_before_global_seed_and_cleans_up() {
        let dir = temp_dir("synced-history");
        let hist_dir = dir.join("hist");
        let seed = dir.join("seed");
        std::fs::write(&seed, "global command\n").unwrap();
        save_synced_history_in(
            &hist_dir,
            "pane-sync",
            &["cargo test".to_string(), "git status".to_string()],
        )
        .unwrap();
        let path =
            prepare_history_file_in(&hist_dir, "pane-sync", "bash_history", Some(&seed)).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "cargo test\ngit status\n"
        );
        // The seed is consumed once materialized into the pane's shell file.
        assert!(load_synced_history_in(&hist_dir, "pane-sync").is_none());
        // Once the shell file exists it is not overwritten by a later seed/seed file.
        std::fs::write(&path, "new command\n").unwrap();
        let again =
            prepare_history_file_in(&hist_dir, "pane-sync", "bash_history", Some(&seed)).unwrap();
        assert_eq!(std::fs::read_to_string(&again).unwrap(), "new command\n");
        // A fresh cloud seed replaces a stale shell file.
        save_synced_history_in(&hist_dir, "pane-sync", &["cloud cmd".to_string()]).unwrap();
        let replaced =
            prepare_history_file_in(&hist_dir, "pane-sync", "bash_history", Some(&seed)).unwrap();
        assert_eq!(std::fs::read_to_string(&replaced).unwrap(), "cloud cmd\n");
        remove_pane_history_files_in(&hist_dir, "pane-sync");
        assert!(!path.exists());
        assert!(load_synced_history_in(&hist_dir, "pane-sync").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn storage_truncates_on_line_boundary_and_cleanup_keeps_current_panes() {
        let dir = temp_dir("truncate");
        let mut big = String::new();
        while big.len() < MAX_SCROLLBACK_BYTES + 200 {
            big.push_str("0123456789abcdef\n");
        }
        let kept = truncate_scrollback_for_storage(&big);
        assert!(kept.len() <= MAX_SCROLLBACK_BYTES);
        assert!(kept.starts_with("0123456789abcdef\n"));
        assert!(kept.ends_with('\n'));

        save_scrollback_in(&dir, "keep", "a\n").unwrap();
        save_scrollback_in(&dir, "gone", "b\n").unwrap();
        let mut keep = std::collections::BTreeSet::new();
        keep.insert("keep".to_string());
        cleanup_scrollbacks_in(&dir, &keep);
        assert!(load_scrollback_in(&dir, "keep").is_some());
        assert!(load_scrollback_in(&dir, "gone").is_none());

        // Layout-referenced pane ids are preserved by the same cleanup path.
        let layouts = vec![(
            "work".to_string(),
            vec![SessionNode::Leaf {
                profile: None,
                cwd: None,
                pane_id: Some("gone".to_string()),
                shell_env: None,
            }],
        )];
        let mut keep = referenced_pane_ids(&layouts);
        keep.insert("keep".to_string());
        save_scrollback_in(&dir, "gone", "layout state\n").unwrap();
        cleanup_scrollbacks_in(&dir, &keep);
        assert!(load_scrollback_in(&dir, "gone").is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
