// SPDX-License-Identifier: AGPL-3.0-or-later

//! `buff` — aspi-k's small helper CLI (the water-buffalo cousin of `kitten`).
//!
//! Invoked as `buff ...` (symlink/installed alias) or `aspi-k buff ...`.
//! Commands:
//! - `buff ssh [ssh-options] [user@]host [command]`: installs aspi-k shell
//!   integration on the remote host once (best-effort, key auth only) and then
//!   runs the normal system `ssh`.
//! - `buff setup-remote [ssh-options] [user@]host`: explicitly install/update
//!   remote shell integration.
//! - `buff transfer [scp-options] <src...> <dst>`: recursive/multi-file copy
//!   using system `scp -r` (local↔remote, remote↔local, directories included).

use std::io::Write;
use std::process::{Command, Stdio};

pub fn run(args: &[String]) -> i32 {
    match args.first().map(String::as_str) {
        None | Some("-h") | Some("--help") | Some("help") => {
            print_help();
            0
        }
        Some("ssh") => run_ssh(&args[1..]),
        Some("setup-remote") => run_setup_remote(&args[1..]),
        Some("transfer") => run_transfer(&args[1..]),
        Some("status-remote") => run_status_remote(&args[1..]),
        Some("uninstall-remote") => run_uninstall_remote(&args[1..]),
        Some(other) => {
            eprintln!("buff: unknown command {other:?}\n");
            print_help();
            2
        }
    }
}

fn print_help() {
    println!(
        "buff {} — aspi-k helper CLI\n\
         \n\
         Usage:\n\
         \x20 buff ssh [--no-remote-setup] [ssh-options] [user@]host [command]\n\
         \x20 buff setup-remote [ssh-options] [user@]host\n\
         \x20 buff status-remote [ssh-options] [user@]host\n\
         \x20 buff uninstall-remote [ssh-options] [user@]host\n\
         \x20 buff transfer [scp-options] <source>... <destination>\n\
         \n\
         `buff ssh` installs shell-integration scripts on the remote host once\n\
         (when key auth works without prompting), then runs system ssh.\n\
         `buff transfer` wraps `scp -r` for recursive and multi-file transfers.\n\
         It can also be invoked as `aspi-k buff ...`.",
        env!("CARGO_PKG_VERSION")
    );
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SshSpec {
    destination: String,
    prefix_args: Vec<String>,
    has_remote_command: bool,
    skip_setup: bool,
}

/// Split ssh arguments into options + destination (and note whether a remote
/// command follows). Returns `None` when no destination can be found.
fn parse_ssh_spec(args: &[String]) -> Option<SshSpec> {
    const VALUE_OPTS: &[&str] = &[
        "-B", "-b", "-c", "-D", "-E", "-e", "-F", "-I", "-i", "-J", "-L", "-l", "-m", "-O", "-o",
        "-p", "-Q", "-R", "-S", "-W", "-w",
    ];
    let mut prefix_args = Vec::new();
    let mut destination = None;
    let mut has_remote_command = false;
    let mut skip_setup = false;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--no-remote-setup" {
            skip_setup = true;
            i += 1;
            continue;
        }
        if arg == "--" {
            i += 1;
            if i < args.len() {
                destination = Some(args[i].clone());
                has_remote_command = i + 1 < args.len();
            }
            break;
        }
        if arg.starts_with('-') && arg.len() > 1 {
            if VALUE_OPTS.contains(&arg.as_str()) {
                prefix_args.push(arg.clone());
                if i + 1 < args.len() {
                    prefix_args.push(args[i + 1].clone());
                    i += 2;
                } else {
                    i += 1;
                }
            } else {
                if matches!(arg.as_str(), "-N" | "-G" | "-O" | "-Q" | "-V") {
                    skip_setup = true;
                }
                prefix_args.push(arg.clone());
                i += 1;
            }
        } else {
            destination = Some(arg.clone());
            has_remote_command = i + 1 < args.len();
            break;
        }
    }
    let destination = destination?;
    let skip_setup = skip_setup || has_remote_command;
    Some(SshSpec {
        destination,
        prefix_args,
        has_remote_command,
        skip_setup,
    })
}

const SHELL_BASH: &str = include_str!("../../../shell/aspi-k.bash");
const SHELL_ZSH: &str = include_str!("../../../shell/aspi-k.zsh");
const SHELL_FISH: &str = include_str!("../../../shell/aspi-k.fish");

