// SPDX-License-Identifier: AGPL-3.0-or-later

//! Headless conformance runner for external terminal test programs.
//!
//! Runs a program on a real PTY, feeds its output into [`aspi_k_vt::Terminal`],
//! answers terminal queries (DSR/DA/kitty keyboard mode) and OSC 52 clipboard
//! probes, and verifies the emulator received and rendered output without
//! crashing. Works with `vttest` and any esctest-style driver that runs as a
//! command.
//!
//! ```text
//! cargo run -p aspi-k-vt --example conformance -- --timeout-ms 3000 \
//!     --allow-running --input '1\r' -- vttest
//! ```
//!
//! Options:
//! - `--timeout-ms N` — how long to let the child run (default 10000)
//! - `--input TEXT` — bytes sent after the startup delay (escapes `\r\n\t\e` supported)
//! - `--input-delay-ms N` — delay before `--input` (default 500)
//! - `--expect TEXT` — fail unless the final screen contains TEXT
//! - `--allow-running` — success if the child is still running at timeout (killed)
//! - `--skip-if-missing` — exit 0 when the program is not installed
//! - `--dump-screen` — print the final emulated screen for debugging

use std::time::{Duration, Instant};

use aspi_k_pty::{Pty, PtyConfig};
use aspi_k_vt::Terminal;

const COLS: u16 = 80;
const ROWS: u16 = 24;

struct Options {
    program: String,
    args: Vec<String>,
    timeout: Duration,
    input_delay: Duration,
    input: String,
    expect: Option<String>,
    allow_running: bool,
    skip_if_missing: bool,
    dump_screen: bool,
}

fn decode_escapes(raw: &str) -> String {
    let mut out = String::new();
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('r') => out.push('\r'),
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('e') => out.push('\x1b'),
            Some('\\') => out.push('\\'),
            Some('x') => {
                let hex: String = chars.by_ref().take(2).collect();
                if let Ok(byte) = u8::from_str_radix(&hex, 16) {
                    out.push(byte as char);
                }
            }
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

fn parse_args() -> Result<Options, String> {
    let mut args = std::env::args().skip(1);
    let mut timeout_ms = 10_000_u64;
    let mut input_delay_ms = 500_u64;
    let mut input = String::new();
    let mut expect = None;
    let mut allow_running = false;
    let mut skip_if_missing = false;
    let mut dump_screen = false;
    let mut program = None;
    let mut program_args = Vec::new();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--" => {
                if let Some(next) = args.next() {
                    program = Some(next);
                }
                program_args.extend(args);
                break;
            }
            "--timeout-ms" => {
                timeout_ms = args
                    .next()
                    .ok_or("--timeout-ms needs a value")?
                    .parse()
                    .map_err(|_| "--timeout-ms must be a number")?;
            }
            "--input-delay-ms" => {
                input_delay_ms = args
                    .next()
                    .ok_or("--input-delay-ms needs a value")?
                    .parse()
                    .map_err(|_| "--input-delay-ms must be a number")?;
            }
            "--input" => input = args.next().ok_or("--input needs a value")?,
            "--expect" => expect = Some(args.next().ok_or("--expect needs a value")?),
            "--allow-running" => allow_running = true,
            "--skip-if-missing" => skip_if_missing = true,
            "--dump-screen" => dump_screen = true,
            _ if arg.starts_with("--") => return Err(format!("unknown option {arg}")),
            _ => {
                program = Some(arg);
                program_args.extend(args);
                break;
            }
        }
    }
    let program = program.unwrap_or_else(|| "vttest".to_string());
    Ok(Options {
        program,
        args: program_args,
        timeout: Duration::from_millis(timeout_ms),
        input_delay: Duration::from_millis(input_delay_ms),
        input: decode_escapes(&input),
        expect,
        allow_running,
        skip_if_missing,
        dump_screen,
    })
}

fn run(opts: &Options) -> Result<(), String> {
    let mut config = PtyConfig::new(&opts.program).with_size(COLS, ROWS);
    for arg in &opts.args {
        config = config.with_arg(arg.clone());
    }
    let mut pty = match Pty::spawn(&config) {
        Ok(pty) => pty,
        Err(err) if opts.skip_if_missing => {
            println!(
                "conformance: skipping ({:?} not available: {err:#})",
                opts.program
            );
            return Ok(());
        }
        Err(err) => return Err(format!("could not spawn {:?}: {err:#}", opts.program)),
    };
    let rx = pty
        .spawn_reader()
        .map_err(|err| format!("could not start pty reader: {err:#}"))?;
    let mut term = Terminal::new(COLS, ROWS, 1000);
    let start = Instant::now();
    let mut received = 0_usize;
    let mut sent = false;
    let mut exit = None;
    let mut still_running = false;

    loop {
        while let Ok(chunk) = rx.try_recv() {
            received += chunk.len();
            term.feed(&chunk);
            for reply in term.take_replies() {
                let _ = pty.write(reply.as_bytes());
            }
            let _ = term.take_clipboard_stores();
            if term.clipboard_loads_pending() {
                let _ = term.take_clipboard_loads(None);
            }
        }
        if !sent && !opts.input.is_empty() && start.elapsed() >= opts.input_delay {
            pty.write(opts.input.as_bytes())
                .map_err(|err| format!("could not write input: {err}"))?;
            sent = true;
        }
        match pty.try_wait() {
            Ok(Some(status)) => {
                exit = Some(status);
                break;
            }
            Ok(None) => {}
            Err(err) => return Err(format!("could not poll child: {err:#}")),
        }
        if start.elapsed() >= opts.timeout {
            still_running = true;
            let _ = pty.kill();
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    // Drain any last bytes from a program that exited.
    while let Ok(chunk) = rx.try_recv() {
        received += chunk.len();
        term.feed(&chunk);
        let _ = term.take_replies();
        let _ = term.take_clipboard_stores();
        let _ = term.take_clipboard_loads(None);
    }

    let screen = term.text();
    println!(
        "conformance: {:?} {} in {:?} — {} bytes, {} commands, {} rows",
        opts.program,
        if still_running {
            "still running (killed)"
        } else {
            "exited"
        },
        start.elapsed(),
        received,
        term.commands().len(),
        screen.lines().count()
    );
    if opts.dump_screen {
        println!("--- screen ---\n{screen}\n--- end screen ---");
    }
    if received == 0 {
        return Err("child produced no output".to_string());
    }
    if let Some(expected) = &opts.expect
        && !screen.contains(expected)
    {
        return Err(format!("expected screen to contain {expected:?}"));
    }
    if let Some(status) = exit
        && !status.success()
    {
        return Err(format!("child exited with {:?}", status));
    }
    if still_running && !opts.allow_running {
        return Err("child did not exit before timeout".to_string());
    }
    Ok(())
}

fn main() {
    let opts = match parse_args() {
        Ok(opts) => opts,
        Err(err) => {
            eprintln!("conformance: {err}");
            std::process::exit(2);
        }
    };
    if let Err(err) = run(&opts) {
        eprintln!("conformance: FAIL: {err}");
        std::process::exit(1);
    }
    println!("conformance: PASS");
}
