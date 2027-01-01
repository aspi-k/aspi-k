// SPDX-License-Identifier: AGPL-3.0-or-later

//! Review-based cloud sync for settings, named workspaces and per-pane command
//! history using a private GitHub repository.
//!
//! Startup/manual checks and Pull build a tree-level review plan (settings,
//! workspace, tab, pane) against a local base snapshot; the user ticks what to
//! apply, and deletions stay off by default for close-time review. Push checks
//! for concurrent cloud changes before overwriting and opens the same review on
//! conflict. Nothing is applied or pushed automatically.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::session::{self, SessionNode};
use crate::split::Direction;

/// Name of the snapshot file stored in the configured private GitHub repo.
pub const SYNC_FILE: &str = "aspi-k-sync.toml";
/// Snapshot format version.
pub const FORMAT_VERSION: u32 = 1;
/// Maximum commands kept per pane in a cloud snapshot.
pub const MAX_HISTORY_COMMANDS_PER_PANE: usize = 5000;
/// Maximum bytes read from a local shell history file.
const MAX_HISTORY_FILE_BYTES: u64 = 8 * 1024 * 1024;

const KEYRING_SERVICE: &str = "aspi-k-cloud-sync";
const KEYRING_USER: &str = "github-token";
/// Public GitHub OAuth App client ID for aspi-k Device Flow. Not a secret.
pub const OAUTH_CLIENT_ID: &str = "Ov23liSF5X1yjpbbNQTv";
const OAUTH_SCOPE: &str = "repo offline_access";
/// Default private repository provisioned by one-click GitHub sign-in.
pub const AUTO_REPO_NAME: &str = "aspi-k-settings";
const TOKEN_REFRESH_SKEW_SECS: u64 = 120;

/// Local-only cloud sync configuration and last-known remote state. This file
/// is never included in snapshots; the GitHub token lives in the OS keychain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct SyncState {
    pub repo: String,
    pub branch: String,
    /// GitHub login from one-click OAuth Device Flow setup (None for PAT/custom).
    pub github_login: Option<String>,
    /// Content id of the local snapshot last pushed or pulled on this device.
    pub last_synced_local_id: Option<String>,
    /// Remote snapshot metadata last pushed or pulled on this device.
    pub last_synced_remote: Option<RemoteMeta>,
    /// Remote snapshot metadata from the most recent successful cloud check.
    pub last_checked_remote: Option<RemoteMeta>,
    /// Snapshot id of the most recent reviewed cloud backup (accepted or rejected).
    /// Used to avoid re-prompting for the same remote snapshot and to detect a
    /// cloud push made after this device last looked.
    pub last_reviewed_remote_id: Option<String>,
    pub last_checked_at: Option<u64>,
    pub last_push_at: Option<u64>,
    pub last_pull_at: Option<u64>,
}

impl SyncState {
    /// True when a repository has been configured.
    #[must_use]
    pub fn configured(&self) -> bool {
        !self.repo.trim().is_empty()
    }

    /// Configured branch, defaulting to `main`.
    #[must_use]
    pub fn branch_or_main(&self) -> &str {
        let branch = self.branch.trim();
        if branch.is_empty() { "main" } else { branch }
    }

    /// Normalize loaded state.
    pub fn normalize(&mut self) {
        self.repo = self.repo.trim().to_string();
        let branch = self.branch.trim();
        self.branch = if branch.is_empty() {
            "main".to_string()
        } else {
            branch.to_string()
        };
    }
}

/// Metadata describing one cloud snapshot (stored in the TOML snapshot and
/// in the local sync state for status comparisons).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteMeta {
    pub snapshot_id: String,
    pub pushed_at: u64,
    pub device: String,
    #[serde(default)]
    pub revision: String,
}

/// One pane's command history in portable form. The pane id matches the leaf
/// in the synced workspace tree, so restored panes get their exact history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PaneHistory {
    pub pane_id: String,
    #[serde(default)]
    pub shell: String,
    pub commands: Vec<String>,
}

/// The file stored at [`SYNC_FILE`] in the user's private GitHub repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SyncSnapshot {
    pub format: u32,
    pub schema_version: u32,
    pub app_version: String,
    pub pushed_at: u64,
    pub device: String,
    pub config: String,
    pub workspaces: String,
    #[serde(default)]
    pub history: Vec<PaneHistory>,
}

impl SyncSnapshot {
    /// Stable SHA-256 of the synced content (excluding push metadata).
    #[must_use]
    pub fn content_id(&self) -> String {
        let mut hasher = Sha256::new();
        hasher.update(b"aspi-k-sync-content-v1\0");
        hash_bytes(&mut hasher, self.config.as_bytes());
        hash_bytes(&mut hasher, self.workspaces.as_bytes());
        let mut history = self.history.clone();
        history.sort_by(|a, b| a.pane_id.cmp(&b.pane_id));
        hasher.update((history.len() as u64).to_le_bytes());
        for entry in &history {
            hash_bytes(&mut hasher, entry.pane_id.as_bytes());
            hasher.update((entry.commands.len() as u64).to_le_bytes());
            for command in &entry.commands {
                hash_bytes(&mut hasher, command.as_bytes());
            }
        }
        hex_digest(hasher.finalize().as_slice())
    }

    /// Validate format/schema and config contents before applying a pull.
    ///
    /// # Errors
    ///
    /// Returns a message when the snapshot is unsupported or malformed.
    pub fn validate(&self) -> Result<(), String> {
        if self.format != FORMAT_VERSION {
            return Err(format!(
                "unsupported cloud backup format {} (this aspi-k supports format {FORMAT_VERSION})",
                self.format
            ));
        }
        if self.schema_version > aspi_k_config::CONFIG_SCHEMA_VERSION {
            return Err(format!(
                "cloud backup uses config schema {} but this aspi-k supports up to {}; update aspi-k on this device first",
                self.schema_version,
                aspi_k_config::CONFIG_SCHEMA_VERSION
            ));
        }
        aspi_k_config::decode(&self.config)
            .map_err(|err| format!("invalid config in cloud backup: {err}"))?;
        for entry in &self.history {
            if !session::valid_pane_id(&entry.pane_id) {
                return Err(format!(
                    "cloud backup contains invalid pane id {:?}",
                    entry.pane_id
                ));
            }
        }
        Ok(())
    }

    /// Convert this snapshot to the TOML file stored in GitHub.
    ///
    /// # Errors
    ///
    /// Returns a message when serialization fails.
    pub fn encode(&self) -> Result<String, String> {
        toml::to_string_pretty(self)
            .map_err(|err| format!("could not serialise cloud backup: {err}"))
    }

    /// Parse a snapshot file.
    ///
    /// # Errors
    ///
    /// Returns a message when TOML parsing or validation fails.
    pub fn decode(text: &str) -> Result<Self, String> {
        let snapshot: Self =
            toml::from_str(text).map_err(|err| format!("invalid cloud backup file: {err}"))?;
        snapshot.validate()?;
        Ok(snapshot)
    }
}

fn hash_bytes(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

fn hex_digest(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Local sync state path (next to config, never synced).
#[must_use]
pub fn state_path() -> PathBuf {
    aspi_k_config::default_path().with_file_name("cloud_sync.toml")
}

/// Local-only base snapshot: the last cloud snapshot this device reviewed or
/// synced. Never uploaded; used for three-way review diffs and deletion
/// detection.
#[must_use]
pub fn base_path() -> PathBuf {
    aspi_k_config::default_path().with_file_name("cloud_sync_base.toml")
}

/// Load the local base snapshot, if present and valid.
#[must_use]
pub fn load_base() -> Option<SyncSnapshot> {
    let text = std::fs::read_to_string(base_path()).ok()?;
    SyncSnapshot::decode(&text).ok()
}

/// Save the local base snapshot atomically with owner-only permissions.
///
/// # Errors
///
/// Returns a message when encoding or writing fails.
pub fn save_base(snapshot: &SyncSnapshot) -> Result<(), String> {
    let path = base_path();
    let text = snapshot.encode()?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|err| format!("could not create {}: {err}", parent.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
    }
    let tmp = path.with_file_name(format!(
        ".cloud_sync_base.toml.tmp-{}",
        unique_temp_suffix()
    ));
    write_private_file(&tmp, text.as_bytes())?;
    std::fs::rename(&tmp, &path).map_err(|err| {
        let _ = std::fs::remove_file(&tmp);
        format!("could not replace {}: {err}", path.display())
    })
}

/// Remove the local base snapshot (used on sign-out or repo/branch changes).
pub fn clear_base() {
    let _ = std::fs::remove_file(base_path());
}

/// Load local-only cloud sync state.
#[must_use]
pub fn load_state() -> SyncState {
    let mut state = std::fs::read_to_string(state_path())
        .ok()
        .and_then(|text| toml::from_str::<SyncState>(&text).ok())
        .unwrap_or_default();
    state.normalize();
    state
}

/// Save local-only cloud sync state atomically.
///
/// # Errors
///
/// Returns a message when serializing/writing fails.
pub fn save_state(state: &SyncState) -> Result<(), String> {
    let path = state_path();
    let mut state = state.clone();
    state.normalize();
    let text = toml::to_string_pretty(&state)
        .map_err(|err| format!("could not serialise cloud sync state: {err}"))?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|err| format!("could not create {}: {err}", parent.display()))?;
    }
    let tmp = path.with_file_name(format!(".cloud_sync.toml.tmp-{}", unique_temp_suffix()));
    std::fs::write(&tmp, text)
        .map_err(|err| format!("could not write {}: {err}", tmp.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, &path)
        .map_err(|err| format!("could not replace {}: {err}", path.display()))
}

fn unique_temp_suffix() -> String {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let counter = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    format!("{}-{nanos}-{counter}", std::process::id())
}

fn keyring_entry() -> Result<keyring::Entry, String> {
    keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER)
        .map_err(|err| format!("OS keychain unavailable: {err}"))
}

/// Stored GitHub credential. OAuth credentials include rotating refresh-token
/// metadata; manually configured fine-grained PATs use `auth = "pat"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubCredential {
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub expires_at: Option<u64>,
    #[serde(default)]
    pub refresh_expires_at: Option<u64>,
    #[serde(default)]
    pub login: Option<String>,
    #[serde(default = "default_auth_kind")]
    pub auth: String,
}

fn default_auth_kind() -> String {
    "pat".to_string()
}

impl GithubCredential {
    fn pat(token: &str) -> Self {
        Self {
            access_token: token.to_string(),
            refresh_token: None,
            expires_at: None,
            refresh_expires_at: None,
            login: None,
            auth: "pat".to_string(),
        }
    }
}

fn validate_token_chars(token: &str) -> Result<(), String> {
    if token.is_empty()
        || token
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control() || ch == '"' || ch == '\\')
    {
        return Err("GitHub token contains invalid characters".to_string());
    }
    Ok(())
}

/// Load the credential from the OS keychain, migrating legacy plaintext PAT
/// entries transparently.
///
/// # Errors
///
/// Returns a message when the keychain cannot be accessed or stored JSON is malformed.
pub fn load_credential() -> Result<Option<GithubCredential>, String> {
    let raw = match keyring_entry()?.get_password() {
        Ok(password) => password.trim().to_string(),
        Err(keyring::Error::NoEntry) => return Ok(None),
        Err(err) => {
            return Err(format!(
                "could not read GitHub credential from OS keychain: {err}"
            ));
        }
    };
    if raw.is_empty() {
        return Ok(None);
    }
    if let Ok(mut credential) = serde_json::from_str::<GithubCredential>(&raw) {
        if credential.access_token.trim().is_empty() {
            return Err("stored GitHub credential has an empty access token".to_string());
        }
        validate_token_chars(&credential.access_token)?;
        if credential.auth.trim().is_empty() {
            credential.auth = default_auth_kind();
        }
        return Ok(Some(credential));
    }
    if raw.starts_with('{') {
        return Err("stored GitHub credential is invalid".to_string());
    }
    // Legacy plaintext PAT format written by earlier Cloud Sync versions.
    validate_token_chars(&raw)?;
    Ok(Some(GithubCredential::pat(&raw)))
}

/// Persist a GitHub credential in the OS keychain.
///
/// # Errors
///
/// Returns a message when the credential is malformed or the keychain write fails.
pub fn save_credential(credential: &GithubCredential) -> Result<(), String> {
    validate_token_chars(&credential.access_token)?;
    if let Some(refresh) = &credential.refresh_token {
        validate_token_chars(refresh)?;
    }
    let raw = serde_json::to_string(credential)
        .map_err(|err| format!("could not serialize GitHub credential: {err}"))?;
    keyring_entry()?
        .set_password(&raw)
        .map_err(|err| format!("could not save GitHub credential in OS keychain: {err}"))
}

/// Delete the stored GitHub credential from the OS keychain.
///
/// # Errors
///
/// Returns a message when the keychain cannot be accessed or deleted.
pub fn clear_credential() -> Result<(), String> {
    match keyring_entry()?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(err) => Err(format!(
            "could not remove GitHub credential from OS keychain: {err}"
        )),
    }
}

/// True when some GitHub credential (OAuth or PAT) is stored.
///
/// # Errors
///
/// Returns a message when the keychain cannot be accessed.
pub fn has_credential() -> Result<bool, String> {
    Ok(load_credential()?.is_some())
}

/// Return a valid access token, refreshing an expiring OAuth token
/// automatically and persisting the rotated refresh token.
///
/// # Errors
///
/// Returns a message when the keychain or token refresh fails.
pub fn load_token() -> Result<Option<String>, String> {
    let Some(mut credential) = load_credential()? else {
        return Ok(None);
    };
    ensure_credential_valid(&mut credential)?;
    Ok(Some(credential.access_token))
}

fn ensure_credential_valid(credential: &mut GithubCredential) -> Result<(), String> {
    let now = unix_now_secs();
    let needs_refresh = credential.auth == "oauth"
        && credential
            .expires_at
            .is_some_and(|expires| expires <= now.saturating_add(TOKEN_REFRESH_SKEW_SECS));
    if needs_refresh {
        refresh_oauth_credential(credential)?;
        save_credential(credential)?;
    }
    if credential.auth == "oauth" && credential.expires_at.is_some_and(|expires| expires <= now) {
        return Err(
            "GitHub access token expired. Sign out and click Sign in with GitHub again."
                .to_string(),
        );
    }
    Ok(())
}

/// Save a manually supplied PAT in the OS keychain.
///
/// # Errors
///
/// Returns a message when the token is malformed or the keychain write fails.
pub fn save_token(token: &str) -> Result<(), String> {
    let token = token.trim();
    validate_token_chars(token)?;
    save_credential(&GithubCredential::pat(token))
}

/// Parse `owner/repo` or a github.com HTTPS/SSH URL.
///
/// # Errors
///
/// Returns a message when the repository reference is not a GitHub repo.
pub fn parse_repo(input: &str) -> Result<(String, String), String> {
    let raw = input.trim();
    if raw.is_empty() {
        return Err("Repository cannot be empty".to_string());
    }
    let mut value = raw.to_string();
    if let Some(rest) = value.strip_prefix("https://github.com/") {
        value = rest.to_string();
    } else if let Some(rest) = value.strip_prefix("http://github.com/") {
        value = rest.to_string();
    } else if let Some(rest) = value.strip_prefix("github.com/") {
        value = rest.to_string();
    } else if let Some(rest) = value.strip_prefix("git@github.com:") {
        value = rest.to_string();
    }
    let value = value.trim_end_matches('/').trim_end_matches(".git");
    let mut parts = value.split('/');
    let owner = parts.next().unwrap_or("").trim();
    let repo = parts.next().unwrap_or("").trim();
    if owner.is_empty() || repo.is_empty() || parts.next().is_some() {
        return Err(format!(
            "expected owner/repo or https://github.com/owner/repo, got {input:?}"
        ));
    }
    let valid = |part: &str| {
        !part.is_empty()
            && part.len() <= 100
            && part
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
    };
    if owner == "." || owner == ".." || repo == "." || repo == ".." || !valid(owner) || !valid(repo)
    {
        return Err(format!("invalid GitHub repository name {input:?}"));
    }
    Ok((owner.to_string(), repo.to_string()))
}

pub fn validate_branch(branch: &str) -> Result<(), String> {
    let branch = branch.trim();
    if branch.is_empty() {
        return Err("Branch cannot be empty".to_string());
    }
    if branch.len() > 200
        || branch
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
        || branch == "."
        || branch == ".."
        || branch.contains("..")
        || branch.contains('\\')
        || branch.contains('~')
        || branch.contains('^')
        || branch.contains(':')
        || branch.contains('?')
        || branch.contains('*')
        || branch.contains('[')
    {
        return Err(format!("invalid branch name {branch:?}"));
    }
    Ok(())
}

fn percent_encode_query(input: &str) -> String {
    let mut out = String::new();
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Current unix timestamp in seconds.
#[must_use]
pub fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

/// Best-effort device name recorded with pushed snapshots.
#[must_use]
pub fn device_name() -> String {
    let raw = std::env::var("COMPUTERNAME")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| {
            std::env::var("HOSTNAME")
                .ok()
                .filter(|value| !value.trim().is_empty())
        })
        .or_else(|| {
            std::fs::read_to_string("/etc/hostname")
                .ok()
                .map(|text| text.trim().to_string())
                .filter(|value| !value.is_empty())
        })
        .unwrap_or_else(|| "unknown-device".to_string());
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
        .take(64)
        .collect();
    if cleaned.is_empty() {
        "unknown-device".to_string()
    } else {
        cleaned
    }
}

/// Format a unix timestamp as `YYYY-MM-DD HH:MM UTC`.
#[must_use]
pub fn format_time(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02} UTC")
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    let year = year + i64::from(month <= 2);
    (year, month as u32, day as u32)
}

/// Shell history format used for local per-pane files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryShell {
    Bash,
    Zsh,
    PowerShell,
    Fish,
}

impl HistoryShell {
    /// Stable name stored in snapshot entries.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Bash => "bash",
            Self::Zsh => "zsh",
            Self::PowerShell => "pwsh",
            Self::Fish => "fish",
        }
    }
}

