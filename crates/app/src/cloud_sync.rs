// SPDX-License-Identifier: AGPL-3.0-or-later

//! Simple manual cloud backup/sync for settings, named workspaces and per-pane
//! command history using a private GitHub repository.
//!
//! Push overwrites the cloud snapshot; Pull overwrites the local snapshot. No
//! merge or automatic sync is performed.

use std::collections::BTreeSet;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::session::{self, SessionNode};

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

/// Stage portable per-pane history seeds for a Pull. Only pane IDs referenced
/// by the pulled workspaces are accepted. Existing local shell history files
/// are left untouched until the pull is ready to commit.
///
/// # Errors
///
/// Returns a message when writing a seed fails.
pub fn stage_pulled_history(
    new_workspaces: &[(String, Vec<SessionNode>)],
    history: &[PaneHistory],
) -> Result<(), String> {
    stage_pulled_history_in(&session::history_dir(), new_workspaces, history)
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

/// Remove local history files superseded by a committed Pull. Seeded pane IDs
/// keep their `.synced_history` marker; old shell files for all affected panes
/// are removed so newly spawned shells use the pulled commands.
pub fn cleanup_replaced_history(
    old_workspaces: &[(String, Vec<SessionNode>)],
    new_workspaces: &[(String, Vec<SessionNode>)],
    history: &[PaneHistory],
) {
    cleanup_replaced_history_in(
        &session::history_dir(),
        old_workspaces,
        new_workspaces,
        history,
    );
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
        .filter(|entry| new_ids.contains(&entry.pane_id) && session::valid_pane_id(&entry.pane_id))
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
    Ok(CloudCheck {
        remote: remote.map(|file| file.meta()),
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

/// Overwrite the cloud snapshot. Retries once if the file changed between read
/// and write so Push always replaces the remote copy (unless GitHub rejects it).
///
/// # Errors
///
/// Returns a message for auth/network/validation failures.
pub fn push_cloud(
    owner: &str,
    repo: &str,
    branch: &str,
    token: &str,
    snapshot: &SyncSnapshot,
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
        if response.status == 409 && attempts == 1 {
            continue;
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

/// Build the confirmation message for Pull.
#[must_use]
pub fn pull_confirm_message(
    state: &SyncState,
    local_changed: bool,
    remote_changed: bool,
) -> String {
    let mut message = String::from(
        "Pull from cloud?\n\nThis overwrites this device's settings, workspaces and per-pane command history with the cloud copy.",
    );
    if remote_changed && let Some(remote) = &state.last_checked_remote {
        message.push_str(&format!(
            "\n\nCloud backup: pushed from {} at {}.",
            remote.device,
            format_time(remote.pushed_at)
        ));
    }
    if local_changed {
        message.push_str("\n\nLocal changes that have not been pushed will be lost.");
    }
    message.push_str(
        "\n\nPulled profiles/startup commands may run commands automatically in new shells; only pull from your own private repository.",
    );
    message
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
        let pull = pull_confirm_message(&state, true, true);
        assert!(pull.contains("overwrites this device's settings"));
        assert!(pull.contains("pushed from laptop"));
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
    fn formats_timestamps() {
        assert_eq!(format_time(0), "1970-01-01 00:00 UTC");
        assert_eq!(format_time(1_700_000_000), "2023-11-14 22:13 UTC");
    }
}