const RC_BASH: &str = "[ -f \"${XDG_CONFIG_HOME:-$HOME/.config}/aspi-k/shell/aspi-k.bash\" ] && . \"${XDG_CONFIG_HOME:-$HOME/.config}/aspi-k/shell/aspi-k.bash\"";
const RC_ZSH: &str = "[ -f \"${XDG_CONFIG_HOME:-$HOME/.config}/aspi-k/shell/aspi-k.zsh\" ] && . \"${XDG_CONFIG_HOME:-$HOME/.config}/aspi-k/shell/aspi-k.zsh\"";
const RC_FISH: &str = "if set -q XDG_CONFIG_HOME; and test -n \"$XDG_CONFIG_HOME\"; and test -f \"$XDG_CONFIG_HOME/aspi-k/shell/aspi-k.fish\"; source \"$XDG_CONFIG_HOME/aspi-k/shell/aspi-k.fish\"; else if test -f \"$HOME/.config/aspi-k/shell/aspi-k.fish\"; source \"$HOME/.config/aspi-k/shell/aspi-k.fish\"; end";

fn ensure_trailing_newline(text: &str) -> String {
    if text.ends_with('\n') {
        text.to_string()
    } else {
        format!("{text}\n")
    }
}

/// POSIX bootstrap script piped to `/bin/sh -s` on the remote host.
fn bootstrap_script() -> String {
    let bash = ensure_trailing_newline(SHELL_BASH);
    let zsh = ensure_trailing_newline(SHELL_ZSH);
    let fish = ensure_trailing_newline(SHELL_FISH);
    format!(
        r#"set -e
dir="${{XDG_CONFIG_HOME:-$HOME/.config}}/aspi-k/shell"
fish_config="${{XDG_CONFIG_HOME:-$HOME/.config}}/fish/config.fish"
mkdir -p "$dir"
cat > "$dir/aspi-k.bash" <<'ASPI_K_BASH_EOF'
{bash}ASPI_K_BASH_EOF
cat > "$dir/aspi-k.zsh" <<'ASPI_K_ZSH_EOF'
{zsh}ASPI_K_ZSH_EOF
cat > "$dir/aspi-k.fish" <<'ASPI_K_FISH_EOF'
{fish}ASPI_K_FISH_EOF
add_line() {{
  file="$1"
  line="$2"
  if [ -f "$file" ] && grep -qF "$line" "$file" 2>/dev/null; then
    return 0
  fi
  mkdir -p "$(dirname "$file")" 2>/dev/null || true
  printf '\n%s\n' "$line" >> "$file" 2>/dev/null || true
}}
add_line "$HOME/.bashrc" '{rc_bash}'
add_line "$HOME/.zshrc" '{rc_zsh}'
add_line "$fish_config" '{rc_fish}'
"#,
        rc_bash = RC_BASH,
        rc_zsh = RC_ZSH,
        rc_fish = RC_FISH,
    )
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn setup_marker_path(spec: &SshSpec, script: &str) -> std::path::PathBuf {
    let mut material = Vec::new();
    material.extend_from_slice(spec.destination.as_bytes());
    material.push(0);
    for arg in &spec.prefix_args {
        material.extend_from_slice(arg.as_bytes());
        material.push(0);
    }
    material.extend_from_slice(script.as_bytes());
    let name = format!("{:016x}", fnv1a(&material));
    let config = aspi_k_config::default_path();
    config
        .parent()
        .unwrap_or_else(|| std::path::Path::new("."))
        .join("remote-setup")
        .join(name)
}

fn run_remote_script(spec: &SshSpec, script: &str) -> Result<String, String> {
    let mut command = Command::new("ssh");
    for arg in &spec.prefix_args {
        command.arg(arg);
    }
    command.args([
        "-o",
        "BatchMode=yes",
        "-T",
        &spec.destination,
        "/bin/sh",
        "-s",
    ]);
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|err| format!("could not run ssh: {err}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(script.as_bytes())
            .map_err(|err| format!("could not write remote script: {err}"))?;
    }
    let output = child
        .wait_with_output()
        .map_err(|err| format!("could not wait for ssh: {err}"))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(format!(
            "remote command failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

fn setup_remote_with_script(spec: &SshSpec, script: &str) -> Result<(), String> {
    run_remote_script(spec, script).map(|_| ())
}

fn status_script() -> String {
    format!(
        r#"dir="${{XDG_CONFIG_HOME:-$HOME/.config}}/aspi-k/shell"
fish_config="${{XDG_CONFIG_HOME:-$HOME/.config}}/fish/config.fish"
for f in aspi-k.bash aspi-k.zsh aspi-k.fish; do
  if [ -f "$dir/$f" ]; then echo "present $f"; else echo "missing $f"; fi
done
check_hook() {{
  file="$1"; line="$2"; label="$3"
  if [ -f "$file" ] && grep -qF "$line" "$file" 2>/dev/null; then
    echo "hook $label present"
  else
    echo "hook $label missing"
  fi
}}
check_hook "$HOME/.bashrc" '{rc_bash}' bash
check_hook "$HOME/.zshrc" '{rc_zsh}' zsh
check_hook "$fish_config" '{rc_fish}' fish
"#,
        rc_bash = RC_BASH,
        rc_zsh = RC_ZSH,
        rc_fish = RC_FISH,
    )
}

fn uninstall_script() -> String {
    format!(
        r#"remove_line() {{
  file="$1"; line="$2"
  if [ -f "$file" ] && grep -qF "$line" "$file" 2>/dev/null; then
    tmp="$file.aspi-k.tmp"
    grep -vF "$line" "$file" > "$tmp" && mv "$tmp" "$file" || rm -f "$tmp"
  fi
}}
fish_config="${{XDG_CONFIG_HOME:-$HOME/.config}}/fish/config.fish"
remove_line "$HOME/.bashrc" '{rc_bash}'
remove_line "$HOME/.zshrc" '{rc_zsh}'
remove_line "$fish_config" '{rc_fish}'
rm -rf "${{XDG_CONFIG_HOME:-$HOME/.config}}/aspi-k/shell"
echo "aspi-k remote shell integration removed"
"#,
        rc_bash = RC_BASH,
        rc_zsh = RC_ZSH,
        rc_fish = RC_FISH,
    )
}

fn remove_local_markers(destination: &str) {
    let config = aspi_k_config::default_path();
    let dir = config
        .parent()
        .unwrap_or_else(|| std::path::Path::new("."))
        .join("remote-setup");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        if std::fs::read_to_string(entry.path())
            .map(|text| text.trim() == destination)
            .unwrap_or(false)
        {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

fn run_status_remote(args: &[String]) -> i32 {
    let Some(spec) = parse_ssh_spec(args) else {
        eprintln!("buff status-remote: missing destination");
        return 2;
    };
    match run_remote_script(&spec, &status_script()) {
        Ok(output) => {
            print!("{output}");
            0
        }
        Err(err) => {
            eprintln!("buff: {err}");
            1
        }
    }
}

fn run_uninstall_remote(args: &[String]) -> i32 {
    let Some(spec) = parse_ssh_spec(args) else {
        eprintln!("buff uninstall-remote: missing destination");
        return 2;
    };
    match run_remote_script(&spec, &uninstall_script()) {
        Ok(output) => {
            remove_local_markers(&spec.destination);
            print!("{output}");
            0
        }
        Err(err) => {
            eprintln!("buff: {err}");
            1
        }
    }
}

fn ensure_remote_setup(spec: &SshSpec) -> Result<(), String> {
    let script = bootstrap_script();
    let marker = setup_marker_path(spec, &script);
    if marker.is_file() {
        return Ok(());
    }
    setup_remote_with_script(spec, &script)?;
    if let Some(parent) = marker.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(&marker, format!("{}\n", spec.destination));
    Ok(())
}

fn run_setup_remote(args: &[String]) -> i32 {
    let spec = match parse_ssh_spec(args) {
        Some(spec) => spec,
        None => {
            eprintln!(
                "buff setup-remote: missing destination (usage: buff setup-remote [ssh-options] host)"
            );
            return 2;
        }
    };
    match ensure_remote_setup(&spec) {
        Ok(()) => {
            println!("buff: shell integration installed on {}", spec.destination);
            0
        }
        Err(err) => {
            eprintln!("buff: {err}");
            1
        }
    }
}

fn run_ssh(args: &[String]) -> i32 {
    let exec_args: Vec<String> = args
        .iter()
        .filter(|arg| arg.as_str() != "--no-remote-setup")
        .cloned()
        .collect();
    if let Some(spec) = parse_ssh_spec(&exec_args)
        && !spec.skip_setup
        && let Err(err) = ensure_remote_setup(&spec)
        && std::env::var_os("ASPI_STATS").is_some()
    {
        eprintln!(
            "buff: skipping remote setup for {}: {err}",
            spec.destination
        );
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let err = Command::new("ssh").args(&exec_args).exec();
        eprintln!("buff: could not exec ssh: {err}");
        127
    }
    #[cfg(not(unix))]
    {
        match Command::new("ssh").args(&exec_args).status() {
            Ok(status) => status.code().unwrap_or(1),
            Err(err) => {
                eprintln!("buff: could not run ssh: {err}");
                127
            }
        }
    }
}

fn run_transfer(args: &[String]) -> i32 {
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        eprintln!("usage: buff transfer [scp-options] <source>... <destination>");
        return if args.is_empty() { 2 } else { 0 };
    }
    if args.len() < 2 {
        eprintln!("buff transfer: need at least a source and destination");
        return 2;
    }
    match Command::new("scp").arg("-r").args(args).status() {
        Ok(status) => status.code().unwrap_or(1),
        Err(err) => {
            eprintln!("buff: could not run scp: {err}");
            127
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_spec_splits_options_destination_and_remote_command() {
        let args = |items: &[&str]| items.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let spec = parse_ssh_spec(&args(&["-p", "2222", "user@host"])).unwrap();
        assert_eq!(spec.destination, "user@host");
        assert_eq!(spec.prefix_args, vec!["-p", "2222"]);
        assert!(!spec.has_remote_command);
        assert!(!spec.skip_setup);

        let spec = parse_ssh_spec(&args(&["-N", "host"])).unwrap();
        assert!(spec.skip_setup);

        let spec = parse_ssh_spec(&args(&["host", "tmux", "attach"])).unwrap();
        assert!(spec.has_remote_command);
        assert!(spec.skip_setup);

        assert!(parse_ssh_spec(&args(&["-p", "22"])).is_none());
    }

    #[test]
    fn bootstrap_script_embeds_all_shell_scripts_and_rc_hooks() {
        let script = bootstrap_script();
        assert!(script.contains("aspi-k.bash"));
        assert!(script.contains("aspi-k.zsh"));
        assert!(script.contains("aspi-k.fish"));
        assert!(script.contains("ASPI_K_BASH_EOF"));
        assert!(script.contains("add_line \"$HOME/.bashrc\""));
        assert!(script.contains("${XDG_CONFIG_HOME:-$HOME/.config}/aspi-k/shell"));
        assert!(script.contains("add_line \"$fish_config\""));
        assert!(RC_BASH.contains("XDG_CONFIG_HOME"));
        assert!(RC_FISH.contains("XDG_CONFIG_HOME"));
        assert!(
            script.contains(
                include_str!("../../../shell/aspi-k.fish")
                    .lines()
                    .next()
                    .unwrap()
            )
        );
    }

    #[test]
    fn status_and_uninstall_scripts_reference_all_shell_hooks() {
        let status = status_script();
        assert!(status.contains("aspi-k.bash"));
        assert!(status.contains(RC_BASH));
        assert!(status.contains(RC_FISH));
        assert!(status.contains("${XDG_CONFIG_HOME:-$HOME/.config}/aspi-k/shell"));
        let uninstall = uninstall_script();
        assert!(uninstall.contains("remove_line"));
        assert!(uninstall.contains(RC_ZSH));
        assert!(uninstall.contains("rm -rf"));
        assert!(uninstall.contains("${XDG_CONFIG_HOME:-$HOME/.config}/aspi-k/shell"));
    }

    #[test]
    fn setup_marker_is_deterministic_and_destination_specific() {
        let spec = |dest: &str| SshSpec {
            destination: dest.to_string(),
            prefix_args: vec!["-p".into(), "22".into()],
            has_remote_command: false,
            skip_setup: false,
        };
        let script = "echo hi";
        assert_eq!(
            setup_marker_path(&spec("a@host"), script),
            setup_marker_path(&spec("a@host"), script)
        );
        assert_ne!(
            setup_marker_path(&spec("a@host"), script),
            setup_marker_path(&spec("b@host"), script)
        );
    }
}