fn shell_for_extension(extension: &str) -> Option<HistoryShell> {
    match extension {
        "bash_history" => Some(HistoryShell::Bash),
        "zsh_history" => Some(HistoryShell::Zsh),
        "ps_history" => Some(HistoryShell::PowerShell),
        "fish_history" => Some(HistoryShell::Fish),
        _ => None,
    }
}

/// Parse raw shell history text into commands.
#[must_use]
pub fn parse_history_text(shell: HistoryShell, text: &str) -> Vec<String> {
    match shell {
        HistoryShell::Bash | HistoryShell::PowerShell => parse_plain_history(text),
        HistoryShell::Zsh => parse_zsh_history(text),
        HistoryShell::Fish => parse_fish_history(text),
    }
}

fn parse_plain_history(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        // Bash timestamp entries look like `#1700000000`.
        if let Some(rest) = trimmed.strip_prefix('#')
            && !rest.is_empty()
            && rest.chars().all(|ch| ch.is_ascii_digit())
        {
            continue;
        }
        out.push(trimmed.to_string());
    }
    out
}

fn parse_zsh_history(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut continuation: Option<String> = None;
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        let mut command = if let Some(rest) = line.strip_prefix(": ") {
            match rest.split_once(';') {
                Some((meta, command)) if meta.contains(':') => command.to_string(),
                _ => line.to_string(),
            }
        } else {
            line.to_string()
        };
        if let Some(prefix) = continuation.take() {
            command = format!("{prefix}\n{command}");
        }
        if command.ends_with('\\') {
            continuation = Some(command.trim_end_matches('\\').to_string());
            continue;
        }
        let trimmed = command.trim();
        if !trimmed.is_empty() {
            out.push(trimmed.to_string());
        }
    }
    if let Some(prefix) = continuation {
        let trimmed = prefix.trim();
        if !trimmed.is_empty() {
            out.push(trimmed.to_string());
        }
    }
    out
}

fn fish_unescape_command(raw: &str) -> String {
    let mut out = String::new();
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('\\') => out.push('\\'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

fn parse_fish_history(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        if let Some(rest) = line.trim_start().strip_prefix("- cmd: ") {
            let command = fish_unescape_command(rest);
            let trimmed = command.trim();
            if !trimmed.is_empty() {
                out.push(trimmed.to_string());
            }
        }
    }
    out
}

fn escape_fish_command(command: &str) -> String {
    command
        .replace('\\', "\\\\")
        .replace('\n', "\\n")
        .replace('\r', "")
}

/// Format commands into fish's history file format.
#[must_use]
pub fn format_fish_history(commands: &[String]) -> String {
    let mut out = String::new();
    for command in commands {
        let command = command.trim();
        if command.is_empty() {
            continue;
        }
        out.push_str("- cmd: ");
        out.push_str(&escape_fish_command(command));
        out.push_str("\n  when: 0\n");
    }
    out
}

fn truncate_commands(mut commands: Vec<String>) -> Vec<String> {
    if commands.len() > MAX_HISTORY_COMMANDS_PER_PANE {
        commands.drain(..commands.len() - MAX_HISTORY_COMMANDS_PER_PANE);
    }
    commands
}

fn fish_data_dir() -> Option<PathBuf> {
    let data_dir = std::env::var_os("XDG_DATA_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| aspi_k_config::home_dir().map(|home| home.join(".local").join("share")))?;
    Some(data_dir.join("fish"))
}

/// Path to fish's per-pane history file when a pane runs fish with
/// `ASPI_K_HISTORY_SESSION`.
#[must_use]
pub fn fish_history_path(pane_id: &str) -> Option<PathBuf> {
    if !session::valid_pane_id(pane_id) {
        return None;
    }
    let session_name = format!("aspi_k_{}", pane_id.replace('-', "_"));
    Some(fish_data_dir()?.join(format!("{session_name}_history")))
}

fn write_private_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|err| format!("could not create {}: {err}", parent.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
    }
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
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

/// Remove fish per-pane history files for panes no longer referenced.
pub fn cleanup_fish_history(keep: &BTreeSet<String>) {
    let Some(dir) = fish_data_dir() else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    let expected: BTreeSet<String> = keep
        .iter()
        .map(|pane_id| format!("aspi_k_{}_history", pane_id.replace('-', "_")))
        .collect();
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if name.starts_with("aspi_k_") && name.ends_with("_history") && !expected.contains(name) {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Materialize fish's history file for a restored pane when fish starts.
///
/// # Errors
///
/// Returns a message when the history file cannot be written.
pub fn prepare_fish_history_for_pane(pane_id: &str) -> Result<(), String> {
    let history_dir = session::history_dir();
    let Some(commands) = session::load_synced_history_in(&history_dir, pane_id) else {
        return Ok(());
    };
    if commands.is_empty() {
        return Ok(());
    }
    let Some(path) = fish_history_path(pane_id) else {
        return Ok(());
    };
    write_private_file(&path, format_fish_history(&commands).as_bytes())?;
    session::remove_synced_history_in(&history_dir, pane_id);
    Ok(())
}

fn read_history_file(path: &Path, shell: HistoryShell) -> Option<Vec<String>> {
    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_HISTORY_FILE_BYTES {
        return None;
    }
    let text = std::fs::read_to_string(path).ok()?;
    let commands = truncate_commands(parse_history_text(shell, &text));
    (!commands.is_empty()).then_some(commands)
}

/// Find the newest local history file for `pane_id` in `history_dir` (or fish's
/// data-dir history file), preferring a pending portable cloud seed.
fn local_pane_history(pane_id: &str, history_dir: &Path) -> Option<(String, Vec<String>)> {
    if !session::valid_pane_id(pane_id) {
        return None;
    }
    // A pending cloud seed (written by Pull) is authoritative until the pane
    // spawns and materializes it into its shell-specific history file.
    if let Some(commands) = session::load_synced_history_in(history_dir, pane_id) {
        let commands = truncate_commands(commands);
        if !commands.is_empty() {
            return Some(("portable".to_string(), commands));
        }
    }
    let prefix = format!("{pane_id}.");
    let mut candidates: Vec<(SystemTime, String, Vec<String>)> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(history_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            let Some(extension) = name.strip_prefix(&prefix) else {
                continue;
            };
            let Some(shell) = shell_for_extension(extension) else {
                continue;
            };
            if let Some(commands) = read_history_file(&path, shell) {
                let modified = entry
                    .metadata()
                    .and_then(|meta| meta.modified())
                    .unwrap_or(UNIX_EPOCH);
                candidates.push((modified, shell.name().to_string(), commands));
            }
        }
    }
    if let Some(path) = fish_history_path(pane_id)
        && let Some(commands) = read_history_file(&path, HistoryShell::Fish)
    {
        let modified = std::fs::metadata(&path)
            .and_then(|meta| meta.modified())
            .unwrap_or(UNIX_EPOCH);
        candidates.push((modified, "fish".to_string(), commands));
    }
    candidates
        .into_iter()
        .max_by_key(|(time, _, _)| *time)
        .map(|(_, shell, commands)| (shell, commands))
}

/// Build a snapshot from local config/workspaces/history. Pane ids are kept;
/// detected shell env state is stripped.
#[must_use]
pub fn build_local_snapshot(
    config_toml: &str,
    workspaces: &[(String, Vec<SessionNode>)],
    history_dir: &Path,
    pushed_at: u64,
    device: &str,
) -> SyncSnapshot {
    let mut workspaces = workspaces.to_vec();
    session::strip_workspaces_shell_env(&mut workspaces);
    let pane_ids = session::referenced_pane_ids(&workspaces);
    let mut history = Vec::new();
    for pane_id in pane_ids {
        if let Some((shell, commands)) = local_pane_history(&pane_id, history_dir)
            && !commands.is_empty()
        {
            history.push(PaneHistory {
                pane_id,
                shell,
                commands,
            });
        }
    }
    history.sort_by(|a, b| a.pane_id.cmp(&b.pane_id));
    SyncSnapshot {
        format: FORMAT_VERSION,
        schema_version: aspi_k_config::CONFIG_SCHEMA_VERSION,
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        pushed_at,
        device: device.to_string(),
        config: config_toml.to_string(),
        workspaces: session::encode_workspaces(&workspaces),
        history,
    }
}

/// Compute the content id of the current local snapshot without recording
/// push metadata.
///
/// # Errors
///
/// Returns a message only if the config serialization is invalid.
pub fn local_snapshot_id(
    config_toml: &str,
    workspaces: &[(String, Vec<SessionNode>)],
    history_dir: &Path,
) -> String {
    build_local_snapshot(config_toml, workspaces, history_dir, 0, "").content_id()
}

fn sanitize_nodes(nodes: &mut [SessionNode]) {
    for node in nodes {
        match node {
            SessionNode::Leaf { pane_id, .. } => {
                if pane_id
                    .as_deref()
                    .is_some_and(|id| !session::valid_pane_id(id))
                {
                    *pane_id = None;
                }
            }
            SessionNode::Titled { node, .. } => sanitize_nodes(std::slice::from_mut(node)),
            SessionNode::Split { first, second, .. } => {
                sanitize_nodes(std::slice::from_mut(first));
                sanitize_nodes(std::slice::from_mut(second));
            }
        }
    }
}

/// Decode and sanitize workspace definitions from a pulled snapshot.
#[must_use]
pub fn pull_workspaces(snapshot: &SyncSnapshot) -> Vec<(String, Vec<SessionNode>)> {
    let mut workspaces = session::decode_workspaces(&snapshot.workspaces);
    session::strip_workspaces_shell_env(&mut workspaces);
    for (_, tabs) in &mut workspaces {
        sanitize_nodes(tabs);
    }
    workspaces
}

fn stage_pulled_history_in(
    history_dir: &Path,
    new_workspaces: &[(String, Vec<SessionNode>)],
    history: &[PaneHistory],
) -> Result<(), String> {
    let new_ids = session::referenced_pane_ids(new_workspaces);
    for entry in history {
        if !new_ids.contains(&entry.pane_id) || !session::valid_pane_id(&entry.pane_id) {
            continue;
        }
        let commands = truncate_commands(entry.commands.clone());
        if commands.is_empty() {
            continue;
        }
        session::save_synced_history_in(history_dir, &entry.pane_id, &commands)?;
    }
    Ok(())
}

fn cleanup_replaced_history_in(
    history_dir: &Path,
    old_workspaces: &[(String, Vec<SessionNode>)],
    new_workspaces: &[(String, Vec<SessionNode>)],
    history: &[PaneHistory],
) {
    let old_ids: BTreeSet<String> = session::referenced_pane_ids(old_workspaces);
    let new_ids: BTreeSet<String> = session::referenced_pane_ids(new_workspaces);
    let seeded_ids: BTreeSet<String> = history
        .iter()
        .filter(|entry| {
            new_ids.contains(&entry.pane_id)
                && session::valid_pane_id(&entry.pane_id)
                && !truncate_commands(entry.commands.clone()).is_empty()
        })
        .map(|entry| entry.pane_id.clone())
        .collect();
    let affected: BTreeSet<String> = old_ids.union(&new_ids).cloned().collect();
    for pane_id in &affected {
        if seeded_ids.contains(pane_id) {
            session::remove_pane_shell_history_files_in(history_dir, pane_id);
        } else {
            session::remove_pane_history_files_in(history_dir, pane_id);
        }
        if let Some(path) = fish_history_path(pane_id) {
            let _ = std::fs::remove_file(path);
        }
    }
}

// ---------------------------------------------------------------------------
// GitHub API
// ---------------------------------------------------------------------------

struct HttpResponse {
    status: u16,
    body: Vec<u8>,
}

fn validate_token(token: &str) -> Result<(), String> {
    if token.is_empty()
        || token
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control() || ch == '"' || ch == '\\')
    {
        return Err("GitHub token contains invalid characters".to_string());
    }
    Ok(())
}

struct TempBodyFile {
    path: PathBuf,
}

impl Drop for TempBodyFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn create_temp_body_file(body: &[u8]) -> Result<TempBodyFile, String> {
    let path = std::env::temp_dir().join(format!("aspi-k-sync-body-{}.json", unique_temp_suffix()));
    #[cfg(unix)]
    use std::os::unix::fs::OpenOptionsExt as _;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options
        .open(&path)
        .map_err(|err| format!("could not create {}: {err}", path.display()))?;
    if let Err(err) = file.write_all(body) {
        let _ = std::fs::remove_file(&path);
        return Err(format!("could not write {}: {err}", path.display()));
    }
    Ok(TempBodyFile { path })
}

fn curl_request(
    method: &str,
    url: &str,
    token: Option<&str>,
    accept: Option<&str>,
    body: Option<&[u8]>,
) -> Result<HttpResponse, String> {
    curl_request_with_content_type(method, url, token, accept, body, None)
}

fn curl_request_with_content_type(
    method: &str,
    url: &str,
    token: Option<&str>,
    accept: Option<&str>,
    body: Option<&[u8]>,
    content_type: Option<&str>,
) -> Result<HttpResponse, String> {
    if let Some(token) = token {
        validate_token(token)?;
    }
    let body_file = body.map(create_temp_body_file).transpose()?;
    let mut command = Command::new("curl");
    command.args([
        "-sS",
        "--max-time",
        "45",
        "-K",
        "-",
        "-w",
        "\n%{http_code}",
        "-X",
        method,
    ]);
    if let Some(file) = &body_file {
        command.arg("--data-binary");
        command.arg(format!("@{}", file.path.display()));
    }
    command.arg(url);
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|err| format!("could not run curl: {err}"))?;
    {
        let mut config = String::from("user-agent = \"aspi-k\"\n");
        if let Some(token) = token {
            config.push_str(&format!("header = \"Authorization: Bearer {token}\"\n"));
        }
        let accept = accept.unwrap_or("application/vnd.github+json");
        config.push_str(&format!("header = \"Accept: {accept}\"\n"));
        config.push_str("header = \"X-GitHub-Api-Version: 2022-11-28\"\n");
        if body.is_some() {
            let content_type = content_type.unwrap_or("application/json");
            config.push_str(&format!("header = \"Content-Type: {content_type}\"\n"));
        }
        if let Some(mut stdin) = child.stdin.take()
            && let Err(err) = stdin.write_all(config.as_bytes())
        {
            drop(stdin);
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("could not configure curl: {err}"));
        }
    }
    let output = child
        .wait_with_output()
        .map_err(|err| format!("could not run curl: {err}"))?;
    drop(body_file);
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "GitHub request failed (curl {}): {}",
            output.status,
            stderr.trim()
        ));
    }
    let stdout = output.stdout;
    let split = stdout
        .iter()
        .rposition(|byte| *byte == b'\n')
        .ok_or_else(|| "GitHub response had no status code".to_string())?;
    let status_text = String::from_utf8_lossy(&stdout[split + 1..]);
    let status = status_text
        .trim()
        .parse::<u16>()
        .map_err(|err| format!("invalid GitHub HTTP status {status_text:?}: {err}"))?;
    Ok(HttpResponse {
        status,
        body: stdout[..split].to_vec(),
    })
}

fn github_error(status: u16, body: &[u8]) -> String {
    let value = serde_json::from_slice::<serde_json::Value>(body).ok();
    let message = value
        .as_ref()
        .and_then(|value| value.get("message"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .trim();
    let detail = if message.is_empty() {
        String::from_utf8_lossy(body).trim().to_string()
    } else {
        message.to_string()
    };
    let suffix = if detail.is_empty() {
        String::new()
    } else {
        format!(": {detail}")
    };
    match status {
        401 => "Authentication failed. Check that your GitHub token is valid".to_string(),
        403 if detail.to_ascii_lowercase().contains("rate limit") => {
            "GitHub API rate limit exceeded. Try again later".to_string()
        }
        403 => format!("Access denied (403){suffix}"),
        404 => format!("Repository or file not found (404){suffix}"),
        422 => format!("GitHub rejected the request (422){suffix}"),
        other => format!("GitHub API returned HTTP {other}{suffix}"),
    }
}

fn form_body(pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .map(|(key, value)| {
            format!(
                "{}={}",
                percent_encode_query(key),
                percent_encode_query(value)
            )
        })
        .collect::<Vec<_>>()
        .join("&")
}

fn curl_form_post(url: &str, body: &str) -> Result<HttpResponse, String> {
    curl_request_with_content_type(
        "POST",
        url,
        None,
        Some("application/json"),
        Some(body.as_bytes()),
        Some("application/x-www-form-urlencoded"),
    )
}

fn oauth_error_description(value: &serde_json::Value, fallback: &str) -> String {
    let code = value
        .get("error")
        .and_then(serde_json::Value::as_str)
        .unwrap_or(fallback);
    let detail = value
        .get("error_description")
        .and_then(serde_json::Value::as_str)
        .or_else(|| value.get("message").and_then(serde_json::Value::as_str))
        .unwrap_or("")
        .trim();
    match code {
        "authorization_pending" => "Authorization is still pending".to_string(),
        "slow_down" => "GitHub asked to slow down polling".to_string(),
        "expired_token" => "GitHub sign-in code expired".to_string(),
        "access_denied" => "GitHub authorization was denied".to_string(),
        "device_flow_disabled" => {
            "Device Flow is disabled for the aspi-k GitHub OAuth App".to_string()
        }
        "incorrect_client_credentials" => "Invalid GitHub OAuth client ID".to_string(),
        "bad_refresh_token" => {
            "GitHub sign-in expired. Sign out and click Sign in with GitHub again.".to_string()
        }
        "unsupported_grant_type" => "Unsupported GitHub OAuth grant type".to_string(),
        other if !detail.is_empty() => format!("{other}: {detail}"),
        other if !other.is_empty() => other.to_string(),
        _ => detail.to_string(),
    }
}

fn oauth_http_error(context: &str, response: &HttpResponse) -> String {
    if let Ok(value) = serde_json::from_slice::<serde_json::Value>(&response.body) {
        let detail = oauth_error_description(&value, "");
        if !detail.is_empty() {
            return format!("{context}: {detail}");
        }
    }
    format!("{context} failed (HTTP {})", response.status)
}

/// Device-code response returned by GitHub's Device Flow.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceCode {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub expires_in: u64,
    pub interval: u64,
}

fn parse_device_code(value: &serde_json::Value) -> Result<DeviceCode, String> {
    let string_field = |name: &str| {
        value
            .get(name)
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_string)
    };
    let device_code =
        string_field("device_code").ok_or_else(|| "GitHub device code missing".to_string())?;
    let user_code =
        string_field("user_code").ok_or_else(|| "GitHub user code missing".to_string())?;
    let verification_uri = string_field("verification_uri")
        .unwrap_or_else(|| "https://github.com/login/device".to_string());
    let expires_in = value
        .get("expires_in")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(900);
    let interval = value
        .get("interval")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(5)
        .max(5);
    Ok(DeviceCode {
        device_code,
        user_code,
        verification_uri,
        expires_in,
        interval,
    })
}

fn credential_from_token_json(value: &serde_json::Value, now: u64) -> Option<GithubCredential> {
    let access_token = value
        .get("access_token")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|token| !token.is_empty())?
        .to_string();
    let refresh_token = value
        .get("refresh_token")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .map(str::to_string);
    let expires_at = value
        .get("expires_in")
        .and_then(serde_json::Value::as_u64)
        .map(|seconds| now.saturating_add(seconds));
    let refresh_expires_at = value
        .get("refresh_token_expires_in")
        .and_then(serde_json::Value::as_u64)
        .map(|seconds| now.saturating_add(seconds));
    Some(GithubCredential {
        access_token,
        refresh_token,
        expires_at,
        refresh_expires_at,
        login: None,
        auth: "oauth".to_string(),
    })
}

/// Result of one Device Flow token poll.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DevicePoll {
    Pending,
    SlowDown(u64),
    Authorized(GithubCredential),
    Denied,
    Expired,
}

/// Start GitHub OAuth Device Flow and return the code/URL to show the user.
///
/// # Errors
///
/// Returns a message for network/API failures.
pub fn start_device_flow() -> Result<DeviceCode, String> {
    let body = form_body(&[("client_id", OAUTH_CLIENT_ID), ("scope", OAUTH_SCOPE)]);
    let response = curl_form_post("https://github.com/login/device/code", &body)?;
    if response.status != 200 {
        return Err(oauth_http_error("GitHub device login", &response));
    }
    let value: serde_json::Value = serde_json::from_slice(&response.body)
        .map_err(|err| format!("invalid GitHub device login response: {err}"))?;
    parse_device_code(&value)
}

/// Poll once for GitHub OAuth Device Flow authorization.
///
/// # Errors
///
/// Returns a message for network/API failures.
pub fn poll_device_flow(device_code: &str) -> Result<DevicePoll, String> {
    let body = form_body(&[
        ("client_id", OAUTH_CLIENT_ID),
        ("device_code", device_code),
        ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
    ]);
    let response = curl_form_post("https://github.com/login/oauth/access_token", &body)?;
    if response.status != 200 {
        return Err(oauth_http_error("GitHub login", &response));
    }
    let value: serde_json::Value = serde_json::from_slice(&response.body)
        .map_err(|err| format!("invalid GitHub login response: {err}"))?;
    let now = unix_now_secs();
    if let Some(credential) = credential_from_token_json(&value, now) {
        return Ok(DevicePoll::Authorized(credential));
    }
    let error = value
        .get("error")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    match error {
        "authorization_pending" => Ok(DevicePoll::Pending),
        "slow_down" => Ok(DevicePoll::SlowDown(
            value
                .get("interval")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0),
        )),
        "expired_token" => Ok(DevicePoll::Expired),
        "access_denied" => Ok(DevicePoll::Denied),
        "" => Err("GitHub login response had no access token or error".to_string()),
        other => Err(format!(
            "GitHub login failed: {}",
            oauth_error_description(&value, other)
        )),
    }
}

fn refresh_oauth_credential(credential: &mut GithubCredential) -> Result<(), String> {
    let Some(refresh_token) = credential.refresh_token.clone() else {
        return Err(
            "GitHub access token expired. Sign out and click Sign in with GitHub again."
                .to_string(),
        );
    };
    let now = unix_now_secs();
    if credential
        .refresh_expires_at
        .is_some_and(|expires| expires <= now)
    {
        return Err(
            "GitHub sign-in expired. Sign out and click Sign in with GitHub again.".to_string(),
        );
    }
    let body = form_body(&[
        ("client_id", OAUTH_CLIENT_ID),
        ("grant_type", "refresh_token"),
        ("refresh_token", &refresh_token),
    ]);
    let response = curl_form_post("https://github.com/login/oauth/access_token", &body)?;
    if response.status != 200 {
        return Err(oauth_http_error("GitHub token refresh", &response));
    }
    let value: serde_json::Value = serde_json::from_slice(&response.body)
        .map_err(|err| format!("invalid GitHub token refresh response: {err}"))?;
    if let Some(mut refreshed) = credential_from_token_json(&value, now) {
        refreshed.login = credential.login.clone();
        *credential = refreshed;
        return Ok(());
    }
    let error = value
        .get("error")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    let description = oauth_error_description(&value, error);
    if error == "bad_refresh_token" {
        Err(description)
    } else {
        Err(format!("GitHub token refresh failed: {description}"))
    }
}

fn fetch_github_login(token: &str) -> Result<String, String> {
    let response = curl_request(
        "GET",
        "https://api.github.com/user",
        Some(token),
        None,
        None,
    )?;
    if response.status != 200 {
        return Err(github_error(response.status, &response.body));
    }
    let value: serde_json::Value = serde_json::from_slice(&response.body)
        .map_err(|err| format!("invalid GitHub user response: {err}"))?;
    value
        .get("login")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|login| !login.is_empty())
        .map(str::to_string)
        .ok_or_else(|| "GitHub user response had no login".to_string())
}

fn repo_info_from_json(
    value: &serde_json::Value,
    fallback_owner: &str,
    fallback_repo: &str,
) -> Result<(String, String), String> {
    let full_name = value
        .get("full_name")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| format!("{fallback_owner}/{fallback_repo}"));
    if value.get("private").and_then(serde_json::Value::as_bool) != Some(true) {
        return Err(format!(
            "{full_name} is public. aspi-k Cloud Sync requires a private repository; rename/delete it or use Advanced configuration."
        ));
    }
    let default_branch = value
        .get("default_branch")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|branch| !branch.is_empty())
        .unwrap_or("main")
        .to_string();
    Ok((full_name, default_branch))
}

fn ensure_auto_repo(owner: &str, token: &str) -> Result<(String, String), String> {
    let url = repo_api_url(owner, AUTO_REPO_NAME);
    let response = curl_request("GET", &url, Some(token), None, None)?;
    match response.status {
        200 => {
            let value: serde_json::Value = serde_json::from_slice(&response.body)
                .map_err(|err| format!("invalid GitHub repository response: {err}"))?;
            repo_info_from_json(&value, owner, AUTO_REPO_NAME)
        }
        404 => {
            let payload = serde_json::json!({
                "name": AUTO_REPO_NAME,
                "private": true,
                "description": "aspi-k settings backup",
                "auto_init": true,
            });
            let body = serde_json::to_vec(&payload)
                .map_err(|err| format!("could not serialise repository request: {err}"))?;
            let response = curl_request(
                "POST",
                "https://api.github.com/user/repos",
                Some(token),
                None,
                Some(&body),
            )?;
            if response.status == 200 || response.status == 201 {
                let value: serde_json::Value = serde_json::from_slice(&response.body)
                    .map_err(|err| format!("invalid GitHub repository response: {err}"))?;
                return repo_info_from_json(&value, owner, AUTO_REPO_NAME);
            }
            if response.status == 422 {
                // Repository may have been created concurrently; fetch it once.
                let again = curl_request("GET", &url, Some(token), None, None)?;
                if again.status == 200 {
                    let value: serde_json::Value = serde_json::from_slice(&again.body)
                        .map_err(|err| format!("invalid GitHub repository response: {err}"))?;
                    return repo_info_from_json(&value, owner, AUTO_REPO_NAME);
                }
            }
            Err(github_error(response.status, &response.body))
        }
        _ => Err(github_error(response.status, &response.body)),
    }
}

/// Result of one-click GitHub login and automatic private repo setup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginSetup {
    pub login: String,
    pub repo: String,
    pub branch: String,
    pub remote: Option<RemoteMeta>,
    pub check_error: Option<String>,
}

/// Fetch the authenticated user, prove/create the private `aspi-k-settings`
/// repo, store the OAuth credential in the OS keychain and check the cloud copy.
///
/// # Errors
///
/// Returns a message when user lookup, repo provisioning or keychain storage fails.
pub fn complete_oauth_login(mut credential: GithubCredential) -> Result<LoginSetup, String> {
    validate_token_chars(&credential.access_token)?;
    let login = fetch_github_login(&credential.access_token)?;
    let (repo, branch) = ensure_auto_repo(&login, &credential.access_token)?;
    credential.login = Some(login.clone());
    credential.auth = "oauth".to_string();
    save_credential(&credential)?;
    let (owner, repo_name) = parse_repo(&repo)?;
    let (remote, check_error) =
        match check_cloud(&owner, &repo_name, &branch, &credential.access_token) {
            Ok(check) => (check.remote, None),
            Err(err) => (None, Some(err)),
        };
    Ok(LoginSetup {
        login,
        repo,
        branch,
        remote,
        check_error,
    })
}

fn repo_api_url(owner: &str, repo: &str) -> String {
    format!("https://api.github.com/repos/{owner}/{repo}")
}

fn contents_url(owner: &str, repo: &str, branch: &str) -> String {
    format!(
        "{}/contents/{}?ref={}",
        repo_api_url(owner, repo),
        SYNC_FILE,
        percent_encode_query(branch)
    )
}

struct RepoInfo {
    default_branch: String,
}

fn verify_private_repo(owner: &str, repo: &str, token: &str) -> Result<RepoInfo, String> {
    let response = curl_request("GET", &repo_api_url(owner, repo), Some(token), None, None)?;
    if response.status != 200 {
        return Err(github_error(response.status, &response.body));
    }
    let value: serde_json::Value = serde_json::from_slice(&response.body)
        .map_err(|err| format!("invalid GitHub repository response: {err}"))?;
    let full_name = value
        .get("full_name")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| format!("{owner}/{repo}"));
    if value.get("private").and_then(serde_json::Value::as_bool) != Some(true) {
        return Err(format!(
            "{full_name} is public. Only private repositories are allowed for cloud sync."
        ));
    }
    let default_branch = value
        .get("default_branch")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("main")
        .to_string();
    Ok(RepoInfo { default_branch })
}

struct RemoteFile {
    snapshot: SyncSnapshot,
    revision: String,
}

impl RemoteFile {
    fn meta(&self) -> RemoteMeta {
        RemoteMeta {
            snapshot_id: self.snapshot.content_id(),
            pushed_at: self.snapshot.pushed_at,
            device: self.snapshot.device.clone(),
            revision: self.revision.clone(),
        }
    }
}

fn is_empty_repo_response(response: &HttpResponse) -> bool {
    if response.status != 409 {
        return false;
    }
    let text = String::from_utf8_lossy(&response.body).to_ascii_lowercase();
    text.contains("empty") || text.contains("no commits")
}

fn fetch_remote_file(
    owner: &str,
    repo: &str,
    branch: &str,
    token: &str,
) -> Result<Option<RemoteFile>, String> {
    let url = contents_url(owner, repo, branch);
    let response = curl_request("GET", &url, Some(token), None, None)?;
    if response.status == 404 || is_empty_repo_response(&response) {
        return Ok(None);
    }
    if response.status != 200 {
        return Err(github_error(response.status, &response.body));
    }
    let value: serde_json::Value = serde_json::from_slice(&response.body)
        .map_err(|err| format!("invalid GitHub contents response: {err}"))?;
    let revision = value
        .get("sha")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .to_string();
    let content = value
        .get("content")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    let bytes = if content.trim().is_empty() {
        // Files larger than 1 MB omit `content` in the contents API; fetch raw.
        let raw = curl_request(
            "GET",
            &url,
            Some(token),
            Some("application/vnd.github.raw+json"),
            None,
        )?;
        if raw.status != 200 {
            return Err(github_error(raw.status, &raw.body));
        }
        raw.body
    } else {
        let compact: String = content.chars().filter(|ch| !ch.is_whitespace()).collect();
        base64::engine::general_purpose::STANDARD
            .decode(compact)
            .map_err(|err| format!("invalid base64 in cloud backup: {err}"))?
    };
    let text = String::from_utf8(bytes)
        .map_err(|err| format!("cloud backup is not valid UTF-8: {err}"))?;
    let snapshot = SyncSnapshot::decode(&text)?;
    Ok(Some(RemoteFile { snapshot, revision }))
}

/// Result of checking the cloud copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloudCheck {
    pub remote: Option<RemoteMeta>,
    /// Full remote snapshot when one exists, used to build the review popup.
    pub snapshot: Option<SyncSnapshot>,
}

/// Result of pulling the cloud copy.
#[derive(Debug, Clone)]
pub struct PulledCloud {
    pub snapshot: SyncSnapshot,
    pub meta: RemoteMeta,
}

/// Check whether the configured private repo contains a cloud snapshot and
/// return its metadata.
///
/// # Errors
///
/// Returns a message for auth/network/validation failures.
pub fn check_cloud(
    owner: &str,
    repo: &str,
    branch: &str,
    token: &str,
) -> Result<CloudCheck, String> {
    validate_branch(branch)?;
    verify_private_repo(owner, repo, token)?;
    let remote = fetch_remote_file(owner, repo, branch, token)?;
    let (meta, snapshot) = match remote {
        Some(file) => (Some(file.meta()), Some(file.snapshot)),
        None => (None, None),
    };
    Ok(CloudCheck {
        remote: meta,
        snapshot,
    })
}

/// Fetch and validate the cloud snapshot for Pull.
///
/// # Errors
///
/// Returns a message for auth/network/validation failures.
pub fn pull_cloud(
    owner: &str,
    repo: &str,
    branch: &str,
    token: &str,
) -> Result<Option<PulledCloud>, String> {
    validate_branch(branch)?;
    verify_private_repo(owner, repo, token)?;
    let remote = fetch_remote_file(owner, repo, branch, token)?;
    Ok(remote.map(|file| PulledCloud {
        meta: file.meta(),
        snapshot: file.snapshot,
    }))
}

fn fetch_remote_sha(
    owner: &str,
    repo: &str,
    branch: &str,
    token: &str,
) -> Result<Option<String>, String> {
    let url = contents_url(owner, repo, branch);
    let response = curl_request("GET", &url, Some(token), None, None)?;
    if response.status == 404 || is_empty_repo_response(&response) {
        return Ok(None);
    }
    if response.status != 200 {
        return Err(github_error(response.status, &response.body));
    }
    let value: serde_json::Value = serde_json::from_slice(&response.body)
        .map_err(|err| format!("invalid GitHub contents response: {err}"))?;
    Ok(value
        .get("sha")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string))
}

/// Overwrite the cloud snapshot. A concurrent remote change returns a conflict
/// error so the caller can review it; explicit force pushes retry once with the
/// new file revision.
///
/// # Errors
///
/// Returns a message for auth/network/validation or concurrent-change failures.
pub fn push_cloud(
    owner: &str,
    repo: &str,
    branch: &str,
    token: &str,
    snapshot: &SyncSnapshot,
    force: bool,
) -> Result<RemoteMeta, String> {
    validate_branch(branch)?;
    let repo_info = verify_private_repo(owner, repo, token)?;
    let encoded = snapshot.encode()?;
    let content_b64 = base64::engine::general_purpose::STANDARD.encode(encoded.as_bytes());
    let mut attempts = 0;
    loop {
        attempts += 1;
        let existing_revision = fetch_remote_sha(owner, repo, branch, token)?;
        let mut body = serde_json::Map::new();
        body.insert(
            "message".to_string(),
            serde_json::Value::String(format!(
                "Sync from aspi-k ({} at {})",
                snapshot.device,
                format_time(snapshot.pushed_at)
            )),
        );
        body.insert(
            "content".to_string(),
            serde_json::Value::String(content_b64.clone()),
        );
        if let Some(sha) = existing_revision.as_deref() {
            body.insert(
                "sha".to_string(),
                serde_json::Value::String(sha.to_string()),
            );
        }
        let omit_branch =
            existing_revision.is_none() && branch.trim() == repo_info.default_branch.trim();
        if !omit_branch {
            body.insert(
                "branch".to_string(),
                serde_json::Value::String(branch.to_string()),
            );
        }
        let payload = serde_json::to_vec(&serde_json::Value::Object(body))
            .map_err(|err| format!("could not serialise GitHub request: {err}"))?;
        let response = curl_request(
            "PUT",
            &format!("{}/contents/{}", repo_api_url(owner, repo), SYNC_FILE),
            Some(token),
            None,
            Some(&payload),
        )?;
        if response.status == 409 {
            if force && attempts == 1 {
                continue;
            }
            return Err(
                "cloud snapshot changed while pushing; review the cloud backup again before pushing"
                    .to_string(),
            );
        }
        if response.status != 200 && response.status != 201 {
            return Err(github_error(response.status, &response.body));
        }
        let response_value = serde_json::from_slice::<serde_json::Value>(&response.body).ok();
        let revision = response_value
            .as_ref()
            .and_then(|value| value.pointer("/content/sha"))
            .or_else(|| {
                response_value
                    .as_ref()
                    .and_then(|value| value.pointer("/commit/sha"))
            })
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_string();
        return Ok(RemoteMeta {
            snapshot_id: snapshot.content_id(),
            pushed_at: snapshot.pushed_at,
            device: snapshot.device.clone(),
            revision,
        });
    }
}

/// Build the confirmation message for Push, including a newer-cloud warning.
#[must_use]
pub fn push_confirm_message(
    state: &SyncState,
    local_changed: bool,
    remote_changed: bool,
) -> String {
    let mut message = String::from(
        "Push to cloud?\n\nThis overwrites the cloud copy with this device's settings, workspaces and per-pane command history.",
    );
    if remote_changed {
        if let Some(remote) = &state.last_checked_remote {
            message.push_str(&format!(
                "\n\nThe cloud copy is newer: pushed from {} at {}. Pushing will overwrite it without pulling first.",
                remote.device,
                format_time(remote.pushed_at)
            ));
        } else {
            message.push_str(
                "\n\nThe cloud copy has changed since this device last synced. Pushing will overwrite it without pulling first.",
            );
        }
    }
    if local_changed {
        message.push_str("\n\nLocal changes since the last sync will be included.");
    }
    message
}

// ---------------------------------------------------------------------------
// Review-based selective sync
// ---------------------------------------------------------------------------

/// One selectable change in a cloud review plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewKind {
    Added,
    Modified,
    Deleted,
}

/// What an accepted review item does when applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewAction {
    FullRestore,
    Config,
    WorkspaceAdd {
        name: String,
    },
    WorkspaceDelete {
        name: String,
    },
    TabAdd {
        workspace: String,
        anchor: String,
    },
    TabDelete {
        workspace: String,
        anchor: String,
    },
    TabTitle {
        workspace: String,
        anchor: String,
    },
    PaneAdd {
        workspace: String,
        tab_anchor: String,
        pane_id: String,
    },
    PaneDelete {
        workspace: String,
        tab_anchor: String,
        pane_id: String,
    },
    PaneModify {
        workspace: String,
        tab_anchor: String,
        pane_id: String,
        set_metadata: bool,
        merge_history: bool,
    },
}

/// A row in the startup/Pull/Push-conflict review popup.
#[derive(Debug, Clone, PartialEq)]
pub struct ReviewItem {
    pub id: String,
    pub depth: usize,
    pub kind: ReviewKind,
    pub conflict: bool,
    pub accepted: bool,
    pub label: String,
    pub detail: String,
    pub action: ReviewAction,
}

/// A computed cloud review plan. Holds the snapshots required to apply the
/// selected items and to update the local base afterwards.
#[derive(Debug, Clone)]
pub struct ReviewPlan {
    pub items: Vec<ReviewItem>,
    pub base: Option<SyncSnapshot>,
    pub local: SyncSnapshot,
    /// Raw local workspace store (with shell env state preserved) so applying
    /// accepted cloud changes never strips local conda/venv metadata.
    pub local_workspaces: Vec<(String, Vec<SessionNode>)>,
    pub remote: SyncSnapshot,
    pub remote_meta: RemoteMeta,
    pub full_restore: bool,
    pub summary: String,
}

impl ReviewPlan {
    /// True when there is at least one selectable change.
    #[must_use]
    pub fn has_changes(&self) -> bool {
        !self.items.is_empty()
    }

    /// Number of items currently ticked.
    #[must_use]
    pub fn accepted_count(&self) -> usize {
        self.items.iter().filter(|item| item.accepted).count()
    }

    /// Checkbox toggle used by the review popup.
    pub fn toggle(&mut self, index: usize) {
        if let Some(item) = self.items.get_mut(index) {
            item.accepted = !item.accepted;
        }
    }
}

/// Result of applying a review selection.
#[derive(Debug, Clone, PartialEq)]
pub struct ReviewApply {
    pub config: String,
    pub workspaces: Vec<(String, Vec<SessionNode>)>,
    pub changed: bool,
    pub accepted: usize,
    pub skipped: usize,
    pub seeds_written: usize,
    pub histories_removed: usize,
}

#[allow(clippy::too_many_arguments)]
fn push_review_item(
    items: &mut Vec<ReviewItem>,
    depth: usize,
    kind: ReviewKind,
    conflict: bool,
    accepted: bool,
    label: String,
    detail: String,
    action: ReviewAction,
) {
    let id = format!("item-{}", items.len());
    items.push(ReviewItem {
        id,
        depth,
        kind,
        conflict,
        accepted,
        label,
        detail,
        action,
    });
}

fn snapshot_history_map(snapshot: &SyncSnapshot) -> BTreeMap<String, Vec<String>> {
    snapshot
        .history
        .iter()
        .map(|entry| (entry.pane_id.clone(), entry.commands.clone()))
        .collect()
}

fn hist_slice<'a>(map: &'a BTreeMap<String, Vec<String>>, pane_id: &str) -> &'a [String] {
    map.get(pane_id).map_or(&[], Vec::as_slice)
}

fn hist_equal(
    a: &BTreeMap<String, Vec<String>>,
    b: &BTreeMap<String, Vec<String>>,
    pane_id: &str,
) -> bool {
    hist_slice(a, pane_id) == hist_slice(b, pane_id)
}

fn node_pane_ids_vec(node: &SessionNode, out: &mut Vec<String>) {
    match node {
        SessionNode::Leaf { pane_id, .. } => {
            if let Some(id) = pane_id
                && session::valid_pane_id(id)
            {
                out.push(id.clone());
            }
        }
        SessionNode::Titled { node, .. } => node_pane_ids_vec(node, out),
        SessionNode::Split { first, second, .. } => {
            node_pane_ids_vec(first, out);
            node_pane_ids_vec(second, out);
        }
    }
}

fn tab_pane_set(node: &SessionNode) -> BTreeSet<String> {
    let mut ids = Vec::new();
    node_pane_ids_vec(node, &mut ids);
    ids.into_iter().collect()
}

fn tab_anchor(node: &SessionNode) -> Option<String> {
    let mut ids = Vec::new();
    node_pane_ids_vec(node, &mut ids);
    ids.into_iter().next()
}

fn shared_tab_anchor(a: &SessionNode, b: &SessionNode) -> Option<String> {
    let b_ids = tab_pane_set(b);
    let mut ids = Vec::new();
    node_pane_ids_vec(a, &mut ids);
    ids.into_iter().find(|id| b_ids.contains(id))
}

fn tab_title(node: &SessionNode) -> Option<&str> {
    match node {
        SessionNode::Titled { title, .. } => Some(title.as_str()),
        _ => None,
    }
}

fn tab_body(node: &SessionNode) -> &SessionNode {
    match node {
        SessionNode::Titled { node, .. } => node,
        other => other,
    }
}

fn tab_label(node: &SessionNode) -> String {
    if let Some(title) = tab_title(node) {
        return format!("Tab \"{title}\"");
    }
    let count = tab_pane_set(node).len();
    format!("Tab ({count} pane{})", if count == 1 { "" } else { "s" })
}

fn collect_tab_panes(node: &SessionNode, out: &mut Vec<(String, SessionNode)>) {
    match node {
        SessionNode::Leaf { pane_id, .. } => {
            if let Some(id) = pane_id
                && session::valid_pane_id(id)
            {
                out.push((id.clone(), node.clone()));
            }
        }
        SessionNode::Titled { node, .. } => collect_tab_panes(node, out),
        SessionNode::Split { first, second, .. } => {
            collect_tab_panes(first, out);
            collect_tab_panes(second, out);
        }
    }
}

fn leaf_meta_equal(a: &SessionNode, b: &SessionNode) -> bool {
    match (a, b) {
        (
            SessionNode::Leaf {
                profile: ap,
                cwd: ac,
                ..
            },
            SessionNode::Leaf {
                profile: bp,
                cwd: bc,
                ..
            },
        ) => ap == bp && ac == bc,
        _ => false,
    }
}

fn match_tabs(left: &[SessionNode], right: &[SessionNode]) -> Vec<Option<usize>> {
    let left_sets: Vec<BTreeSet<String>> = left.iter().map(tab_pane_set).collect();
    let right_sets: Vec<BTreeSet<String>> = right.iter().map(tab_pane_set).collect();
    let mut used = vec![false; right.len()];
    let mut out = vec![None; left.len()];
    for (li, lset) in left_sets.iter().enumerate() {
        let mut best: Option<(usize, bool, usize)> = None;
        for (ri, rset) in right_sets.iter().enumerate() {
            if used[ri] {
                continue;
            }
            let overlap = lset.intersection(rset).count();
            let exact = left[li] == right[ri];
            if overlap == 0 && !exact {
                continue;
            }
            let candidate = (overlap, exact, ri);
            if best.is_none_or(|(bo, be, _)| {
                candidate.0 > bo || (candidate.0 == bo && candidate.1 && !be)
            }) {
                best = Some(candidate);
            }
        }
        if let Some((_, _, ri)) = best {
            used[ri] = true;
            out[li] = Some(ri);
        }
    }
    out
}

fn find_leaf_node<'a>(node: &'a SessionNode, pane_id: &str) -> Option<&'a SessionNode> {
    match node {
        SessionNode::Leaf {
            pane_id: Some(id), ..
        } if id == pane_id => Some(node),
        SessionNode::Leaf { .. } => None,
        SessionNode::Titled { node, .. } => find_leaf_node(node, pane_id),
        SessionNode::Split { first, second, .. } => {
            find_leaf_node(first, pane_id).or_else(|| find_leaf_node(second, pane_id))
        }
    }
}

fn find_leaf_node_mut<'a>(node: &'a mut SessionNode, pane_id: &str) -> Option<&'a mut SessionNode> {
    match node {
        SessionNode::Leaf {
            pane_id: Some(id), ..
        } if id == pane_id => Some(node),
        SessionNode::Leaf { .. } => None,
        SessionNode::Titled { node, .. } => find_leaf_node_mut(node, pane_id),
        SessionNode::Split { first, second, .. } => {
            if find_leaf_node(first, pane_id).is_some() {
                find_leaf_node_mut(first, pane_id)
            } else {
                find_leaf_node_mut(second, pane_id)
            }
        }
    }
}

fn contains_leaf(node: &SessionNode, pane_id: &str) -> bool {
    match node {
        SessionNode::Leaf {
            pane_id: Some(id), ..
        } => id == pane_id,
        SessionNode::Leaf { .. } => false,
        SessionNode::Titled { node, .. } => contains_leaf(node, pane_id),
        SessionNode::Split { first, second, .. } => {
            contains_leaf(first, pane_id) || contains_leaf(second, pane_id)
        }
    }
}

/// For a pane in a remote tab tree, return (split direction, new pane is the
/// second child, sibling anchor pane id) of its parent split.
fn find_insert_info(node: &SessionNode, pane_id: &str) -> Option<(Direction, bool, String)> {
    match node {
        SessionNode::Titled { node, .. } => find_insert_info(node, pane_id),
        SessionNode::Split {
            direction,
            first,
            second,
            ..
        } => {
            let in_first = contains_leaf(first, pane_id);
            let in_second = contains_leaf(second, pane_id);
            if in_first
                && !in_second
                && let Some(anchor) = tab_anchor(second)
            {
                return Some((*direction, false, anchor));
            } else if in_second
                && !in_first
                && let Some(anchor) = tab_anchor(first)
            {
                return Some((*direction, true, anchor));
            }
            find_insert_info(first, pane_id).or_else(|| find_insert_info(second, pane_id))
        }
        SessionNode::Leaf { .. } => None,
    }
}

fn split_pane_leaf(
    node: &mut SessionNode,
    target: &str,
    new_leaf: SessionNode,
    direction: Direction,
    new_first: bool,
    ratio: f32,
) -> bool {
    match node {
        SessionNode::Leaf {
            pane_id: Some(id), ..
        } if id == target => {
            let old = node.clone();
            let (first, second) = if new_first {
                (Box::new(new_leaf), Box::new(old))
            } else {
                (Box::new(old), Box::new(new_leaf))
            };
            *node = SessionNode::Split {
                direction,
                ratio,
                first,
                second,
            };
            true
        }
        SessionNode::Titled { node, .. } => {
            split_pane_leaf(node, target, new_leaf, direction, new_first, ratio)
        }
        SessionNode::Split { first, second, .. } => {
            if split_pane_leaf(first, target, new_leaf.clone(), direction, new_first, ratio) {
                true
            } else {
                split_pane_leaf(second, target, new_leaf, direction, new_first, ratio)
            }
        }
        SessionNode::Leaf { .. } => false,
    }
}

fn remove_leaf_node(node: SessionNode, target: &str) -> (Option<SessionNode>, bool) {
    match node {
        SessionNode::Leaf {
            pane_id: Some(ref id),
            ..
        } if id == target => (None, true),
        SessionNode::Leaf { .. } => (Some(node), false),
        SessionNode::Titled { title, node: inner } => {
            let (inner, found) = remove_leaf_node(*inner, target);
            match (inner, found) {
                (Some(inner), true) => (
                    Some(SessionNode::Titled {
                        title,
                        node: Box::new(inner),
                    }),
                    true,
                ),
                (None, true) => (None, true),
                (Some(inner), false) => (
                    Some(SessionNode::Titled {
                        title,
                        node: Box::new(inner),
                    }),
                    false,
                ),
                (None, false) => (None, false),
            }
        }
        SessionNode::Split {
            direction,
            ratio,
            first,
            second,
        } => {
            let (first_new, found_first) = remove_leaf_node(*first, target);
            if found_first {
                return match first_new {
                    Some(first) => (
                        Some(SessionNode::Split {
                            direction,
                            ratio,
                            first: Box::new(first),
                            second,
                        }),
                        true,
                    ),
                    None => (Some(*second), true),
                };
            }
            let Some(first) = first_new else {
                return (None, false);
            };
            let (second_new, found_second) = remove_leaf_node(*second, target);
            if found_second {
                return match second_new {
                    Some(second) => (
                        Some(SessionNode::Split {
                            direction,
                            ratio,
                            first: Box::new(first),
                            second: Box::new(second),
                        }),
                        true,
                    ),
                    None => (Some(first), true),
                };
            }
            let Some(second) = second_new else {
                return (None, false);
            };
            (
                Some(SessionNode::Split {
                    direction,
                    ratio,
                    first: Box::new(first),
                    second: Box::new(second),
                }),
                false,
            )
        }
    }
}

fn set_tab_title(node: SessionNode, title: String) -> SessionNode {
    match node {
        SessionNode::Titled { node, .. } => SessionNode::Titled { title, node },
        other => SessionNode::Titled {
            title,
            node: Box::new(other),
        },
    }
}

fn strip_tab_title(node: SessionNode) -> SessionNode {
    match node {
        SessionNode::Titled { node, .. } => *node,
        other => other,
    }
}

fn ws_by_name<'a>(
    ws: &'a [(String, Vec<SessionNode>)],
    name: &str,
) -> Option<&'a Vec<SessionNode>> {
    ws.iter()
        .find(|(existing, _)| existing == name)
        .map(|(_, tabs)| tabs)
}

fn sanitize_workspaces(ws: &mut [(String, Vec<SessionNode>)]) {
    for (_, tabs) in ws {
        sanitize_nodes(tabs);
    }
}

/// Longest suffix of `a` that equals a prefix of `b`.
fn suffix_prefix_overlap(a: &[String], b: &[String]) -> usize {
    if a.is_empty() || b.is_empty() {
        return 0;
    }
    let mut pi = vec![0usize; b.len()];
    for i in 1..b.len() {
        let mut j = pi[i - 1];
        while j > 0 && b[i] != b[j] {
            j = pi[j - 1];
        }
        if b[i] == b[j] {
            j += 1;
        }
        pi[i] = j;
    }
    let mut j = 0usize;
    for (index, command) in a.iter().enumerate() {
        while j > 0 && *command != b[j] {
            j = pi[j - 1];
        }
        if *command == b[j] {
            j += 1;
        }
        if j == b.len() {
            if index + 1 == a.len() {
                break;
            }
            j = pi[j - 1];
        }
    }
    j
}

/// Merge per-pane shell histories from two devices. Histories are append-only
/// in normal use; the base snapshot anchors which commands are new on the cloud
/// side even when both devices have trimmed old entries at the 5000-command cap.
/// Divergent commands from the cloud are appended after local commands with a
/// junction overlap check so repeated commands are not duplicated; ordering
/// across devices without timestamps is inherently best-effort.
fn merge_command_lists(base: &[String], local: &[String], remote: &[String]) -> Vec<String> {
    if remote.is_empty() {
        return truncate_commands(local.to_vec());
    }
    if local.is_empty() || local == remote {
        return truncate_commands(remote.to_vec());
    }
    if remote.starts_with(local) {
        return truncate_commands(remote.to_vec());
    }
    if local.starts_with(remote) {
        return truncate_commands(local.to_vec());
    }
    let mut cloud_suffix: &[String] = if !base.is_empty() {
        let overlap = suffix_prefix_overlap(base, remote);
        if overlap > 0 {
            &remote[overlap..]
        } else {
            remote
        }
    } else {
        remote
    };
    if cloud_suffix.len() == remote.len() && !base.is_empty() {
        // No base suffix/prefix overlap (history was edited or rotated):
        // fall back to the common prefix of local and remote.
        let mut prefix = 0;
        while prefix < local.len() && prefix < remote.len() && local[prefix] == remote[prefix] {
            prefix += 1;
        }
        cloud_suffix = &remote[prefix..];
    }
    if cloud_suffix.is_empty() {
        return truncate_commands(local.to_vec());
    }
    if local.ends_with(cloud_suffix) {
        return truncate_commands(local.to_vec());
    }
    let junction = suffix_prefix_overlap(local, cloud_suffix);
    let cloud_suffix = &cloud_suffix[junction..];
    if cloud_suffix.is_empty() {
        return truncate_commands(local.to_vec());
    }
    let mut out = local.to_vec();
    out.extend_from_slice(cloud_suffix);
    truncate_commands(out)
}

fn set_workspace(
    workspaces: &mut Vec<(String, Vec<SessionNode>)>,
    name: &str,
    tabs: Vec<SessionNode>,
) {
    if let Some(pos) = workspaces.iter().position(|(n, _)| n == name) {
        workspaces[pos].1 = tabs;
    } else {
        workspaces.push((name.to_string(), tabs));
    }
}

#[allow(clippy::too_many_arguments)]
fn diff_tab_changes(
    workspace: &str,
    depth: usize,
    base_tab: &SessionNode,
    local_tab: &SessionNode,
    remote_tab: &SessionNode,
    anchor: &str,
    base_hist: &BTreeMap<String, Vec<String>>,
    local_hist: &BTreeMap<String, Vec<String>>,
    remote_hist: &BTreeMap<String, Vec<String>>,
    items: &mut Vec<ReviewItem>,
) {
    let b_title = tab_title(base_tab).unwrap_or("");
    let l_title = tab_title(local_tab).unwrap_or("");
    let r_title = tab_title(remote_tab).unwrap_or("");
    if r_title != b_title {
        let conflict = l_title != b_title && l_title != r_title;
        let detail = if r_title.is_empty() {
            "Tab title reset in cloud".to_string()
        } else {
            format!("Renamed in cloud to \"{r_title}\"")
        };
        push_review_item(
            items,
            depth,
            ReviewKind::Modified,
            conflict,
            !conflict,
            "Tab title".to_string(),
            detail,
            ReviewAction::TabTitle {
                workspace: workspace.to_string(),
                anchor: anchor.to_string(),
            },
        );
    }

    let mut b_vec = Vec::new();
    let mut l_vec = Vec::new();
    let mut r_vec = Vec::new();
    collect_tab_panes(tab_body(base_tab), &mut b_vec);
    collect_tab_panes(tab_body(local_tab), &mut l_vec);
    collect_tab_panes(tab_body(remote_tab), &mut r_vec);
    let b_map: BTreeMap<String, SessionNode> = b_vec.into_iter().collect();
    let l_map: BTreeMap<String, SessionNode> = l_vec.into_iter().collect();
    let r_map: BTreeMap<String, SessionNode> = r_vec.into_iter().collect();

    // Additions and modifications first so a pane added to a tab is inserted
    // before any accepted pane deletion collapses the surrounding split.
    for (pane_id, r_node) in &r_map {
        match (b_map.get(pane_id), l_map.get(pane_id)) {
            (None, None) => {
                let desc = describe_pane(r_node);
                push_review_item(
                    items,
                    depth + 1,
                    ReviewKind::Added,
                    false,
                    true,
                    format!("Pane {pane_id}"),
                    format!("New pane in cloud{desc} · splits an existing pane"),
                    ReviewAction::PaneAdd {
                        workspace: workspace.to_string(),
                        tab_anchor: anchor.to_string(),
                        pane_id: pane_id.clone(),
                    },
                );
            }
            (Some(b_node), Some(l_node)) => {
                let r_meta_changed = !leaf_meta_equal(b_node, r_node);
                let l_meta_changed = !leaf_meta_equal(b_node, l_node);
                let set_metadata = r_meta_changed && !leaf_meta_equal(l_node, r_node);
                let conflict_meta =
                    set_metadata && l_meta_changed && !leaf_meta_equal(l_node, r_node);
                let r_hist_changed = !hist_equal(remote_hist, base_hist, pane_id);
                if set_metadata || r_hist_changed {
                    let mut parts = Vec::new();
                    if set_metadata {
                        parts.push("profile/cwd changed in cloud".to_string());
                    }
                    if r_hist_changed {
                        let remote_count = hist_slice(remote_hist, pane_id).len();
                        let local_count = hist_slice(local_hist, pane_id).len();
                        parts.push(format!(
                            "command history updated in cloud ({remote_count} commands; {local_count} kept locally, merged)"
                        ));
                    }
                    let desc = describe_pane(r_node);
                    push_review_item(
                        items,
                        depth + 1,
                        ReviewKind::Modified,
                        conflict_meta,
                        !conflict_meta,
                        format!("Pane {pane_id}"),
                        format!("{}{desc}", parts.join(" · ")),
                        ReviewAction::PaneModify {
                            workspace: workspace.to_string(),
                            tab_anchor: anchor.to_string(),
                            pane_id: pane_id.clone(),
                            set_metadata,
                            merge_history: r_hist_changed,
                        },
                    );
                }
            }
            (Some(b_node), None) => {
                let r_meta_changed = !leaf_meta_equal(b_node, r_node);
                let r_hist_changed = !hist_equal(remote_hist, base_hist, pane_id);
                if r_meta_changed || r_hist_changed {
                    let desc = describe_pane(r_node);
                    push_review_item(
                        items,
                        depth + 1,
                        ReviewKind::Modified,
                        true,
                        false,
                        format!("Pane {pane_id}"),
                        format!("Changed in cloud but deleted locally{desc} · accept to restore"),
                        ReviewAction::PaneAdd {
                            workspace: workspace.to_string(),
                            tab_anchor: anchor.to_string(),
                            pane_id: pane_id.clone(),
                        },
                    );
                }
            }
            (None, Some(l_node)) => {
                let meta_changed = !leaf_meta_equal(l_node, r_node);
                let hist_changed = !hist_equal(local_hist, remote_hist, pane_id);
                if meta_changed || hist_changed {
                    let desc = describe_pane(r_node);
                    push_review_item(
                        items,
                        depth + 1,
                        ReviewKind::Modified,
                        true,
                        true,
                        format!("Pane {pane_id}"),
                        format!("New on both devices{desc} · cloud values merged"),
                        ReviewAction::PaneModify {
                            workspace: workspace.to_string(),
                            tab_anchor: anchor.to_string(),
                            pane_id: pane_id.clone(),
                            set_metadata: meta_changed,
                            merge_history: hist_changed,
                        },
                    );
                }
            }
        }
    }

    // Deletions: base pane gone from cloud while still present locally.
    for (pane_id, b_node) in &b_map {
        if r_map.contains_key(pane_id) {
            continue;
        }
        let Some(l_node) = l_map.get(pane_id) else {
            continue;
        };
        let local_changed =
            !leaf_meta_equal(b_node, l_node) || !hist_equal(local_hist, base_hist, pane_id);
        push_review_item(
            items,
            depth + 1,
            ReviewKind::Deleted,
            local_changed,
            false,
            format!("Pane {pane_id}"),
            format!(
                "Deleted in cloud · untick/keep off to review before deletion{}",
                if local_changed {
                    " · has local changes"
                } else {
                    ""
                }
            ),
            ReviewAction::PaneDelete {
                workspace: workspace.to_string(),
                tab_anchor: anchor.to_string(),
                pane_id: pane_id.clone(),
            },
        );
    }
}

fn describe_pane(node: &SessionNode) -> String {
    match node {
        SessionNode::Leaf { profile, cwd, .. } => {
            let mut parts = Vec::new();
            if let Some(profile) = profile {
                parts.push(format!("profile {profile}"));
            }
            if let Some(cwd) = cwd {
                parts.push(format!("cwd {cwd}"));
            }
            if parts.is_empty() {
                String::new()
            } else {
                format!(" · {}", parts.join(", "))
            }
        }
        _ => String::new(),
    }
}

#[allow(clippy::too_many_arguments)]
fn diff_workspace_tabs(
    workspace: &str,
    base_tabs: &[SessionNode],
    local_tabs: &[SessionNode],
    remote_tabs: &[SessionNode],
    base_hist: &BTreeMap<String, Vec<String>>,
    local_hist: &BTreeMap<String, Vec<String>>,
    remote_hist: &BTreeMap<String, Vec<String>>,
    items: &mut Vec<ReviewItem>,
) {
    let base_to_local = match_tabs(base_tabs, local_tabs);
    let base_to_remote = match_tabs(base_tabs, remote_tabs);
    let mut remote_matched = vec![false; remote_tabs.len()];

    for (bi, base_tab) in base_tabs.iter().enumerate() {
        let li = base_to_local.get(bi).copied().flatten();
        let ri = base_to_remote.get(bi).copied().flatten();
        if let Some(ri) = ri {
            remote_matched[ri] = true;
        }
        let local_changed = match li {
            Some(li) => base_tab != &local_tabs[li],
            None => true,
        };
        let remote_changed = match ri {
            Some(ri) => base_tab != &remote_tabs[ri],
            None => true,
        };
        match (li, ri) {
            (Some(li), Some(ri)) => {
                let anchor = shared_tab_anchor(&local_tabs[li], &remote_tabs[ri])
                    .or_else(|| tab_anchor(&local_tabs[li]))
                    .or_else(|| tab_anchor(base_tab))
                    .unwrap_or_else(|| format!("tab-{bi}"));
                diff_tab_changes(
                    workspace,
                    1,
                    base_tab,
                    &local_tabs[li],
                    &remote_tabs[ri],
                    &anchor,
                    base_hist,
                    local_hist,
                    remote_hist,
                    items,
                );
            }
            (None, Some(ri)) => {
                if !remote_changed {
                    continue;
                }
                let anchor = tab_anchor(&remote_tabs[ri]).unwrap_or_else(|| format!("tab-r{ri}"));
                push_review_item(
                    items,
                    1,
                    ReviewKind::Modified,
                    true,
                    false,
                    tab_label(&remote_tabs[ri]),
                    "Changed in cloud but deleted locally · accept to restore".to_string(),
                    ReviewAction::TabAdd {
                        workspace: workspace.to_string(),
                        anchor,
                    },
                );
            }
            (Some(li), None) => {
                let anchor = tab_anchor(&local_tabs[li])
                    .or_else(|| tab_anchor(base_tab))
                    .unwrap_or_else(|| format!("tab-l{li}"));
                push_review_item(
                    items,
                    1,
                    ReviewKind::Deleted,
                    local_changed,
                    false,
                    tab_label(base_tab),
                    format!("Deleted in cloud · has local changes: {local_changed}"),
                    ReviewAction::TabDelete {
                        workspace: workspace.to_string(),
                        anchor,
                    },
                );
            }
            (None, None) => {}
        }
    }

    // Remote tabs not present in the base are cloud additions.
    for (ri, remote_tab) in remote_tabs.iter().enumerate() {
        if remote_matched[ri] {
            continue;
        }
        if local_tabs.iter().any(|local| local == remote_tab) {
            continue;
        }
        let anchor = tab_anchor(remote_tab).unwrap_or_else(|| format!("tab-r{ri}"));
        let panes = tab_pane_set(remote_tab).len();
        push_review_item(
            items,
            1,
            ReviewKind::Added,
            false,
            true,
            tab_label(remote_tab),
            format!(
                "New tab in cloud · {panes} pane{}",
                if panes == 1 { "" } else { "s" }
            ),
            ReviewAction::TabAdd {
                workspace: workspace.to_string(),
                anchor,
            },
        );
    }
}

/// Build a review plan comparing the local device, the last reviewed/synced
/// base snapshot, and a remote cloud snapshot.
///
/// # Errors
///
/// Returns a message when the local snapshot cannot be built.
pub fn build_review_plan(
    config_toml: &str,
    raw_workspaces: &[(String, Vec<SessionNode>)],
    history_dir: &Path,
    state: &SyncState,
    remote: &SyncSnapshot,
    remote_meta: RemoteMeta,
) -> Result<ReviewPlan, String> {
    let local = build_local_snapshot(config_toml, raw_workspaces, history_dir, 0, "");
    let local_id = local.content_id();
    let base = load_base().or_else(|| {
        if state.last_synced_local_id.as_deref() == Some(local_id.as_str()) {
            Some(local.clone())
        } else {
            None
        }
    });
    build_review_plan_inner(raw_workspaces, local, base, remote, remote_meta)
}

fn build_review_plan_inner(
    raw_workspaces: &[(String, Vec<SessionNode>)],
    local: SyncSnapshot,
    base: Option<SyncSnapshot>,
    remote: &SyncSnapshot,
    remote_meta: RemoteMeta,
) -> Result<ReviewPlan, String> {
    remote.validate()?;
    let mut items = Vec::new();
    let remote_ws = pull_workspaces(remote);
    let remote_count = remote_ws.len();

    let Some(base_snapshot) = base.clone() else {
        push_review_item(
            &mut items,
            0,
            ReviewKind::Added,
            false,
            true,
            "Full cloud backup".to_string(),
            format!(
                "Pushed from {} at {} · {remote_count} workspace(s), settings and history complete when applied",
                remote.device,
                format_time(remote.pushed_at)
            ),
            ReviewAction::FullRestore,
        );
        return Ok(ReviewPlan {
            items,
            base: None,
            local,
            local_workspaces: raw_workspaces.to_vec(),
            remote: remote.clone(),
            remote_meta,
            full_restore: true,
            summary: "Full cloud backup".to_string(),
        });
    };

    if base_snapshot.content_id() == remote.content_id() {
        return Ok(ReviewPlan {
            items,
            base: Some(base_snapshot),
            local,
            local_workspaces: raw_workspaces.to_vec(),
            remote: remote.clone(),
            remote_meta,
            full_restore: false,
            summary: "Up to date with cloud".to_string(),
        });
    }

    let base_ws = pull_workspaces(&base_snapshot);
    let mut local_ws_norm = raw_workspaces.to_vec();
    session::strip_workspaces_shell_env(&mut local_ws_norm);
    sanitize_workspaces(&mut local_ws_norm);
    let base_hist = snapshot_history_map(&base_snapshot);
    let local_hist = snapshot_history_map(&local);
    let remote_hist = snapshot_history_map(remote);

    if remote.config != base_snapshot.config {
        let local_changed = local.config != base_snapshot.config;
        let conflict = local_changed && local.config != remote.config;
        let detail = if conflict {
            "Changed in cloud and locally · accept to use cloud settings, reject to keep local"
        } else {
            "Settings, profiles and keymaps changed in cloud"
        };
        push_review_item(
            &mut items,
            0,
            ReviewKind::Modified,
            conflict,
            !conflict,
            "Settings & profiles".to_string(),
            detail.to_string(),
            ReviewAction::Config,
        );
    }

    let mut names: Vec<String> = Vec::new();
    for (name, _) in &base_ws {
        if !names.contains(name) {
            names.push(name.clone());
        }
    }
    for (name, _) in &remote_ws {
        if !names.contains(name) {
            names.push(name.clone());
        }
    }
    for (name, _) in &local_ws_norm {
        if !names.contains(name) {
            names.push(name.clone());
        }
    }

    for name in names {
        let b = ws_by_name(&base_ws, &name);
        let l = ws_by_name(&local_ws_norm, &name);
        let r = ws_by_name(&remote_ws, &name);
        match (b, l, r) {
            (Some(b), Some(l), Some(r)) => {
                diff_workspace_tabs(
                    &name,
                    b,
                    l,
                    r,
                    &base_hist,
                    &local_hist,
                    &remote_hist,
                    &mut items,
                );
            }
            (Some(b), Some(l), None) => {
                let local_changed = b != l;
                push_review_item(
                    &mut items,
                    0,
                    ReviewKind::Deleted,
                    local_changed,
                    false,
                    format!("Workspace \"{name}\""),
                    format!(
                        "Deleted in cloud · untick/keep off to review before deletion{}",
                        if local_changed {
                            " · modified locally"
                        } else {
                            ""
                        }
                    ),
                    ReviewAction::WorkspaceDelete { name: name.clone() },
                );
            }
            (Some(b), None, Some(r)) => {
                if b == r {
                    continue;
                }
                push_review_item(
                    &mut items,
                    0,
                    ReviewKind::Modified,
                    true,
                    false,
                    format!("Workspace \"{name}\""),
                    "Changed in cloud but deleted locally · accept to restore cloud version"
                        .to_string(),
                    ReviewAction::WorkspaceAdd { name: name.clone() },
                );
            }
            (Some(_), None, None) => {}
            (None, Some(l), Some(r)) => {
                if l == r {
                    continue;
                }
                push_review_item(
                    &mut items,
                    0,
                    ReviewKind::Added,
                    true,
                    false,
                    format!("Workspace \"{name}\""),
                    "Same workspace exists locally with different content · accept to replace with cloud"
                        .to_string(),
                    ReviewAction::WorkspaceAdd { name: name.clone() },
                );
            }
            (None, Some(_), None) => {}
            (None, None, Some(r)) => {
                let tabs = r.len();
                let panes = session::referenced_pane_ids(&[(name.clone(), r.clone())]).len();
                push_review_item(
                    &mut items,
                    0,
                    ReviewKind::Added,
                    false,
                    true,
                    format!("Workspace \"{name}\""),
                    format!("New workspace in cloud · {tabs} tab(s), {panes} pane(s)"),
                    ReviewAction::WorkspaceAdd { name: name.clone() },
                );
            }
            (None, None, None) => {}
        }
    }

    let added = items.iter().filter(|i| i.kind == ReviewKind::Added).count();
    let modified = items
        .iter()
        .filter(|i| i.kind == ReviewKind::Modified)
        .count();
    let deleted = items
        .iter()
        .filter(|i| i.kind == ReviewKind::Deleted)
        .count();
    let summary = format!(
        "Cloud backup from {} at {} · {added} added, {modified} modified, {deleted} deleted",
        remote.device,
        format_time(remote.pushed_at)
    );
    Ok(ReviewPlan {
        items,
        base: Some(base_snapshot),
        local,
        local_workspaces: raw_workspaces.to_vec(),
        remote: remote.clone(),
        remote_meta,
        full_restore: false,
        summary,
    })
}

fn collect_shell_envs(ws: &[(String, Vec<SessionNode>)]) -> BTreeMap<String, String> {
    fn walk(node: &SessionNode, out: &mut BTreeMap<String, String>) {
        match node {
            SessionNode::Leaf {
                pane_id: Some(id),
                shell_env: Some(env),
                ..
            } if session::valid_pane_id(id) && !env.trim().is_empty() => {
                out.insert(id.clone(), env.clone());
            }
            SessionNode::Leaf { .. } => {}
            SessionNode::Titled { node, .. } => walk(node, out),
            SessionNode::Split { first, second, .. } => {
                walk(first, out);
                walk(second, out);
            }
        }
    }
    let mut out = BTreeMap::new();
    for (_, tabs) in ws {
        for tab in tabs {
            walk(tab, &mut out);
        }
    }
    out
}

fn apply_shell_envs(tabs: &mut [SessionNode], envs: &BTreeMap<String, String>) {
    fn walk(node: &mut SessionNode, envs: &BTreeMap<String, String>) {
        match node {
            SessionNode::Leaf {
                pane_id: Some(id),
                shell_env,
                ..
            } => {
                if shell_env.is_none()
                    && let Some(env) = envs.get(id)
                {
                    *shell_env = Some(env.clone());
                }
            }
            SessionNode::Leaf { .. } => {}
            SessionNode::Titled { node, .. } => walk(node, envs),
            SessionNode::Split { first, second, .. } => {
                walk(first, envs);
                walk(second, envs);
            }
        }
    }
    for tab in tabs {
        walk(tab, envs);
    }
}

fn history_shell_from_name(name: &str) -> Option<HistoryShell> {
    match name {
        "bash" => Some(HistoryShell::Bash),
        "zsh" => Some(HistoryShell::Zsh),
        "pwsh" => Some(HistoryShell::PowerShell),
        "fish" => Some(HistoryShell::Fish),
        _ => None,
    }
}

fn existing_history_shell(history_dir: &Path, pane_id: &str) -> Option<HistoryShell> {
    let prefix = format!("{pane_id}.");
    let entries = std::fs::read_dir(history_dir).ok()?;
    let mut best: Option<(SystemTime, HistoryShell)> = None;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some(ext) = name.strip_prefix(&prefix) else {
            continue;
        };
        let Some(shell) = shell_for_extension(ext) else {
            continue;
        };
        let modified = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .unwrap_or(UNIX_EPOCH);
        if best.is_none_or(|(best_time, _)| modified > best_time) {
            best = Some((modified, shell));
        }
    }
    best.map(|(_, shell)| shell)
}

fn materialize_live_history(
    history_dir: &Path,
    pane_id: &str,
    commands: &[String],
    plan: &ReviewPlan,
) -> Result<bool, String> {
    let shell = existing_history_shell(history_dir, pane_id)
        .or_else(|| {
            plan.local
                .history
                .iter()
                .find(|entry| entry.pane_id == pane_id)
                .and_then(|entry| history_shell_from_name(&entry.shell))
        })
        .or_else(|| {
            plan.remote
                .history
                .iter()
                .find(|entry| entry.pane_id == pane_id)
                .and_then(|entry| history_shell_from_name(&entry.shell))
        });
    match shell {
        Some(HistoryShell::Fish) => {
            let Some(path) = fish_history_path(pane_id) else {
                return Ok(false);
            };
            write_private_file(&path, format_fish_history(commands).as_bytes())?;
            session::remove_synced_history_in(history_dir, pane_id);
            Ok(true)
        }
        Some(shell) => {
            let extension = match shell {
                HistoryShell::Bash => "bash_history",
                HistoryShell::Zsh => "zsh_history",
                HistoryShell::PowerShell => "ps_history",
                HistoryShell::Fish => "fish_history",
            };
            let path = history_dir.join(format!("{pane_id}.{extension}"));
            write_private_file(&path, &session::format_plain_history(extension, commands))?;
            session::remove_synced_history_in(history_dir, pane_id);
            Ok(true)
        }
        None => {
            let extension = "bash_history";
            let path = history_dir.join(format!("{pane_id}.{extension}"));
            write_private_file(&path, &session::format_plain_history(extension, commands))?;
            session::remove_synced_history_in(history_dir, pane_id);
            Ok(true)
        }
    }
}

/// Apply the ticked items in a review plan. Writes per-pane history seeds for
/// accepted cloud panes/histories and removes history only for panes that are
/// accepted as deleted and are no longer referenced by any workspace.
///
/// # Errors
///
/// Returns a message when validation or a history write fails.
#[cfg(test)]
pub fn apply_review_plan(plan: &ReviewPlan, history_dir: &Path) -> Result<ReviewApply, String> {
    apply_review_plan_with_live(plan, history_dir, &BTreeSet::new())
}

/// Apply a review plan while materializing merged history directly into the
/// shell history files of panes that are currently open, so live shells keep
/// appending to a file that already contains the merged commands.
///
/// # Errors
///
/// Returns a message when validation or a history write fails.
pub fn apply_review_plan_with_live(
    plan: &ReviewPlan,
    history_dir: &Path,
    live_panes: &BTreeSet<String>,
) -> Result<ReviewApply, String> {
    let _ = aspi_k_config::decode(&plan.remote.config)?;
    if plan.full_restore {
        let accepted = plan
            .items
            .iter()
            .any(|item| matches!(item.action, ReviewAction::FullRestore) && item.accepted);
        if !accepted {
            return Ok(ReviewApply {
                config: plan.local.config.clone(),
                workspaces: plan.local_workspaces.clone(),
                changed: false,
                accepted: 0,
                skipped: 0,
                seeds_written: 0,
                histories_removed: 0,
            });
        }
        let mut new_workspaces = pull_workspaces(&plan.remote);
        let local_envs = collect_shell_envs(&plan.local_workspaces);
        for (_, tabs) in &mut new_workspaces {
            apply_shell_envs(tabs, &local_envs);
        }
        let old_workspaces = plan.local_workspaces.clone();
        stage_pulled_history_in(history_dir, &new_workspaces, &plan.remote.history)?;
        let new_pane_ids = session::referenced_pane_ids(&new_workspaces);
        let staged = plan
            .remote
            .history
            .iter()
            .filter(|entry| {
                new_pane_ids.contains(&entry.pane_id)
                    && session::valid_pane_id(&entry.pane_id)
                    && !truncate_commands(entry.commands.clone()).is_empty()
            })
            .count();
        cleanup_replaced_history_in(
            history_dir,
            &old_workspaces,
            &new_workspaces,
            &plan.remote.history,
        );
        return Ok(ReviewApply {
            config: plan.remote.config.clone(),
            workspaces: new_workspaces,
            changed: true,
            accepted: 1,
            skipped: 0,
            seeds_written: staged,
            histories_removed: 0,
        });
    }

    let mut config = plan.local.config.clone();
    let mut workspaces = plan.local_workspaces.clone();
    let remote_ws = pull_workspaces(&plan.remote);
    let base_hist = plan
        .base
        .as_ref()
        .map(snapshot_history_map)
        .unwrap_or_default();
    let local_hist = snapshot_history_map(&plan.local);
    let remote_hist = snapshot_history_map(&plan.remote);
    let mut seeds: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut accepted = 0usize;
    let mut skipped = 0usize;
    let local_envs = collect_shell_envs(&plan.local_workspaces);

    for item in &plan.items {
        if !item.accepted {
            continue;
        }
        match &item.action {
            ReviewAction::FullRestore => {}
            ReviewAction::Config => {
                config = plan.remote.config.clone();
                accepted += 1;
            }
            ReviewAction::WorkspaceAdd { name } => {
                let Some(mut tabs) = ws_by_name(&remote_ws, name).cloned() else {
                    skipped += 1;
                    continue;
                };
                for tab in &mut tabs {
                    apply_shell_envs(std::slice::from_mut(tab), &local_envs);
                }
                set_workspace(&mut workspaces, name, tabs.clone());
                let mut ids = Vec::new();
                for tab in &tabs {
                    node_pane_ids_vec(tab, &mut ids);
                }
                for id in ids {
                    if let Some(cmd) = remote_hist.get(&id) {
                        seeds.insert(
                            id.clone(),
                            merge_command_lists(&[], hist_slice(&local_hist, &id), cmd),
                        );
                    }
                }
                accepted += 1;
            }
            ReviewAction::WorkspaceDelete { name } => {
                let before = workspaces.len();
                workspaces.retain(|(n, _)| n != name);
                if workspaces.len() != before {
                    accepted += 1;
                }
            }
            ReviewAction::TabAdd { workspace, anchor } => {
                let Some(rd_tab) = ws_by_name(&remote_ws, workspace)
                    .and_then(|tabs| tabs.iter().find(|t| tab_pane_set(t).contains(anchor)))
                    .cloned()
                else {
                    skipped += 1;
                    continue;
                };
                let pos = if let Some(pos) = workspaces.iter().position(|(n, _)| n == workspace) {
                    pos
                } else {
                    workspaces.push((workspace.clone(), Vec::new()));
                    workspaces.len() - 1
                };
                let tabs = &mut workspaces[pos].1;
                if !tabs.iter().any(|t| tab_pane_set(t).contains(anchor)) {
                    tabs.push(rd_tab.clone());
                }
                let mut ids = Vec::new();
                node_pane_ids_vec(&rd_tab, &mut ids);
                for id in ids {
                    if let Some(cmd) = remote_hist.get(&id) {
                        seeds.insert(
                            id.clone(),
                            merge_command_lists(&[], hist_slice(&local_hist, &id), cmd),
                        );
                    }
                }
                accepted += 1;
            }
            ReviewAction::TabDelete { workspace, anchor } => {
                if let Some(pos) = workspaces.iter().position(|(n, _)| n == workspace) {
                    let before = workspaces[pos].1.len();
                    workspaces[pos]
                        .1
                        .retain(|tab| !tab_pane_set(tab).contains(anchor));
                    if workspaces[pos].1.len() != before {
                        accepted += 1;
                    }
                }
            }
            ReviewAction::TabTitle { workspace, anchor } => {
                let remote_title = ws_by_name(&remote_ws, workspace)
                    .and_then(|tabs| tabs.iter().find(|t| tab_pane_set(t).contains(anchor)))
                    .and_then(|tab| tab_title(tab).map(str::to_string));
                if let Some(pos) = workspaces.iter().position(|(n, _)| n == workspace)
                    && let Some(tab) = workspaces[pos]
                        .1
                        .iter_mut()
                        .find(|t| tab_pane_set(t).contains(anchor))
                {
                    *tab = match remote_title {
                        Some(title) => set_tab_title(tab.clone(), title),
                        None => strip_tab_title(tab.clone()),
                    };
                    accepted += 1;
                } else {
                    skipped += 1;
                }
            }
            ReviewAction::PaneAdd {
                workspace,
                tab_anchor: tab_anchor_id,
                pane_id,
            } => {
                let Some(remote_tab) = ws_by_name(&remote_ws, workspace)
                    .and_then(|tabs| tabs.iter().find(|t| tab_pane_set(t).contains(pane_id)))
                    .cloned()
                else {
                    skipped += 1;
                    continue;
                };
                let Some(local_pos) = workspaces.iter().position(|(n, _)| n == workspace) else {
                    skipped += 1;
                    continue;
                };
                let local_tabs = &mut workspaces[local_pos].1;
                let Some(leaf) = find_leaf_node(&remote_tab, pane_id).cloned() else {
                    skipped += 1;
                    continue;
                };
                let tab_idx = local_tabs
                    .iter()
                    .position(|t| tab_pane_set(t).contains(tab_anchor_id))
                    .or_else(|| {
                        local_tabs
                            .iter()
                            .position(|t| tab_pane_set(t).contains(pane_id))
                    });
                let Some(tab_idx) = tab_idx else {
                    skipped += 1;
                    continue;
                };
                if tab_pane_set(&local_tabs[tab_idx]).contains(pane_id) {
                    accepted += 1;
                    continue;
                }
                let mut split_done = false;
                if let Some((direction, new_is_second, sibling)) =
                    find_insert_info(&remote_tab, pane_id)
                    && tab_pane_set(&local_tabs[tab_idx]).contains(&sibling)
                {
                    split_done = split_pane_leaf(
                        &mut local_tabs[tab_idx],
                        &sibling,
                        leaf.clone(),
                        direction,
                        !new_is_second,
                        0.5,
                    );
                }
                if !split_done && let Some(first) = tab_anchor(&local_tabs[tab_idx]) {
                    split_done = split_pane_leaf(
                        &mut local_tabs[tab_idx],
                        &first,
                        leaf.clone(),
                        Direction::Horizontal,
                        false,
                        0.5,
                    );
                }
                if split_done {
                    if let Some(cmd) = remote_hist.get(pane_id) {
                        seeds.insert(
                            pane_id.clone(),
                            merge_command_lists(&[], hist_slice(&local_hist, pane_id), cmd),
                        );
                    }
                    accepted += 1;
                } else {
                    skipped += 1;
                }
            }
            ReviewAction::PaneDelete {
                workspace,
                tab_anchor,
                pane_id,
            } => {
                let _ = tab_anchor;
                if let Some(pos) = workspaces.iter().position(|(n, _)| n == workspace) {
                    let tabs = &mut workspaces[pos].1;
                    if let Some(idx) = tabs.iter().position(|t| tab_pane_set(t).contains(pane_id)) {
                        let (new_node, found) = remove_leaf_node(tabs[idx].clone(), pane_id);
                        if found {
                            match new_node {
                                Some(node) => tabs[idx] = node,
                                None => {
                                    tabs.remove(idx);
                                }
                            }
                            accepted += 1;
                        }
                    }
                }
            }
            ReviewAction::PaneModify {
                workspace,
                tab_anchor,
                pane_id,
                set_metadata,
                merge_history,
            } => {
                let _ = tab_anchor;
                let mut changed_item = false;
                if let Some(pos) = workspaces.iter().position(|(n, _)| n == workspace) {
                    let tabs = &mut workspaces[pos].1;
                    if let Some(idx) = tabs.iter().position(|t| tab_pane_set(t).contains(pane_id)) {
                        if *set_metadata
                            && let Some(rleaf) = ws_by_name(&remote_ws, workspace)
                                .and_then(|tabs| {
                                    tabs.iter().find_map(|t| find_leaf_node(t, pane_id))
                                })
                                .cloned()
                            && let Some(lleaf) = find_leaf_node_mut(&mut tabs[idx], pane_id)
                            && let (
                                SessionNode::Leaf {
                                    profile: lp,
                                    cwd: lc,
                                    ..
                                },
                                SessionNode::Leaf {
                                    profile: rp,
                                    cwd: rc,
                                    ..
                                },
                            ) = (lleaf, &rleaf)
                        {
                            let changed = lp != rp || lc != rc;
                            *lp = rp.clone();
                            *lc = rc.clone();
                            if changed {
                                changed_item = true;
                            }
                        }
                        if *merge_history {
                            let merged = merge_command_lists(
                                hist_slice(&base_hist, pane_id),
                                hist_slice(&local_hist, pane_id),
                                hist_slice(&remote_hist, pane_id),
                            );
                            seeds.insert(pane_id.clone(), merged);
                            changed_item = true;
                        }
                    }
                }
                if changed_item {
                    accepted += 1;
                } else {
                    skipped += 1;
                }
            }
        }
    }

    let old_ids = session::referenced_pane_ids(&plan.local_workspaces);
    let new_ids = session::referenced_pane_ids(&workspaces);
    let mut seeds_written = 0usize;
    for (pane_id, commands) in seeds {
        let commands = truncate_commands(commands);
        if commands.is_empty() {
            continue;
        }
        if live_panes.contains(&pane_id)
            && materialize_live_history(history_dir, &pane_id, &commands, plan)?
        {
            seeds_written += 1;
            continue;
        }
        session::save_synced_history_in(history_dir, &pane_id, &commands)?;
        session::remove_pane_shell_history_files_in(history_dir, &pane_id);
        if let Some(path) = fish_history_path(&pane_id) {
            let _ = std::fs::remove_file(path);
        }
        seeds_written += 1;
    }
    let mut histories_removed = 0usize;
    for pane_id in old_ids.difference(&new_ids) {
        session::remove_pane_history_files_in(history_dir, pane_id);
        if let Some(path) = fish_history_path(pane_id) {
            let _ = std::fs::remove_file(path);
        }
        histories_removed += 1;
    }
    let changed = config != plan.local.config
        || workspaces != plan.local_workspaces
        || seeds_written > 0
        || histories_removed > 0;
    Ok(ReviewApply {
        config,
        workspaces,
        changed,
        accepted,
        skipped,
        seeds_written,
        histories_removed,
    })
}

/// Restore workspaces, tabs and panes that exist in the local base snapshot but
/// were deleted locally, preserving local additions. Used by the pre-close
/// review to reject pending local deletions before quitting.
#[must_use]
pub fn restore_local_deletions(
    base: &SyncSnapshot,
    local_workspaces: &[(String, Vec<SessionNode>)],
) -> Vec<(String, Vec<SessionNode>)> {
    let base_ws = session::decode_workspaces(&base.workspaces);
    let mut out = local_workspaces.to_vec();
    for (name, base_tabs) in base_ws {
        if let Some(pos) = out.iter().position(|(n, _)| n == &name) {
            let matches = match_tabs(&base_tabs, &out[pos].1);
            let local_tabs = &mut out[pos].1;
            for (bi, btab) in base_tabs.iter().enumerate() {
                match matches.get(bi).copied().flatten() {
                    Some(li) => {
                        let mut b_panes = Vec::new();
                        collect_tab_panes(btab, &mut b_panes);
                        for (pane_id, b_leaf) in b_panes {
                            if tab_pane_set(&local_tabs[li]).contains(&pane_id) {
                                continue;
                            }
                            let mut restored = false;
                            if let Some((direction, new_is_second, sibling)) =
                                find_insert_info(btab, &pane_id)
                                && tab_pane_set(&local_tabs[li]).contains(&sibling)
                            {
                                restored = split_pane_leaf(
                                    &mut local_tabs[li],
                                    &sibling,
                                    b_leaf.clone(),
                                    direction,
                                    !new_is_second,
                                    0.5,
                                );
                            }
                            if !restored && let Some(first) = tab_anchor(&local_tabs[li]) {
                                split_pane_leaf(
                                    &mut local_tabs[li],
                                    &first,
                                    b_leaf,
                                    Direction::Horizontal,
                                    false,
                                    0.5,
                                );
                            }
                        }
                    }
                    None => {
                        if !local_tabs.iter().any(|tab| tab == btab) {
                            local_tabs.push(btab.clone());
                        }
                    }
                }
            }
        } else {
            out.push((name, base_tabs));
        }
    }
    out
}

/// Summary lines describing local differences from the base snapshot, shown in
/// the pre-close review prompt so local deletions/additions can be reviewed.
#[must_use]
pub fn describe_local_changes(base: Option<&SyncSnapshot>, local: &SyncSnapshot) -> Vec<String> {
    let mut lines = Vec::new();
    let Some(base) = base else {
        return lines;
    };
    if base.config != local.config {
        lines.push("Settings & profiles changed locally".to_string());
    }
    let base_ws = session::decode_workspaces(&base.workspaces);
    let local_ws = session::decode_workspaces(&local.workspaces);
    let mut names: Vec<String> = Vec::new();
    for (name, _) in &base_ws {
        if !names.contains(name) {
            names.push(name.clone());
        }
    }
    for (name, _) in &local_ws {
        if !names.contains(name) {
            names.push(name.clone());
        }
    }
    for name in names {
        match (ws_by_name(&base_ws, &name), ws_by_name(&local_ws, &name)) {
            (None, Some(tabs)) => {
                lines.push(format!(
                    "Workspace \"{name}\" added locally ({} tab(s))",
                    tabs.len()
                ));
            }
            (Some(_), None) => {
                lines.push(format!("Workspace \"{name}\" deleted locally"));
            }
            (Some(b), Some(l)) if b != l => {
                let mut added_tabs = 0usize;
                let mut removed_tabs = 0usize;
                let b_to_l = match_tabs(b, l);
                for (bi, btab) in b.iter().enumerate() {
                    match b_to_l.get(bi).copied().flatten() {
                        Some(li) => {
                            let b_ids = tab_pane_set(btab);
                            let l_ids = tab_pane_set(&l[li]);
                            if b_ids != l_ids {
                                let deleted = b_ids.difference(&l_ids).count();
                                let added = l_ids.difference(&b_ids).count();
                                if deleted > 0 {
                                    lines.push(format!(
                                        "Workspace \"{name}\": {deleted} pane(s) deleted locally"
                                    ));
                                }
                                if added > 0 {
                                    lines.push(format!(
                                        "Workspace \"{name}\": {added} pane(s) added locally"
                                    ));
                                }
                            } else if btab != &l[li] {
                                lines.push(format!("Workspace \"{name}\": tab changed locally"));
                            }
                        }
                        None => removed_tabs += 1,
                    }
                }
                for li in 0..l.len() {
                    let matched = b_to_l.contains(&Some(li));
                    if !matched {
                        added_tabs += 1;
                    }
                }
                if removed_tabs > 0 {
                    lines.push(format!(
                        "Workspace \"{name}\": {removed_tabs} tab(s) deleted locally"
                    ));
                }
                if added_tabs > 0 {
                    lines.push(format!(
                        "Workspace \"{name}\": {added_tabs} tab(s) added locally"
                    ));
                }
            }
            _ => {}
        }
    }
    let base_hist = snapshot_history_map(base);
    let local_hist = snapshot_history_map(local);
    let mut history_changed = 0usize;
    let mut ids: BTreeSet<String> = base_hist.keys().cloned().collect();
    ids.extend(local_hist.keys().cloned());
    for id in ids {
        if hist_slice(&base_hist, &id) != hist_slice(&local_hist, &id) {
            history_changed += 1;
        }
    }
    if history_changed > 0 {
        lines.push(format!(
            "Command history changed locally for {history_changed} pane(s)"
        ));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("aspi-k-cloud-{name}-{}-{id}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sample_workspace(pane_id: &str) -> (String, Vec<SessionNode>) {
        (
            "work".to_string(),
            vec![SessionNode::Leaf {
                profile: None,
                cwd: Some("/tmp".to_string()),
                pane_id: Some(pane_id.to_string()),
                shell_env: Some("conda=test;venv=".to_string()),
            }],
        )
    }

    #[test]
    fn parses_github_repo_references() {
        assert_eq!(
            parse_repo("owner/repo").unwrap(),
            ("owner".to_string(), "repo".to_string())
        );
        assert_eq!(
            parse_repo("https://github.com/owner/repo.git").unwrap(),
            ("owner".to_string(), "repo".to_string())
        );
        assert_eq!(
            parse_repo("git@github.com:owner/repo.git").unwrap(),
            ("owner".to_string(), "repo".to_string())
        );
        assert!(parse_repo("https://gitlab.com/owner/repo").is_err());
        assert!(parse_repo("onlyowner").is_err());
        assert!(parse_repo("../escape").is_err());
    }

    #[test]
    fn snapshot_round_trips_and_hashes_content() {
        let snapshot = SyncSnapshot {
            format: FORMAT_VERSION,
            schema_version: aspi_k_config::CONFIG_SCHEMA_VERSION,
            app_version: "0.4.0".to_string(),
            pushed_at: 1_700_000_000,
            device: "laptop".to_string(),
            config: aspi_k_config::serialize(&aspi_k_config::Config::default()).unwrap(),
            workspaces: "workspace \"work\"\ntab (leaf - \"/tmp\" \"pane-1\" -)\n".to_string(),
            history: vec![PaneHistory {
                pane_id: "pane-1".to_string(),
                shell: "bash".to_string(),
                commands: vec!["cargo test".to_string(), "git status".to_string()],
            }],
        };
        let encoded = snapshot.encode().unwrap();
        let decoded = SyncSnapshot::decode(&encoded).unwrap();
        assert_eq!(decoded, snapshot);
        assert_eq!(decoded.content_id(), snapshot.content_id());

        let mut changed = snapshot.clone();
        changed.history[0].commands.push("echo hi".to_string());
        assert_ne!(changed.content_id(), snapshot.content_id());

        let mut later = snapshot.clone();
        later.pushed_at += 10;
        later.device = "desktop".to_string();
        assert_eq!(later.content_id(), snapshot.content_id());
    }

    #[test]
    fn parses_history_formats() {
        assert_eq!(
            parse_history_text(HistoryShell::Bash, "#1700000000\necho hi\nls\n"),
            vec!["echo hi".to_string(), "ls".to_string()]
        );
        assert_eq!(
            parse_history_text(
                HistoryShell::Zsh,
                ": 1700000000:0;echo hi\nplain\nline\\\nnext\n"
            ),
            vec![
                "echo hi".to_string(),
                "plain".to_string(),
                "line\nnext".to_string()
            ]
        );
        let fish = "- cmd: echo hi\\nnext\n  when: 0\n- cmd: ls\n  when: 0\n";
        assert_eq!(
            parse_history_text(HistoryShell::Fish, fish),
            vec!["echo hi\nnext".to_string(), "ls".to_string()]
        );
        let formatted = format_fish_history(&["echo hi".to_string(), "ls".to_string()]);
        assert_eq!(
            parse_history_text(HistoryShell::Fish, &formatted),
            vec!["echo hi".to_string(), "ls".to_string()]
        );
    }

    #[test]
    fn builds_snapshot_with_per_pane_history_and_preserved_pane_ids() {
        let dir = temp_dir("snapshot");
        let hist = dir.join("history");
        std::fs::create_dir_all(&hist).unwrap();
        std::fs::write(hist.join("pane-1.bash_history"), "cargo test\ngit status\n").unwrap();
        std::fs::write(hist.join("pane-2.ps_history"), "Get-ChildItem\n").unwrap();
        let workspaces = vec![
            sample_workspace("pane-1"),
            sample_workspace("pane-2"),
            sample_workspace("pane-3"),
        ];
        let config = aspi_k_config::serialize(&aspi_k_config::Config::default()).unwrap();
        let snapshot = build_local_snapshot(&config, &workspaces, &hist, 123, "laptop");
        assert_eq!(snapshot.history.len(), 2);
        assert_eq!(snapshot.history[0].pane_id, "pane-1");
        assert_eq!(
            snapshot.history[0].commands,
            vec!["cargo test".to_string(), "git status".to_string()]
        );
        assert_eq!(snapshot.history[1].pane_id, "pane-2");
        assert!(snapshot.workspaces.contains("\"pane-1\""));
        assert!(!snapshot.workspaces.contains("conda=test"));
        let decoded = session::decode_workspaces(&snapshot.workspaces);
        assert_eq!(
            decoded[0].1[0],
            SessionNode::Leaf {
                profile: None,
                cwd: Some("/tmp".to_string()),
                pane_id: Some("pane-1".to_string()),
                shell_env: None,
            }
        );

        // A pending cloud seed wins over a stale local shell history file.
        session::save_synced_history_in(&hist, "pane-1", &["from cloud".to_string()]).unwrap();
        let from_seed = build_local_snapshot(&config, &workspaces, &hist, 124, "laptop");
        assert_eq!(
            from_seed
                .history
                .iter()
                .find(|entry| entry.pane_id == "pane-1")
                .unwrap()
                .commands,
            vec!["from cloud".to_string()]
        );
        let mut with_shell_env = workspaces.clone();
        with_shell_env[0].1.clear();
        assert_ne!(
            session::encode_workspaces(&with_shell_env),
            snapshot.workspaces
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn replaces_local_workspace_history_and_seeds_restored_pane() {
        let dir = temp_dir("replace-history");
        let hist = dir.join("history");
        std::fs::create_dir_all(&hist).unwrap();
        std::fs::write(hist.join("pane-old.bash_history"), "old local\n").unwrap();
        std::fs::write(hist.join("pane-new.bash_history"), "stale local\n").unwrap();
        std::fs::write(hist.join("unrelated.bash_history"), "keep\n").unwrap();
        let old = vec![sample_workspace("pane-old")];
        let new = vec![sample_workspace("pane-new")];
        let history = vec![PaneHistory {
            pane_id: "pane-new".to_string(),
            shell: "bash".to_string(),
            commands: vec!["cargo test\nnext".to_string(), "git status".to_string()],
        }];
        // A history entry for a pane not in the pulled workspaces is ignored.
        let mut extra = history.clone();
        extra.push(PaneHistory {
            pane_id: "pane-other".to_string(),
            shell: "bash".to_string(),
            commands: vec!["evil".to_string()],
        });
        stage_pulled_history_in(&hist, &new, &extra).unwrap();
        assert!(session::load_synced_history_in(&hist, "pane-other").is_none());
        cleanup_replaced_history_in(&hist, &old, &new, &history);
        assert!(!hist.join("pane-old.bash_history").exists());
        assert!(!hist.join("pane-new.bash_history").exists());
        assert!(hist.join("unrelated.bash_history").exists());
        assert!(session::load_synced_history_in(&hist, "pane-new").is_some());
        let target =
            session::prepare_history_file_in(&hist, "pane-new", "bash_history", None).unwrap();
        assert_eq!(
            std::fs::read_to_string(target).unwrap(),
            "cargo test next\ngit status\n"
        );
        assert!(session::load_synced_history_in(&hist, "pane-new").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sync_confirmation_messages_highlight_overwrites() {
        let state = SyncState {
            last_checked_remote: Some(RemoteMeta {
                snapshot_id: "id".to_string(),
                pushed_at: 1_700_000_000,
                device: "laptop".to_string(),
                revision: "rev".to_string(),
            }),
            ..SyncState::default()
        };
        let push = push_confirm_message(&state, true, true);
        assert!(push.contains("overwrites the cloud copy"));
        assert!(push.contains("pushed from laptop"));
    }

    #[test]
    fn validates_branches_and_github_errors() {
        assert!(validate_branch("main").is_ok());
        assert!(validate_branch("release/0.4").is_ok());
        assert!(validate_branch("").is_err());
        assert!(validate_branch("bad branch").is_err());
        assert!(validate_branch("..").is_err());
        assert!(validate_branch("a..b").is_err());
        let unauthorized = github_error(401, br#"{"message":"Bad credentials"}"#);
        assert!(unauthorized.contains("Authentication failed"));
        let rate = github_error(403, br#"{"message":"API rate limit exceeded"}"#);
        assert!(rate.contains("rate limit"));
        let missing = github_error(404, br#"{"message":"Not Found"}"#);
        assert!(missing.contains("not found"));
    }

    #[test]
    fn rejects_snapshot_from_newer_schema_or_format() {
        let mut snapshot = SyncSnapshot {
            format: FORMAT_VERSION,
            schema_version: aspi_k_config::CONFIG_SCHEMA_VERSION,
            app_version: "0.4.0".to_string(),
            pushed_at: 0,
            device: "laptop".to_string(),
            config: aspi_k_config::serialize(&aspi_k_config::Config::default()).unwrap(),
            workspaces: String::new(),
            history: Vec::new(),
        };
        assert!(snapshot.validate().is_ok());
        snapshot.format = FORMAT_VERSION + 1;
        assert!(snapshot.validate().unwrap_err().contains("format"));
        snapshot.format = FORMAT_VERSION;
        snapshot.schema_version = aspi_k_config::CONFIG_SCHEMA_VERSION + 1;
        assert!(snapshot.validate().unwrap_err().contains("schema"));
    }

    #[test]
    fn parses_device_flow_and_token_responses() {
        let device = parse_device_code(&serde_json::json!({
            "device_code": "device-123",
            "user_code": "ABCD-1234",
            "verification_uri": "https://github.com/login/device",
            "expires_in": 900,
            "interval": 5
        }))
        .unwrap();
        assert_eq!(device.user_code, "ABCD-1234");
        assert_eq!(device.interval, 5);
        assert_eq!(device.expires_in, 900);
        assert!(parse_device_code(&serde_json::json!({"user_code": "X"})).is_err());

        let credential = credential_from_token_json(
            &serde_json::json!({
                "access_token": "gho_access",
                "refresh_token": "ghr_refresh",
                "expires_in": 28800,
                "refresh_token_expires_in": 15897600
            }),
            1000,
        )
        .unwrap();
        assert_eq!(credential.access_token, "gho_access");
        assert_eq!(credential.refresh_token.as_deref(), Some("ghr_refresh"));
        assert_eq!(credential.expires_at, Some(29800));
        assert_eq!(credential.refresh_expires_at, Some(15_898_600));
        assert_eq!(credential.auth, "oauth");
        assert!(
            credential_from_token_json(&serde_json::json!({"error": "authorization_pending"}), 0)
                .is_none()
        );
    }

    #[test]
    fn maps_oauth_errors_and_auto_repo_info() {
        assert!(
            oauth_error_description(&serde_json::json!({"error": "access_denied"}), "")
                .contains("denied")
        );
        assert!(
            oauth_error_description(&serde_json::json!({"error": "bad_refresh_token"}), "")
                .contains("Sign out")
        );
        let (full_name, branch) = repo_info_from_json(
            &serde_json::json!({
                "full_name": "alice/aspi-k-settings",
                "private": true,
                "default_branch": "master"
            }),
            "alice",
            AUTO_REPO_NAME,
        )
        .unwrap();
        assert_eq!(full_name, "alice/aspi-k-settings");
        assert_eq!(branch, "master");
        let public = repo_info_from_json(
            &serde_json::json!({"full_name": "alice/aspi-k-settings", "private": false}),
            "alice",
            AUTO_REPO_NAME,
        );
        assert!(public.unwrap_err().contains("public"));
    }

    #[test]
    fn review_plan_config_conflict_and_workspace_tab_deletions() {
        let dir = temp_dir("review-config-delete");
        let hist = dir.join("history");
        std::fs::create_dir_all(&hist).unwrap();
        let base_config = aspi_k_config::serialize(&aspi_k_config::Config::default()).unwrap();
        let local_cfg = aspi_k_config::Config {
            scrollback: 1234,
            ..aspi_k_config::Config::default()
        };
        let local_config = aspi_k_config::serialize(&local_cfg).unwrap();
        let remote_cfg = aspi_k_config::Config {
            scrollback: 4321,
            ..aspi_k_config::Config::default()
        };
        let remote_config = aspi_k_config::serialize(&remote_cfg).unwrap();

        let base_ws = vec![
            (
                "work".to_string(),
                vec![vec_tab_leaf("pane-1"), vec_tab_leaf("pane-2")],
            ),
            ("gone".to_string(), vec![vec_tab_leaf("pane-3")]),
        ];
        let local_ws = base_ws.clone();
        let remote_ws = vec![("work".to_string(), vec![vec_tab_leaf("pane-1")])];
        let base = snapshot_from(&base_config, &base_ws, vec![]);
        let local = build_local_snapshot(&local_config, &local_ws, &hist, 0, "");
        let remote = snapshot_from(&remote_config, &remote_ws, vec![]);
        let plan =
            build_review_plan_inner(&local_ws, local, Some(base), &remote, meta_for(&remote))
                .unwrap();
        let config_item = plan
            .items
            .iter()
            .find(|i| matches!(i.action, ReviewAction::Config))
            .unwrap();
        assert!(config_item.conflict && !config_item.accepted);
        let ws_delete = plan
            .items
            .iter()
            .find(|i| matches!(i.action, ReviewAction::WorkspaceDelete { .. }))
            .unwrap();
        assert!(!ws_delete.accepted);
        let tab_delete = plan
            .items
            .iter()
            .find(|i| matches!(i.action, ReviewAction::TabDelete { .. }))
            .unwrap();
        assert!(!tab_delete.accepted);
        let mut accepted = plan.clone();
        for item in &mut accepted.items {
            item.accepted = true;
        }
        let applied = apply_review_plan(&accepted, &hist).unwrap();
        assert_eq!(applied.config, remote_config);
        assert!(ws_by_name(&applied.workspaces, "gone").is_none());
        assert_eq!(ws_by_name(&applied.workspaces, "work").unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn review_plan_tab_title_update_and_conflict() {
        let dir = temp_dir("review-title");
        let hist = dir.join("history");
        std::fs::create_dir_all(&hist).unwrap();
        let config = aspi_k_config::serialize(&aspi_k_config::Config::default()).unwrap();
        let titled = |title: &str| SessionNode::Titled {
            title: title.to_string(),
            node: Box::new(vec_tab_leaf("pane-1")),
        };
        let base = snapshot_from(&config, &[("work".into(), vec![titled("Old")])], vec![]);
        let local_ws = vec![("work".into(), vec![titled("Old")])];
        let local = build_local_snapshot(&config, &local_ws, &hist, 0, "");
        let remote = snapshot_from(&config, &[("work".into(), vec![titled("New")])], vec![]);
        let plan =
            build_review_plan_inner(&local_ws, local, Some(base), &remote, meta_for(&remote))
                .unwrap();
        let item = plan
            .items
            .iter()
            .find(|i| matches!(i.action, ReviewAction::TabTitle { .. }))
            .unwrap();
        assert!(item.accepted && !item.conflict);
        let applied = apply_review_plan(&plan, &hist).unwrap();
        assert!(format!("{:?}", applied.workspaces).contains("New"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn formats_timestamps() {
        assert_eq!(format_time(0), "1970-01-01 00:00 UTC");
        assert_eq!(format_time(1_700_000_000), "2023-11-14 22:13 UTC");
    }
    fn leaf_node(pane_id: &str, profile: Option<&str>, cwd: &str) -> SessionNode {
        SessionNode::Leaf {
            profile: profile.map(str::to_string),
            cwd: Some(cwd.to_string()),
            pane_id: Some(pane_id.to_string()),
            shell_env: Some("conda=local;venv=".to_string()),
        }
    }

    fn split_node(first: SessionNode, second: SessionNode) -> SessionNode {
        SessionNode::Split {
            direction: Direction::Horizontal,
            ratio: 0.5,
            first: Box::new(first),
            second: Box::new(second),
        }
    }

    fn snapshot_from(
        config: &str,
        workspaces: &[(String, Vec<SessionNode>)],
        history: Vec<PaneHistory>,
    ) -> SyncSnapshot {
        let mut ws = workspaces.to_vec();
        session::strip_workspaces_shell_env(&mut ws);
        SyncSnapshot {
            format: FORMAT_VERSION,
            schema_version: aspi_k_config::CONFIG_SCHEMA_VERSION,
            app_version: "test".to_string(),
            pushed_at: 1_700_000_000,
            device: "laptop".to_string(),
            config: config.to_string(),
            workspaces: session::encode_workspaces(&ws),
            history,
        }
    }

    fn meta_for(snapshot: &SyncSnapshot) -> RemoteMeta {
        RemoteMeta {
            snapshot_id: snapshot.content_id(),
            pushed_at: snapshot.pushed_at,
            device: snapshot.device.clone(),
            revision: "rev".to_string(),
        }
    }

    #[test]
    fn review_plan_accepts_new_workspace_tab_pane_and_merges_history() {
        let dir = temp_dir("review-add");
        let hist = dir.join("history");
        std::fs::create_dir_all(&hist).unwrap();
        std::fs::write(hist.join("pane-1.bash_history"), "cargo test\nlocal cmd\n").unwrap();
        let config = aspi_k_config::serialize(&aspi_k_config::Config::default()).unwrap();
        let local_ws = vec![(
            "work".to_string(),
            vec![split_node(
                leaf_node("pane-1", Some("dev"), "/work"),
                leaf_node("pane-2", None, "/tmp"),
            )],
        )];
        let base_history = vec![PaneHistory {
            pane_id: "pane-1".to_string(),
            shell: "bash".to_string(),
            commands: vec!["cargo test".to_string()],
        }];
        let base = snapshot_from(&config, &local_ws, base_history);
        let local = build_local_snapshot(&config, &local_ws, &hist, 0, "");

        // Remote: pane-3 added to the existing tab, pane-4 in a new tab,
        // pane-5 in a new workspace, and cloud commands for pane-1/pane-3.
        let remote_ws = vec![
            (
                "work".to_string(),
                vec![
                    split_node(
                        leaf_node("pane-1", Some("dev"), "/work"),
                        split_node(
                            leaf_node("pane-2", None, "/tmp"),
                            leaf_node("pane-3", None, "/var"),
                        ),
                    ),
                    vec_tab_leaf("pane-4"),
                ],
            ),
            ("extra".to_string(), vec![vec_tab_leaf("pane-5")]),
        ];
        let remote_history = vec![
            PaneHistory {
                pane_id: "pane-1".to_string(),
                shell: "bash".to_string(),
                commands: vec!["cargo test".to_string(), "cloud cmd".to_string()],
            },
            PaneHistory {
                pane_id: "pane-3".to_string(),
                shell: "bash".to_string(),
                commands: vec!["new pane cmd".to_string()],
            },
            PaneHistory {
                pane_id: "pane-4".to_string(),
                shell: "bash".to_string(),
                commands: vec!["tab cmd".to_string()],
            },
        ];
        let remote = snapshot_from(&config, &remote_ws, remote_history);
        let plan =
            build_review_plan_inner(&local_ws, local, Some(base), &remote, meta_for(&remote))
                .unwrap();
        assert!(
            plan.items
                .iter()
                .any(|i| matches!(i.action, ReviewAction::PaneAdd { .. }))
        );
        assert!(
            plan.items
                .iter()
                .any(|i| matches!(i.action, ReviewAction::TabAdd { .. }))
        );
        assert!(
            plan.items
                .iter()
                .any(|i| matches!(i.action, ReviewAction::WorkspaceAdd { .. }))
        );
        assert!(plan.items.iter().any(|i| matches!(
            i.action,
            ReviewAction::PaneModify {
                merge_history: true,
                ..
            }
        )));
        let applied = apply_review_plan(&plan, &hist).unwrap();
        assert!(applied.changed);
        assert_eq!(applied.workspaces.len(), 2);
        let work = ws_by_name(&applied.workspaces, "work").unwrap();
        let ids = session::referenced_pane_ids(&applied.workspaces);
        assert!(ids.contains("pane-1") && ids.contains("pane-2") && ids.contains("pane-3"));
        assert!(ids.contains("pane-4") && ids.contains("pane-5"));
        assert_eq!(work.len(), 2);
        // Local conda/venv shell state is preserved on untouched raw workspaces.
        assert!(applied.workspaces[0].1.iter().any(|t| {
            let mut v = Vec::new();
            node_pane_ids_vec(t, &mut v);
            v.iter().any(|id| id == "pane-1")
        }));
        // Merged history seed: local command kept, cloud command appended.
        let seed = session::load_synced_history_in(&hist, "pane-1").unwrap();
        assert_eq!(
            seed,
            vec![
                "cargo test".to_string(),
                "local cmd".to_string(),
                "cloud cmd".to_string()
            ]
        );
        assert!(session::load_synced_history_in(&hist, "pane-3").is_some());
        assert!(session::load_synced_history_in(&hist, "pane-4").is_some());
        // Pane-3 was inserted by splitting an existing pane in the existing tab.
        let work_tab = &work[0];
        assert!(format!("{work_tab:?}").contains("pane-3"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn vec_tab_leaf(pane_id: &str) -> SessionNode {
        SessionNode::Leaf {
            profile: None,
            cwd: Some("/tmp".to_string()),
            pane_id: Some(pane_id.to_string()),
            shell_env: None,
        }
    }

    #[test]
    fn review_plan_deletions_default_off_and_apply_when_ticked() {
        let dir = temp_dir("review-delete");
        let hist = dir.join("history");
        std::fs::create_dir_all(&hist).unwrap();
        std::fs::write(hist.join("pane-2.bash_history"), "old\n").unwrap();
        std::fs::write(hist.join("pane-1.bash_history"), "keep\n").unwrap();
        let config = aspi_k_config::serialize(&aspi_k_config::Config::default()).unwrap();
        let local_ws = vec![(
            "work".to_string(),
            vec![split_node(
                leaf_node("pane-1", None, "/a"),
                leaf_node("pane-2", None, "/b"),
            )],
        )];
        let base = snapshot_from(&config, &local_ws, vec![]);
        let local = build_local_snapshot(&config, &local_ws, &hist, 0, "");
        let remote_ws = vec![("work".to_string(), vec![leaf_node("pane-1", None, "/a")])];
        let remote = snapshot_from(&config, &remote_ws, vec![]);
        let plan =
            build_review_plan_inner(&local_ws, local, Some(base), &remote, meta_for(&remote))
                .unwrap();
        let delete_idx = plan
            .items
            .iter()
            .position(|i| matches!(i.action, ReviewAction::PaneDelete { .. }))
            .unwrap();
        assert!(!plan.items[delete_idx].accepted);
        // Applying untouched defaults keeps local deletion unapplied.
        let applied = apply_review_plan(&plan, &hist).unwrap();
        assert!(!applied.changed);
        assert!(session::referenced_pane_ids(&applied.workspaces).contains("pane-2"));
        assert!(hist.join("pane-2.bash_history").exists());
        // Ticking the deletion removes the pane and its history.
        let mut plan2 = plan.clone();
        plan2.items[delete_idx].accepted = true;
        let applied = apply_review_plan(&plan2, &hist).unwrap();
        assert!(applied.changed);
        assert!(!session::referenced_pane_ids(&applied.workspaces).contains("pane-2"));
        assert!(!hist.join("pane-2.bash_history").exists());
        assert!(hist.join("pane-1.bash_history").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn review_plan_full_restore_when_no_base() {
        let dir = temp_dir("review-full");
        let hist = dir.join("history");
        std::fs::create_dir_all(&hist).unwrap();
        std::fs::write(hist.join("pane-old.bash_history"), "old\n").unwrap();
        let config = aspi_k_config::serialize(&aspi_k_config::Config::default()).unwrap();
        let local_ws = vec![("mine".to_string(), vec![vec_tab_leaf("pane-old")])];
        let local = build_local_snapshot(&config, &local_ws, &hist, 0, "");
        let remote_ws = vec![("cloud".to_string(), vec![vec_tab_leaf("pane-new")])];
        let remote_history = vec![PaneHistory {
            pane_id: "pane-new".to_string(),
            shell: "bash".to_string(),
            commands: vec!["cloud cmd".to_string()],
        }];
        let remote = snapshot_from(&config, &remote_ws, remote_history);
        let plan =
            build_review_plan_inner(&local_ws, local, None, &remote, meta_for(&remote)).unwrap();
        assert!(plan.full_restore);
        assert_eq!(plan.items.len(), 1);
        assert!(matches!(plan.items[0].action, ReviewAction::FullRestore));
        let applied = apply_review_plan(&plan, &hist).unwrap();
        assert!(applied.changed);
        assert!(ws_by_name(&applied.workspaces, "cloud").is_some());
        assert!(ws_by_name(&applied.workspaces, "mine").is_none());
        assert!(session::load_synced_history_in(&hist, "pane-new").is_some());
        assert!(!hist.join("pane-old.bash_history").exists());
        // Rejecting full restore leaves local state untouched.
        let mut reject = plan.clone();
        reject.items[0].accepted = false;
        let applied = apply_review_plan(&reject, &hist).unwrap();
        assert!(!applied.changed);
        assert_eq!(applied.workspaces, local_ws);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn review_plan_preserves_local_shell_env_and_merges_conflicting_history() {
        let dir = temp_dir("review-meta");
        let hist = dir.join("history");
        std::fs::create_dir_all(&hist).unwrap();
        let config = aspi_k_config::serialize(&aspi_k_config::Config::default()).unwrap();
        let base_ws = vec![(
            "work".to_string(),
            vec![sequential_leaf("pane-1", Some("old"), "/old")],
        )];
        let mut local_ws = vec![(
            "work".to_string(),
            vec![leaf_node("pane-1", Some("local"), "/local")],
        )];
        // Simulate raw local shell_env value surviving apply.
        if let SessionNode::Leaf { shell_env, .. } = &mut local_ws[0].1[0] {
            *shell_env = Some("conda=keep;venv=".to_string());
        }
        let base = snapshot_from(&config, &base_ws, vec![]);
        let local = build_local_snapshot(&config, &local_ws, &hist, 0, "");
        let mut remote_ws = vec![(
            "work".to_string(),
            vec![leaf_node("pane-1", Some("cloud"), "/cloud")],
        )];
        if let SessionNode::Leaf { shell_env, .. } = &mut remote_ws[0].1[0] {
            *shell_env = None;
        }
        let remote = snapshot_from(&config, &remote_ws, vec![]);
        let plan =
            build_review_plan_inner(&local_ws, local, Some(base), &remote, meta_for(&remote))
                .unwrap();
        let modify = plan
            .items
            .iter()
            .find(|i| {
                matches!(
                    i.action,
                    ReviewAction::PaneModify {
                        set_metadata: true,
                        ..
                    }
                )
            })
            .unwrap();
        assert!(modify.conflict, "both sides changed metadata");
        assert!(!modify.accepted, "conflicts default off");
        let mut plan2 = plan.clone();
        for item in &mut plan2.items {
            item.accepted = true;
        }
        let applied = apply_review_plan(&plan2, &hist).unwrap();
        match &applied.workspaces[0].1[0] {
            SessionNode::Leaf {
                profile,
                cwd,
                shell_env,
                ..
            } => {
                assert_eq!(profile.as_deref(), Some("cloud"));
                assert_eq!(cwd.as_deref(), Some("/cloud"));
                assert_eq!(shell_env.as_deref(), Some("conda=keep;venv="));
            }
            other => panic!("expected leaf, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn sequential_leaf(pane_id: &str, profile: Option<&str>, cwd: &str) -> SessionNode {
        SessionNode::Leaf {
            profile: profile.map(str::to_string),
            cwd: Some(cwd.to_string()),
            pane_id: Some(pane_id.to_string()),
            shell_env: None,
        }
    }

    #[test]
    fn merges_append_only_and_diverged_histories() {
        let base = vec!["a".to_string()];
        let local = vec!["a".to_string(), "b".to_string()];
        let remote = vec!["a".to_string(), "c".to_string()];
        assert_eq!(
            merge_command_lists(&base, &local, &remote),
            vec!["a".to_string(), "b".to_string(), "c".to_string()]
        );
        assert_eq!(
            merge_command_lists(
                &base,
                &local,
                &["a".to_string(), "b".to_string(), "d".to_string()]
            ),
            vec!["a".to_string(), "b".to_string(), "d".to_string()]
        );
        // Non-append edit on the cloud side must not duplicate existing commands.
        assert_eq!(
            merge_command_lists(
                &["a".to_string(), "b".to_string()],
                &["a".to_string(), "b".to_string(), "c".to_string()],
                &["a".to_string(), "c".to_string()]
            ),
            vec!["a".to_string(), "b".to_string(), "c".to_string()]
        );
        // Both sides trimmed at the 5000-command cap: base overlap anchors the
        // cloud suffix so local-only newest commands survive truncation.
        let base: Vec<String> = (1..=5000).map(|i| format!("cmd-{i}")).collect();
        let mut local = base[100..].to_vec();
        local.push("local-new".to_string());
        let mut remote = base[50..].to_vec();
        remote.extend((5001..=5005).map(|i| format!("cmd-{i}")));
        let merged = merge_command_lists(&base, &local, &remote);
        assert!(merged.contains(&"local-new".to_string()));
        assert!(merged.contains(&"cmd-5005".to_string()));
        assert!(merged.len() <= MAX_HISTORY_COMMANDS_PER_PANE);
    }

    #[test]
    fn live_pane_history_update_writes_shell_file_without_seed() {
        let dir = temp_dir("review-live");
        let hist = dir.join("history");
        std::fs::create_dir_all(&hist).unwrap();
        std::fs::write(hist.join("pane-1.bash_history"), "local\n").unwrap();
        let config = aspi_k_config::serialize(&aspi_k_config::Config::default()).unwrap();
        let local_ws = vec![("work".into(), vec![leaf_node("pane-1", None, "/tmp")])];
        let base = snapshot_from(
            &config,
            &local_ws,
            vec![PaneHistory {
                pane_id: "pane-1".into(),
                shell: "bash".into(),
                commands: vec!["base".into()],
            }],
        );
        let local = build_local_snapshot(&config, &local_ws, &hist, 0, "");
        let remote = snapshot_from(
            &config,
            &local_ws,
            vec![PaneHistory {
                pane_id: "pane-1".into(),
                shell: "bash".into(),
                commands: vec!["base".into(), "cloud".into()],
            }],
        );
        let plan =
            build_review_plan_inner(&local_ws, local, Some(base), &remote, meta_for(&remote))
                .unwrap();
        let mut live = BTreeSet::new();
        live.insert("pane-1".to_string());
        let applied = apply_review_plan_with_live(&plan, &hist, &live).unwrap();
        assert!(applied.seeds_written >= 1);
        assert!(session::load_synced_history_in(&hist, "pane-1").is_none());
        let text = std::fs::read_to_string(hist.join("pane-1.bash_history")).unwrap();
        assert!(text.contains("local"));
        assert!(text.contains("cloud"));
    }

    #[test]
    fn restores_local_deletions_from_base_without_dropping_local_additions() {
        let config = aspi_k_config::serialize(&aspi_k_config::Config::default()).unwrap();
        let base_ws = vec![
            (
                "work".to_string(),
                vec![split_node(
                    leaf_node("pane-1", None, "/a"),
                    leaf_node("pane-2", None, "/b"),
                )],
            ),
            ("gone".to_string(), vec![vec_tab_leaf("pane-9")]),
        ];
        let base = snapshot_from(&config, &base_ws, vec![]);
        let local_ws = vec![
            (
                "work".to_string(),
                vec![split_node(
                    leaf_node("pane-1", None, "/a"),
                    leaf_node("pane-local", None, "/new"),
                )],
            ),
            ("added".to_string(), vec![vec_tab_leaf("pane-new")]),
        ];
        let restored = restore_local_deletions(&base, &local_ws);
        let ids = session::referenced_pane_ids(&restored);
        assert!(ids.contains("pane-1"));
        assert!(ids.contains("pane-2"));
        assert!(ids.contains("pane-9"));
        assert!(ids.contains("pane-local"));
        assert!(ids.contains("pane-new"));
        assert!(ws_by_name(&restored, "gone").is_some());
        assert!(ws_by_name(&restored, "added").is_some());
    }

    #[test]
    fn close_review_describes_deleted_workspaces() {
        let config = aspi_k_config::serialize(&aspi_k_config::Config::default()).unwrap();
        let base_ws = vec![
            ("gone".to_string(), vec![vec_tab_leaf("pane-1")]),
            ("kept".to_string(), vec![vec_tab_leaf("pane-2")]),
        ];
        let local_ws = vec![("kept".to_string(), vec![vec_tab_leaf("pane-2")])];
        let base = snapshot_from(&config, &base_ws, vec![]);
        let local = snapshot_from(&config, &local_ws, vec![]);
        let lines = describe_local_changes(Some(&base), &local);
        assert!(
            lines
                .iter()
                .any(|line| line.contains("gone") && line.contains("deleted"))
        );
    }
}
