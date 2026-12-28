//! `hopsense-agent`: the desktop probe daemon and its small CLI.
//!
//! `run` measures (with a tray where the build carries one: Windows, macOS,
//! and Linux built with `tray-linux`, as the published binary is);
//! `enrol` binds this device to a sink with a code, and `unenrol` (or
//! `leave`) unbinds it again; `status`, `live` and
//! `doctor` are the operator's windows; `autostart` registers the logon
//! task or LaunchAgent; `uninstall` takes the program off the computer;
//! `mcp` answers an AI assistant from the local history over its own
//! stdin and stdout; `brand` prints the compiled-in brand pack. Nothing
//! here ever listens on a socket. Before enrolment the agent measures,
//! keeps seven days of local history and uploads nothing.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod autostart;
mod autoupdate;
mod blocked_notice;
mod captive;
mod config;
mod connect;
mod control;
mod daemon;
mod deps;
mod desktop;
mod doctor;
mod enrol;
mod enroldialog;
mod enrolentry;
mod gasp;
#[cfg(any(target_os = "linux", windows))]
mod launcher;
mod leave;
mod linkwatch;
#[cfg(target_os = "linux")]
mod linuxupdate;
mod live;
mod local;
mod logger;
mod macbundle;
mod macinstall;
mod mcp;
mod modules;
mod notices;
/// Omarchy's bar: the tray icon pinned on a first install.
#[cfg(not(any(windows, target_os = "macos")))]
mod omarchy;
mod opened;
mod own_traffic;
/// An engine bound to the program that started it (design/engine.md).
mod parent;
mod png;
mod power;
mod reportbuild;
mod samenetwork;
mod settings;
mod skill;
mod tray;
mod uninstall;
/// `hopsense-agent update`, where the loop installs.
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod updateask;
mod version;
mod weblaunch;
#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
mod windows_setup;
/// An engine's yield to another agent of this user's (design/engine.md).
mod yielding;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use clap::{Parser, Subcommand};
use hopsense_core::identity::Identity;
use hopsense_core::platform;
use hopsense_core::store::Store;

use crate::config::{AgentConfig, brand, default_log_dir, default_state_dir};
use crate::daemon::{AGENT_VERSION, Daemon, UNREACHABLE_AFTER_FAILURES, unreachable_text};
use crate::version::UpdateNotice;

#[derive(Parser)]
#[command(
    name = "hopsense-agent",
    about = "Internet-quality probe agent",
    disable_version_flag = true
)]
struct Cli {
    /// Print `<brand> <version> (protocol N, spec X)` and exit.
    #[arg(long, short = 'V')]
    version: bool,
    /// State directory (identity, history, queue, logs).
    #[arg(long, global = true)]
    state_dir: Option<PathBuf>,
    /// Configuration file (defaults to <state-dir>/config.toml).
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    /// Log level override.
    #[arg(long, global = true)]
    log_level: Option<String>,
    #[command(subcommand)]
    command: Option<Command>,
}

/// What `--version` prints: the brand the user sees, the agent version, and
/// the two contracts it speaks.
fn version_line(brand: &str) -> String {
    format!(
        "{brand} {AGENT_VERSION} (protocol {}, spec {})",
        hopsense_core::PROTOCOL_VERSION,
        hopsense_core::SPEC_VERSION
    )
}

#[derive(Subcommand)]
enum Command {
    #[cfg(windows)]
    #[command(hide = true)]
    Setup {
        #[command(subcommand)]
        action: windows_setup::Action,
    },
    /// Prepare, inspect or explicitly send a private diagnostic report.
    Support {
        #[command(subcommand)]
        command: SupportCommand,
    },
    /// Run the measurement loop (with a tray icon where the build has one).
    Run {
        /// No tray even where one is available.
        #[arg(long)]
        headless: bool,
        /// Stop when the program that started it ends, however it ends
        /// (Linux; an engine's program passes it, design/engine.md).
        #[arg(long)]
        with_parent: bool,
        /// With --with-parent: the pid of the program starting it, which
        /// must be its parent when it looks, or it ends with 5.
        #[arg(long, requires = "with_parent", value_name = "PID")]
        parent_pid: Option<i32>,
    },
    /// Enrol this device with a sink using a code the ISP issued, or the
    /// link form `https://<sink>/e/<CODE>`.
    Enrol {
        #[arg(long, conflicts_with = "link")]
        code: Option<String>,
        /// The sink's base URL, e.g. https://sink.example
        #[arg(long, conflicts_with = "link")]
        sink: Option<String>,
        /// The enrolment link (`https://<sink>/e/<CODE>`).
        #[arg(long)]
        link: Option<String>,
    },
    /// Leave the service this computer is enrolled with: the service is
    /// told to stop, the key is set aside, queued uploads are dropped, and
    /// local history stays. Asks first unless --yes.
    #[command(visible_alias = "leave")]
    Unenrol {
        /// Do not ask for confirmation (required when not on a terminal).
        #[arg(long)]
        yes: bool,
    },
    /// Identity, enrolment, queue depth and last upload.
    Status,
    /// Whether this computer is already enrolled, read-only: exits 0 and
    /// names the device and service when it is, 3 when it is not.
    Enrolled,
    /// The current measurement snapshot, as JSON: the agent's own file,
    /// whose shape changes between releases. A program reads `stream`.
    Live,
    /// For a program on this computer: print `<key> <json>` lines, `live`
    /// (the reading now) and `recent` (the last half hour), once at start
    /// and again each time one changes, until its reader goes away. A
    /// versioned contract (spec/local-v1.md); while it runs the agent
    /// writes `live` every 2 s and `recent` every 5 s. Sends nothing.
    /// `apps`, named only, is the programs using the network (Linux):
    /// while it is read the agent reads them every 3 s.
    Stream {
        /// What to print: live, recent, apps; live and recent when none is
        /// named.
        #[arg(value_enum)]
        keys: Vec<local::stream::Key>,
        /// Seconds between looks at the files where the system cannot say
        /// when they change (on Linux it says, and this is the wait while
        /// the state folder is missing).
        #[arg(long, default_value_t = 1.0)]
        interval: f64,
        /// The contract version to print (spec/local-v1.md): 1.
        #[arg(long = "v", default_value_t = local::V)]
        v: u32,
    },
    /// The history, one row a minute or an hour, as one JSON document
    /// (spec/local-v1.md): the legs' p50, p95 and loss, the VPN and the
    /// network of each row. Reads only.
    Query {
        /// How far back: 90m, 24h, 7d, 365d (at most 24h by the minute, 370d
        /// by the hour).
        #[arg(long, default_value = "1h")]
        window: String,
        #[arg(long, value_enum, default_value = "minute")]
        resolution: local::history::Resolution,
        /// The contract version to print (spec/local-v1.md): 1.
        #[arg(long = "v", default_value_t = local::V)]
        v: u32,
    },
    /// The events (outages, disruptions, moves, …) of a window, as one JSON
    /// document (spec/local-v1.md). Reads only.
    Events {
        /// How far back: 90m, 24h, 7d (at most 7d).
        #[arg(long, default_value = "24h")]
        window: String,
        /// The contract version to print (spec/local-v1.md): 1.
        #[arg(long = "v", default_value_t = local::V)]
        v: u32,
    },
    /// The newest speed checks, as one JSON document (spec/local-v1.md).
    /// Reads only.
    Tests {
        /// How many, newest first: 1 to 200.
        #[arg(long, default_value_t = local::history::DEFAULT_TESTS)]
        limit: usize,
        /// The contract version to print (spec/local-v1.md): 1.
        #[arg(long = "v", default_value_t = local::V)]
        v: u32,
    },
    /// What this machine can measure, as JSON: the first thing to ask for.
    Doctor,
    /// Save a report file of the last hour (or 6 or 24) for someone else to
    /// read: the measurements, the networks used with their public
    /// addresses, and HopSense's reading of them (spec/report-v1.md). Your
    /// provider can open it at hopsense.net/report. Built from this
    /// machine's own history; nothing is sent. Prints where it was saved.
    Report {
        /// How far back to look: 1, 6 or 24 hours (1 unless --text, whose
        /// summary covers 24 unless told otherwise).
        #[arg(long)]
        hours: Option<u32>,
        /// Where to write the file; never over an existing one. Defaults to
        /// `hopsense-report-YYYY-MM-DD-HHMM.json.gz` in Downloads, or here.
        #[arg(long, conflicts_with = "text")]
        out: Option<PathBuf>,
        /// Print the plain-text summary instead of saving a file.
        #[arg(long)]
        text: bool,
    },
    /// Answer an AI assistant about this connection over the Model Context
    /// Protocol, on stdin and stdout, from this computer's own history. It
    /// sends nothing anywhere and writes nothing but for `run_speed_check`,
    /// which leaves the running agent a request for a speed check. Set it
    /// up with, for example, `claude mcp add -s user hopsense --
    /// hopsense-agent mcp`.
    Mcp,
    /// The skill that goes with `mcp`, for AI assistants: install | remove
    /// | status. It is put where Claude Code, Codex CLI, Gemini CLI,
    /// Cursor, opencode and VS Code read a person's own skills, and kept up
    /// to date with this program.
    Skill { verb: String },
    /// Start with the user's session: install | remove | status.
    Autostart {
        verb: String,
        /// Linux, with `install`: a machine with no desktop. The agent
        /// starts at boot, without the tray, and stays a server install
        /// when `autostart install` runs again.
        #[arg(long)]
        server: bool,
    },
    /// Open the details window, starting the agent first if it is not
    /// running (after Quit): what the desktop entry (Linux) and the
    /// Start-menu shortcut (Windows) run.
    #[cfg(any(target_os = "linux", windows))]
    Open,
    /// Take this program off the computer: leave the service it is
    /// enrolled with, stop the agent, remove what `autostart install`
    /// added and the program itself, and the local history only if asked.
    /// Asks first unless --yes. On Windows, use Settings > Apps.
    Uninstall {
        /// Do not ask: leave the service and keep the history (required
        /// when not on a terminal).
        #[arg(long)]
        yes: bool,
    },
    /// Update now: ask the running agent to install the newest version its
    /// service offers, as "Update and restart" in the menu does, and wait
    /// to say how it went. For a computer with no tray icon, or reached
    /// over SSH.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    Update,
    /// Whether this computer installs updates without asking: on | off |
    /// status. On is the default; off wins over an owner's or operator's
    /// "Update now" (design/updates.md).
    Updates { verb: String },
    /// Measurement modules beyond the always-on probes, and your choice for
    /// each: list | on <name>… | off <name>… | defaults nexthop | told
    /// nexthop. Your off wins over your provider and any default; on shows
    /// what a module reads and costs, and asks (design/modules.md).
    Modules {
        /// The verb and the modules it names; `list` when none.
        args: Vec<String>,
        /// `list` as one JSON document (spec/local-v1.md).
        #[arg(long)]
        json: bool,
        /// Agree to `on` without being asked (required when not on a
        /// terminal).
        #[arg(long)]
        yes: bool,
        /// The contract version to print with --json (spec/local-v1.md): 1.
        #[arg(long = "v", default_value_t = local::V)]
        v: u32,
    },
    /// Run a peak test: ask the running agent for the line's speed at its
    /// peak (up to 400 MB down and 200 MB up), and wait to say the figures.
    /// The peak test must be on (`modules on peak`); at most three an hour
    /// and 1.5 GB a day (design/modules.md).
    Peak {
        /// Leave the press for the agent and return at once.
        #[arg(long)]
        no_wait: bool,
    },
    /// Your own settings for this computer: get [<key>] | set <key>
    /// <value>. plan_down_mbps and plan_up_mbps (your plan, shown beside
    /// the speed and never scored), check_interval_min (the speed check
    /// less often than the service's schedule, never more), metered_checks
    /// (on: checks run on a phone's hotspot and a metered link too),
    /// tray_icon (Linux: off takes the icon out of the bar; `open` still
    /// opens HopSense), notify_outages, notify_wifi and notify_quality (the
    /// desktop notifications).
    Settings {
        /// `get`, `get <key>` or `set <key> <value>`; every setting when none.
        args: Vec<String>,
    },
    /// The licences of this program and of the software it is built with,
    /// where the build carries them (an engine; design/engine.md).
    Licenses,
    /// The compiled-in brand pack (`--iss` for the installer's defines).
    Brand {
        #[arg(long)]
        iss: bool,
    },
    /// Pieces of the macOS application bundle, for
    /// `agent/packaging/macos/package.sh`. Hidden: a packaging step, not
    /// something a subscriber runs.
    #[command(hide = true)]
    Bundle {
        /// Print `Contents/Info.plist` for this build's brand and version.
        #[arg(long)]
        info_plist: bool,
        /// Write the ten `.iconset` PNGs into this directory.
        #[arg(long, value_name = "DIR")]
        iconset: Option<PathBuf>,
    },
    /// Verify a Linux update archive against the release key compiled into
    /// this build, as the release job does before publishing. Hidden: a
    /// packaging step, the macOS helper's `--verify-archive`.
    #[cfg(target_os = "linux")]
    #[command(hide = true)]
    VerifyUpdate {
        archive: PathBuf,
        signature: PathBuf,
    },
}

#[derive(Subcommand)]
enum SupportCommand {
    /// Collect locally. Prints a preview unless --output names a new file.
    Collect {
        #[arg(long)]
        description: String,
        #[arg(long, default_value = "other")]
        category: String,
        #[arg(long, default_value_t = 1)]
        hours: u32,
        #[arg(long)]
        output: Option<PathBuf>,
        /// Read rotated agent logs from this directory instead of the platform default.
        #[arg(long)]
        log_dir: Option<PathBuf>,
    },
    /// Inspect a saved report without sending it.
    Preview {
        #[arg(long)]
        file: PathBuf,
    },
    /// Send the exact saved report to this device's assigned sink.
    Send {
        #[arg(long)]
        file: PathBuf,
        /// Confirms you reviewed the report and consent to sending it.
        #[arg(long)]
        consent: bool,
    },
}

/// `stream`, `query`, `events` and `tests`: the exit code, or `None` for
/// any other command.
fn local_cli(command: &Command, state_dir: &Path, log_level: Option<&str>) -> Option<i32> {
    use local::history::{self, Ctx, MAX_HOUR_WINDOW_S, MAX_WINDOW_S};
    let ctx = || Ctx {
        state_dir,
        now: hopsense_core::wire::unix_now(),
        tz_offset_s: platform::tz_offset_s().unwrap_or(0),
    };
    let window = |text: &str, max: i64| history::parse_window(text, max).map_err(|e| (2, e));
    let v = match command {
        Command::Stream { v, .. }
        | Command::Query { v, .. }
        | Command::Events { v, .. }
        | Command::Tests { v, .. } => *v,
        _ => return None,
    };
    if v != local::V {
        eprintln!(
            "This agent serves version {} of the local read interface, not {v}.",
            local::V
        );
        return Some(3);
    }
    Some(match command {
        Command::Stream { keys, interval, .. } => {
            local::stream::run(state_dir, keys, *interval, log_level)
        }
        Command::Query {
            window: w,
            resolution,
            ..
        } => history::print(
            window(w, MAX_HOUR_WINDOW_S).and_then(|s| history::query(&ctx(), s, *resolution)),
        ),
        Command::Events { window: w, .. } => {
            history::print(window(w, MAX_WINDOW_S).and_then(|s| history::events(&ctx(), s)))
        }
        Command::Tests { limit, .. } => history::print(history::tests(&ctx(), *limit)),
        _ => return None,
    })
}

fn support_cli(command: &SupportCommand, state_dir: &Path) -> i32 {
    use hopsense_core::support;
    let now = hopsense_core::wire::unix_now();
    let result = (|| -> Result<(), String> {
        match command {
            SupportCommand::Collect {
                description,
                category,
                hours,
                output,
                log_dir,
            } => {
                let report = support::collect(
                    state_dir,
                    &log_dir
                        .clone()
                        .unwrap_or_else(|| default_log_dir(state_dir)),
                    AGENT_VERSION,
                    category,
                    description,
                    *hours,
                    now,
                )?;
                if let Some(path) = output {
                    support::save(&report, path, now)?;
                    println!(
                        "Saved locally: {} ({}). Nothing was sent.",
                        path.display(),
                        report.id
                    );
                } else {
                    println!(
                        "{}",
                        String::from_utf8(report.bytes(now)?)
                            .map_err(|_| "Cannot display report.")?
                    );
                }
            }
            SupportCommand::Preview { file } => {
                let report = support::load_report(file, now)?;
                println!(
                    "{}",
                    String::from_utf8(report.bytes(now)?).map_err(|_| "Cannot display report.")?
                );
            }
            SupportCommand::Send { file, consent } => {
                if !consent {
                    return Err(
                        "Review the report with support preview, then use --consent to send it."
                            .into(),
                    );
                }
                let report = support::load_report(file, now)?;
                let receipt = support::send(&report, state_dir, now)?;
                println!(
                    "Report received: {}. Expires: {}.",
                    receipt.id, receipt.expires_at
                );
            }
        }
        Ok(())
    })();
    match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

/// A GUI-subsystem process on Windows has no console; attach to the one
/// that launched us (if any) so `status`, `live`, `doctor` print.
#[cfg(windows)]
fn attach_parent_console() {
    use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
    // SAFETY: no preconditions; failure means no parent console.
    let _ = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
}

/// The state directory is the user's alone: on Windows the ACL is reset to
/// the current user only (the Unix half is `0700`).
#[cfg(windows)]
fn restrict_dir_to_user(dir: &Path) {
    if let Ok(user) = std::env::var("USERNAME") {
        let _ = hopsense_core::platform::subprocess::run_bounded(
            &[
                "icacls.exe",
                &dir.to_string_lossy(),
                "/inheritance:r",
                "/grant:r",
                &format!("{user}:(OI)(CI)F"),
            ],
            std::time::Duration::from_secs(10),
            64 * 1024,
        );
    }
}

fn main() {
    let brand = brand();
    let bin = config::command_name();
    let parsed = {
        use clap::FromArgMatches;
        cli_command(&brand.name, &bin)
            .try_get_matches_from(launch_args())
            .and_then(|m| Cli::from_arg_matches(&m))
    };
    // An assistant talks to `mcp` over the pipes it started us with, and a
    // console attached here could take their place as the standard
    // handles. Every other command prints to the console it was typed in,
    // its errors and its help included.
    #[cfg(windows)]
    if !matches!(
        &parsed,
        Ok(Cli {
            command: Some(Command::Mcp),
            ..
        })
    ) {
        attach_parent_console();
    }
    let cli = parsed.unwrap_or_else(|e| e.exit());
    if cli.version {
        println!("{}", version_line(&brand.name));
        std::process::exit(0);
    }
    // Double-clicked in Finder, or opened from Launchpad, Spotlight or the
    // Dock: the bundle has no way to say `run`, so being inside one says
    // it, and it says a person opened the app. Every start HopSense makes
    // itself says `run` (the login item, an update, its own relaunches)
    // and stays as quiet as before; a person's opening shows a window.
    let opened = cli.command.is_none() && launched_from_bundle();
    let command = match cli.command {
        Some(c) => c,
        None if opened => Command::Run {
            headless: false,
            with_parent: false,
            parent_pid: None,
        },
        None => {
            let _ = cli_command(&brand.name, &bin).print_help();
            std::process::exit(2);
        }
    };
    let state_dir = cli
        .state_dir
        .clone()
        .unwrap_or_else(|| default_state_dir(&brand.slug));
    // Support collection must work on an uninstalled/broken agent without
    // creating state, changing permissions, opening history or minting a key.
    if let Command::Support { command } = &command {
        std::process::exit(support_cli(command, &state_dir));
    }
    // So must a report file: it reads the agent's files, and a computer with
    // no agent on it gets a file that says so, not a state directory.
    if let Command::Report {
        hours,
        out,
        text: false,
    } = &command
    {
        std::process::exit(report_file_cli(&state_dir, *hours, out.as_deref()));
    }
    // Nor may answering an assistant: it reads the agent's files and writes
    // nothing beside them, not even a log line (mcp.rs).
    if let Command::Mcp = &command {
        std::process::exit(mcp::serve_stdio(&state_dir, cli.log_level.as_deref()));
    }
    // Nor may the local read interface (spec/local-v1.md): it reads the
    // agent's files and writes only the stream's marks, into a folder that
    // is already there.
    if let Some(code) = local_cli(&command, &state_dir, cli.log_level.as_deref()) {
        std::process::exit(code);
    }
    // Nor may listing the modules: it reads the store if there is one.
    if let Command::Modules { args, json, v, .. } = &command {
        match modules::cli::parse(args) {
            Err(usage) => {
                eprintln!("{usage}");
                std::process::exit(2);
            }
            Ok(verb) if !modules::cli::writes(&verb) => {
                std::process::exit(modules_list(&state_dir, *json, *v));
            }
            Ok(_) => {}
        }
    }
    // Nor may reading the settings: it reads the store if there is one.
    if let Command::Settings { args } = &command {
        match settings::parse(args) {
            Err(usage) => {
                eprintln!("{usage}");
                std::process::exit(2);
            }
            Ok(settings::Verb::Get(only)) => {
                std::process::exit(settings_get(&state_dir, only));
            }
            Ok(_) => {}
        }
    }
    // Nor may taking the program away create the directory it then offers
    // to delete, or say it kept a history that was never there.
    if let Command::Uninstall { yes } = &command {
        if let Some(no) = brand.engine_refusal(config::DesktopCommand::Uninstall) {
            eprintln!("uninstall: {no}");
            std::process::exit(2);
        }
        std::process::exit(uninstall_cmd(
            &brand,
            &state_dir,
            cli.state_dir.as_deref(),
            cli.log_level.as_deref(),
            *yes,
        ));
    }
    // Nor may asking a running agent to update: with no state folder there
    // is no agent to ask, and making one says nothing true.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    if let Command::Update = &command {
        std::process::exit(update_cmd(&brand, &state_dir));
    }
    // Nor may pressing for a peak test: with no state folder there is no
    // agent to ask.
    if let Command::Peak { no_wait } = &command {
        std::process::exit(peak_cmd(&brand, &state_dir, *no_wait));
    }
    // Nor may `doctor`: it reports what is on the machine and must not create
    // a missing state directory (2026-12-05).
    // Nor may printing the licences.
    if let Command::Licenses = &command {
        std::process::exit(licenses_cmd());
    }
    if let Command::Doctor = &command {
        let exe = std::env::current_exe().unwrap_or_default();
        println!(
            "{}",
            serde_json::to_string_pretty(&doctor::report(&state_dir, &exe)).unwrap()
        );
        std::process::exit(0);
    }
    if let Err(e) = std::fs::create_dir_all(&state_dir) {
        eprintln!("cannot create {}: {e}", state_dir.display());
        std::process::exit(2);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&state_dir, std::fs::Permissions::from_mode(0o700));
    }
    #[cfg(windows)]
    restrict_dir_to_user(&state_dir);
    let config_path = cli
        .config
        .clone()
        .unwrap_or_else(|| state_dir.join("config.toml"));
    let mut cfg = AgentConfig::load(&config_path);
    if let Some(l) = &cli.log_level {
        cfg.log_level = l.clone();
    }

    let code = match command {
        #[cfg(windows)]
        Command::Setup { action } => windows_setup::run(action, &state_dir),
        Command::Support { .. }
        | Command::Uninstall { .. }
        | Command::Mcp
        | Command::Doctor
        | Command::Stream { .. }
        | Command::Query { .. }
        | Command::Events { .. }
        | Command::Tests { .. } => {
            unreachable!("handled before state initialization")
        }
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        Command::Update => unreachable!("handled before state initialization"),
        Command::Peak { .. } | Command::Licenses => {
            unreachable!("handled before state initialization")
        }
        // An engine is run by another program, which shows it: never a tray.
        Command::Run {
            headless,
            with_parent,
            parent_pid,
        } => run(
            cfg,
            &state_dir,
            headless || brand.engine,
            opened,
            with_parent.then_some(parent_pid),
        ),
        Command::Enrol { code, sink, link } => enrol_cmd(&cfg, &state_dir, code, sink, link),
        Command::Unenrol { yes } => unenrol_cmd(&cfg, &state_dir, yes),
        Command::Status => status(&state_dir),
        Command::Enrolled => enrolled(&state_dir),
        Command::Live => live(&state_dir),
        Command::Report { hours, .. } => report(&state_dir, hours.unwrap_or(24)),
        Command::Updates { verb } => updates_cmd(&state_dir, &verb),
        Command::Modules { args, yes, .. } => modules_cmd(&state_dir, &args, yes),
        Command::Settings { args } => settings_set(&state_dir, &args),
        Command::Skill { verb } if verb == "install" && brand.engine => {
            refused("skill", brand.engine_refusal(config::DesktopCommand::Skill))
        }
        Command::Skill { verb } => skill_cmd(&state_dir, &verb),
        #[cfg(any(target_os = "linux", windows))]
        Command::Open if brand.engine => {
            refused("open", brand.engine_refusal(config::DesktopCommand::Open))
        }
        #[cfg(any(target_os = "linux", windows))]
        Command::Open => launcher::open(&brand, &state_dir, cli.state_dir.as_deref()),
        Command::Autostart { verb, .. } if verb == "install" && brand.engine => refused(
            "autostart",
            brand.engine_refusal(config::DesktopCommand::Autostart),
        ),
        Command::Autostart { verb, server: true } => {
            autostart_server(&brand, &verb, cli.state_dir.as_deref())
        }
        Command::Autostart {
            verb,
            server: false,
        } => match autostart::Verb::parse(&verb) {
            Some(v) => {
                let exe = std::env::current_exe().unwrap_or_default();
                let custom = cli.state_dir.as_deref();
                let (code, lines) = autostart::run(v, &brand.name, &brand.slug, &exe, custom);
                for l in lines {
                    println!("{l}");
                }
                code
            }
            None => {
                eprintln!("autostart: install | remove | status");
                2
            }
        },
        #[cfg(target_os = "linux")]
        Command::VerifyUpdate { archive, signature } => {
            let read = |p: &std::path::Path, max: usize| -> Result<Vec<u8>, String> {
                let mut f = std::fs::File::open(p).map_err(|e| format!("{}: {e}", p.display()))?;
                match hopsense_core::wire::read_capped(&mut f, max) {
                    Ok((b, false)) => Ok(b),
                    Ok((_, true)) => Err(format!("{}: too large", p.display())),
                    Err(e) => Err(format!("{}: {e}", p.display())),
                }
            };
            let checked = linuxupdate::PUBLIC_KEY
                .ok_or_else(|| "this build carries no release key".to_string())
                .and_then(|key| {
                    let bytes = read(&archive, hopsense_core::wire::MAX_UPDATE_BYTES)?;
                    let sig = read(&signature, 4096)?;
                    linuxupdate::verify_signature(&bytes, &String::from_utf8_lossy(&sig), key)
                });
            match checked {
                Ok(()) => {
                    println!("verified: {}", archive.display());
                    0
                }
                Err(e) => {
                    eprintln!("verify-update: {e}");
                    1
                }
            }
        }
        Command::Bundle {
            info_plist,
            iconset,
        } => {
            let mut code = 2;
            if info_plist {
                print!(
                    "{}",
                    macbundle::info_plist(&brand, AGENT_VERSION, "hopsense-agent")
                );
                code = 0;
            }
            if let Some(dir) = iconset {
                match macbundle::write_iconset(&dir) {
                    Ok(files) => {
                        for f in files {
                            println!("{}", f.display());
                        }
                        code = 0;
                    }
                    Err(e) => {
                        eprintln!("iconset: {e}");
                        code = 2;
                    }
                }
            }
            if code == 2 {
                eprintln!("bundle: --info-plist and/or --iconset <DIR>");
            }
            code
        }
        Command::Brand { iss } => {
            if iss {
                print!("{}", brand.iss_defines(AGENT_VERSION));
            } else {
                println!("{}", serde_json::to_string_pretty(&brand).unwrap());
            }
            0
        }
    };
    std::process::exit(code);
}

/// The command line as this build names itself: its brand where the
/// help says HopSense, and the name it was started by where it says
/// `hopsense-agent` (design/engine.md, *Words*). HopSense's own is the
/// derived one, untouched.
fn cli_command(name: &str, bin: &str) -> clap::Command {
    use clap::CommandFactory;
    if name == "HopSense" && bin == "hopsense-agent" {
        return Cli::command();
    }
    rebrand(Cli::command(), name, bin)
        .name(bin.to_string())
        .bin_name(bin.to_string())
}

/// Every about and help text of `cmd` and its subcommands, with the
/// brand's name and the command's.
fn rebrand(mut cmd: clap::Command, name: &str, bin: &str) -> clap::Command {
    let say = |s: &clap::builder::StyledStr| {
        s.to_string()
            .replace("hopsense-agent", bin)
            .replace("HopSense", name)
    };
    if let Some(a) = cmd.get_about().map(say) {
        cmd = cmd.about(a);
    }
    if let Some(a) = cmd.get_long_about().map(say) {
        cmd = cmd.long_about(a);
    }
    cmd.mut_args(|mut arg| {
        if let Some(h) = arg.get_help().map(say) {
            arg = arg.help(h);
        }
        if let Some(h) = arg.get_long_help().map(say) {
            arg = arg.long_help(h);
        }
        arg
    })
    .mut_subcommands(|sub| rebrand(sub, name, bin))
}

/// `licenses`: the licence texts an engine carries inside itself, ours
/// and the third-party notices; a build whose package carries the files
/// beside it says so.
fn licenses_cmd() -> i32 {
    match config::licences() {
        Some(text) => {
            // Read through a pager or `head` that leaves early: no panic.
            use std::io::Write;
            let _ = std::io::stdout().lock().write_all(text.as_bytes());
            0
        }
        None => {
            println!(
                "This build's licences are in the package it came in: LICENSE-MIT, LICENSE-APACHE and THIRD-PARTY-LICENSES.txt."
            );
            0
        }
    }
}

/// An engine's refusal of a desktop install's command: said, and 2.
fn refused(command: &str, words: Option<String>) -> i32 {
    eprintln!("{command}: {}", words.unwrap_or_default());
    2
}

/// What to print when the lock is already held: which process holds it and
/// the one command that stops it. `pid` is whatever the lock file names,
/// which is the running agent's own, or `None` for a lock written before
/// this version.
fn lock_busy_message(lock_path: &Path, pid: Option<u32>, brand: &config::Brand) -> String {
    let who = match pid {
        Some(p) => format!("{} is already running (pid {p})", brand.name),
        None => format!("another {} is already running", brand.name),
    };
    let label = autostart::launch_agent_label(&brand.slug);
    let stop = if cfg!(target_os = "macos") {
        match pid {
            Some(p) => format!(
                "stop it with `launchctl bootout gui/$(id -u)/{label}` if it started at login, or `kill {p}`"
            ),
            None => format!("stop it with `launchctl bootout gui/$(id -u)/{label}`"),
        }
    } else if cfg!(windows) {
        match pid {
            Some(p) => format!(
                "stop it from the {} tray icon (Quit), or with `taskkill /PID {p}`",
                brand.name
            ),
            None => format!("stop it from the {} tray icon (Quit)", brand.name),
        }
    } else {
        match pid {
            Some(p) => format!("stop it with `kill {p}`"),
            None => "stop the running agent first".to_string(),
        }
    };
    format!(
        "{who} and holds {}; {stop}. Only one agent may run per state directory.",
        lock_path.display()
    )
}

/// The arguments to parse. LaunchServices appends `-psn_0_<n>` when it
/// starts an application bundle, which is not ours and is not an error.
fn launch_args() -> Vec<std::ffi::OsString> {
    std::env::args_os()
        .filter(|a| !a.to_string_lossy().starts_with("-psn_"))
        .collect()
}

/// True when this binary is the executable of a macOS `.app`. A bundle
/// cannot pass arguments to its executable, so an argument-less start from
/// inside one is a launch, not a mistake: it means `run`.
fn launched_from_bundle() -> bool {
    if !cfg!(target_os = "macos") {
        return false;
    }
    std::env::current_exe()
        .ok()
        .and_then(|exe| macbundle::bundle_of(&exe))
        .is_some()
}

/// `opened`: a person opened the app (`launched_from_bundle`, no
/// arguments) rather than its login item or HopSense itself starting it.
/// `autostart install --server`: a machine with no desktop, started at boot.
fn autostart_server(brand: &config::Brand, verb: &str, custom: Option<&Path>) -> i32 {
    if verb != "install" {
        eprintln!("autostart: --server goes with install; remove and status read either kind");
        return 2;
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let exe = std::env::current_exe().unwrap_or_default();
        let (code, lines) = autostart::install_server(&brand.name, &brand.slug, &exe, custom);
        for l in lines {
            println!("{l}");
        }
        code
    }
    #[cfg(any(windows, target_os = "macos"))]
    {
        let _ = (brand, custom);
        eprintln!("autostart: --server is for Linux");
        2
    }
}

/// `parent`: `--with-parent`, with the pid `--parent-pid` named, if it did.
fn run(
    cfg: AgentConfig,
    state_dir: &Path,
    headless: bool,
    opened: bool,
    parent: Option<Option<i32>>,
) -> i32 {
    let log_dir = default_log_dir(state_dir);
    let _ = std::fs::create_dir_all(&log_dir);
    logger::init(&cfg.log_level, Some(&log_dir.join("agent.log")));
    // Bound to the program that started it (design/engine.md): asked
    // before the lock and before anything is written but this one line,
    // so an engine whose program is already gone takes nothing and
    // measures nothing.
    let bound = match parent {
        None => None,
        Some(Some(named)) => match parent::bind_named(named) {
            Ok(b) => Some(b),
            Err(why) => {
                log::warn!("run --parent-pid: {why}; not starting");
                return parent::EXIT_PARENT_GONE;
            }
        },
        Some(None) => match parent::bind() {
            Ok(b) => Some(b),
            Err(why) => {
                log::warn!("run --with-parent: {why}; not starting");
                return 2;
            }
        },
    };
    hopsense_core::support::install_panic_record(state_dir.to_path_buf(), "agent");
    // One daemon per state directory.
    let lock_path = state_dir.join("agent.lock");
    let lock_file = match std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)
    {
        Ok(f) => f,
        Err(e) => {
            log::error!("lock {}: {e}", lock_path.display());
            return 2;
        }
    };
    let mut lock = fd_lock::RwLock::new(lock_file);
    let mut guard = match lock.try_write() {
        Ok(g) => g,
        Err(_) => {
            // Correct, but "another agent holds a file" is not something a
            // person can act on. Name the process and how to stop it.
            let pid = std::fs::read_to_string(&lock_path)
                .ok()
                .and_then(|s| s.trim().parse::<u32>().ok());
            // A person opened a copy macOS does not know as the running one
            // (the disk image's, beside the installed app): the running
            // copy shows its window, as when the app is opened again.
            if opened {
                let name = brand().name;
                let who = match pid {
                    Some(p) => format!("{name} is already running (pid {p})"),
                    None => format!("another {name} is already running"),
                };
                return match opened::ask(state_dir, hopsense_core::probe::wall_now()) {
                    Ok(()) => {
                        log::info!("{who}; asked it to show its window");
                        0
                    }
                    Err(e) => {
                        log::error!("{who}; could not ask it to show its window: {e}");
                        3
                    }
                };
            }
            // An engine's program starts it again while the last one still
            // holds the lock (a shell reload's overlap): expected, so a
            // warning, and once for each holder rather than each retry.
            if brand().engine {
                if yielding::busy_first_told(state_dir, pid) {
                    log::warn!("{}", lock_busy_message(&lock_path, pid, &brand()));
                }
                return 3;
            }
            log::error!("{}", lock_busy_message(&lock_path, pid, &brand()));
            return 3;
        }
    };
    // An engine gives way to the agents its pack names (design/engine.md):
    // asked after its own lock, so "another engine runs" (3) is said first
    // and the two answers never mix; a start that goes ahead takes away
    // the record of the last time it gave way.
    let pack = brand();
    let yield_targets = yielding::targets(&pack);
    if !yield_targets.is_empty() {
        if let Some((t, h)) = yielding::first_held(&yield_targets, &lock_path) {
            let at = hopsense_core::probe::wall_now() as i64;
            yielding::give_way(
                state_dir,
                &pack.name,
                &t,
                h,
                yielding::When::Start,
                at,
                None,
            );
            return yielding::EXIT_YIELDED;
        }
        yielding::clear_record(state_dir);
    }
    if pack.engine {
        yielding::busy_clear(state_dir);
    }
    // Whoever comes next reads this to name us. Best effort: a lock we
    // hold with no pid in it is still a lock.
    {
        use std::io::{Seek, Write};
        let f: &mut std::fs::File = &mut guard;
        let _ = f.set_len(0);
        let _ = f.rewind();
        let _ = writeln!(f, "{}", std::process::id());
        let _ = f.flush();
    }
    #[cfg(target_os = "macos")]
    {
        // launchd ran this job as `ProcessType Background` until 2026-09-20,
        // and macOS gives a background process low-priority, delay-based
        // TCP: a MacBook Air's checks read 26–68 Mbps on a 300 Mbps line.
        // A measurement agent never asks for a lower priority than the
        // traffic it measures: it is a standard process. The spawn type
        // cannot be left from inside, so an agent launchd spawned as
        // background mends its plist and
        // re-bootstraps its job: this instance ends within a second and the
        // next is standard. The same for a job launchd keeps alive after
        // any exit, which made Quit start the agent again within seconds
        // (until 2026-10-12).
        // The login item, written once from an Applications folder: no Mac
        // installed from the disk image had one (2026-10-06, `macinstall`).
        if let Some(what) = macinstall::adopt_login_item(&brand(), state_dir) {
            log::info!("{what}");
        }
        if let Some(what) = autostart::leave_background(&brand().slug, state_dir) {
            log::info!("launch agent: {what}");
        }
    }
    // Units written before 2026-10-08 gave the agent a private /tmp, which
    // a browser it starts without a desktop portal inherited, hiding the
    // running browser's singleton socket. An update restarts the unit
    // without rewriting it, so the agent mends the file itself.
    #[cfg(target_os = "linux")]
    if !pack.engine
        && let Some(what) = autostart::share_tmp(&pack.slug)
    {
        log::info!("systemd unit: {what}");
    }
    // Entries written before 2026-10-12 opened the panel alone, so after
    // Quit the application opened onto a stopped agent with no way to
    // start it. Mended the same way.
    #[cfg(target_os = "linux")]
    if !pack.engine
        && let Some(what) = autostart::open_from_entry(&pack, state_dir)
    {
        log::info!("desktop entry: {what}");
    }
    // The assistants' copies of the skill `skill install` wrote follow
    // this build's (`skill.rs`); nothing is written where none was, and
    // an engine, which installs none, writes none.
    if !pack.engine {
        match skill::refresh(state_dir) {
            Ok(done) => {
                for d in done {
                    log::info!("skill: {d:?}");
                }
            }
            Err(e) => log::warn!("skill: {e}"),
        }
    }
    let running = Arc::new(AtomicBool::new(true));
    {
        let r = running.clone();
        if let Err(e) = ctrlc::set_handler(move || {
            r.store(false, Ordering::SeqCst);
            #[cfg(all(target_os = "linux", feature = "tray-linux"))]
            tray::platform::wake_shutdown();
        }) {
            log::warn!("signal handler: {e}");
        }
    }
    // Windows: the app's ID for its toasts, set and registered before the
    // measurement thread can raise a notice and before any window exists,
    // with the tray or without (desktop.rs). macOS asks its question once
    // the menu-bar item is up, in the tray's `Ui::new`.
    #[cfg(windows)]
    desktop::prepare(state_dir);
    #[cfg(any(
        windows,
        target_os = "macos",
        all(target_os = "linux", feature = "tray-linux")
    ))]
    if !headless {
        return tray::platform::run(cfg, state_dir.to_path_buf(), running, opened);
    }
    let _ = headless;
    // A running engine asks once a minute and before heavy work, and stops
    // the loop as a signal does when one of the agents it gives way to has
    // started; a watch that cannot start ends the start (yielding::arm).
    let yielded = Arc::new(AtomicBool::new(false));
    let gate = (!yield_targets.is_empty()).then(|| {
        Arc::new(yielding::Gate::new(
            yield_targets,
            lock_path.clone(),
            state_dir.to_path_buf(),
            pack.name.clone(),
            running.clone(),
            yielded.clone(),
        ))
    });
    if let Some(g) = &gate
        && let Err(code) = yielding::arm(g.clone(), yielding::WATCH_EVERY, yielding::watch_thread())
    {
        return code;
    }
    // The program that started it ending stops the loop the same way.
    if let Some(b) = bound
        && let Err(code) = parent::arm(
            b,
            running.clone(),
            Arc::new(AtomicBool::new(false)),
            parent::watch_thread(),
        )
    {
        return code;
    }
    match Daemon::new(cfg, state_dir, running) {
        Ok(mut d) => {
            d.set_yield_gate(gate);
            d.run();
            if yielded.load(Ordering::SeqCst) {
                yielding::EXIT_YIELDED
            } else {
                0
            }
        }
        Err(e) => {
            log::error!("cannot start: {e}");
            1
        }
    }
}

/// The status the tray's event loop on macOS and Windows ends the process
/// with: the measurement loop's own, 1 when it could not start, because
/// launchd's `KeepAlive` and the Windows logon task restart the agent only
/// after a failure, as systemd does the Linux tray's. An end a person asked
/// for, Quit or the move of the app to Applications, is 0 whatever the
/// measurement said: a restart would undo it.
#[cfg(any(windows, target_os = "macos", test))]
fn tray_exit_code(asked_to_end: bool, measurement: i32) -> i32 {
    if asked_to_end { 0 } else { measurement }
}

/// The CLI's front door. Everything it does beyond reading arguments and
/// printing is in `enrol::perform`, which the tray's dialog also calls, so
/// the two cannot drift on what enrolment does or how it fails.
fn enrol_cmd(
    cfg: &AgentConfig,
    state_dir: &Path,
    code: Option<String>,
    sink: Option<String>,
    link: Option<String>,
) -> i32 {
    logger::init(&cfg.log_level, None);
    let entry = match (link, code) {
        (Some(l), _) => l,
        (None, Some(c)) => c,
        (None, None) => {
            eprintln!("enrol needs --link, or --code with --sink");
            return 2;
        }
    };
    let (sink, code) = match enrol::resolve(&entry, sink.as_deref()) {
        Ok(v) => v,
        Err(why) => {
            eprintln!("{why}");
            return 2;
        }
    };
    match enrol::perform(state_dir, &sink, &code) {
        Ok(done) => {
            println!("enrolled as {} with {}", done.device_id, done.tenant);
            println!(
                "probe config v{} ({} internet, {} edge instrument(s))",
                done.probe_config_version, done.internet_instruments, done.edge_instruments
            );
            if let Some(url) = done.dashboard_url {
                println!("dashboard: {url}");
            }
            println!(
                "a running agent picks this up within ten seconds; if none is running, start it"
            );
            0
        }
        Err(why) => {
            eprintln!("enrolment failed: {why}");
            1
        }
    }
}

/// The CLI's door to leaving. Everything it decides is in `leave::cli`,
/// which is tested with a fake terminal and a simulated running loop.
fn unenrol_cmd(cfg: &AgentConfig, state_dir: &Path, yes: bool) -> i32 {
    use std::io::IsTerminal;
    logger::init(&cfg.log_level, None);
    let stdin = std::io::stdin();
    let interactive = stdin.is_terminal();
    let mut input = stdin.lock();
    let (mut out, mut err) = (std::io::stdout(), std::io::stderr());
    leave::cli::unenrol(
        state_dir,
        yes,
        &brand().name,
        &mut leave::cli::Console {
            interactive,
            input: &mut input,
            out: &mut out,
            err: &mut err,
        },
        &mut leave::cli::World {
            now: &mut hopsense_core::probe::wall_now,
            sleep: &mut std::thread::sleep,
            direct: &mut leave::perform,
        },
    )
}

/// `skill install | remove | status` (`skill.rs`): the skill that goes with
/// `mcp`, in the folders where assistants read a person's own skills.
fn skill_cmd(state_dir: &Path, verb: &str) -> i32 {
    let Some(home) = dirs::home_dir() else {
        eprintln!("skill: this account has no home folder to put it in");
        return 1;
    };
    match autostart::Verb::parse(verb) {
        Some(autostart::Verb::Install) => match skill::install(&home, state_dir) {
            Ok(lines) => {
                for l in lines {
                    println!("{l}");
                }
                0
            }
            Err(e) => {
                eprintln!("skill: {e}");
                1
            }
        },
        Some(autostart::Verb::Remove) => match skill::remove(&home, state_dir) {
            Ok(lines) => {
                for l in lines {
                    println!("{l}");
                }
                0
            }
            Err(lines) => {
                for l in lines {
                    eprintln!("{l}");
                }
                1
            }
        },
        Some(autostart::Verb::Status) => {
            for l in skill::status(&home, state_dir) {
                println!("{l}");
            }
            0
        }
        None => {
            eprintln!("skill: install | remove | status");
            2
        }
    }
}

/// The CLI's door to uninstalling. Everything it decides is in
/// `uninstall::run`, tested with a fake terminal on temporary directories;
/// here are the real terminal, the real leave and the real `autostart
/// remove`. `given` is the `--state-dir` the person named, if any.
fn uninstall_cmd(
    brand: &config::Brand,
    state_dir: &Path,
    given: Option<&Path>,
    log_level: Option<&str>,
    yes: bool,
) -> i32 {
    use std::io::IsTerminal;
    // Warnings only: a leave logs what it did at info, between the lines
    // this command prints one step at a time.
    logger::init(log_level.unwrap_or("warn"), None);
    let exe = std::env::current_exe().unwrap_or_default();
    let home = dirs::home_dir();
    let stdin = std::io::stdin();
    let interactive = stdin.is_terminal();
    let mut input = stdin.lock();
    let (mut out, mut err) = (std::io::stdout(), std::io::stderr());
    uninstall::run(
        yes,
        &uninstall::Install {
            os: uninstall::Os::current(),
            as_root: uninstall::running_as_root(),
            brand: &brand.name,
            slug: &brand.slug,
            exe: &exe,
            state_dir,
            state_dir_given: given.is_some(),
            home: home.as_deref(),
        },
        &mut leave::cli::Console {
            interactive,
            input: &mut input,
            out: &mut out,
            err: &mut err,
        },
        &mut uninstall::World {
            leave: &mut |dir, console| {
                leave::cli::leave_now(
                    dir,
                    &brand.name,
                    console,
                    &mut leave::cli::World {
                        now: &mut hopsense_core::probe::wall_now,
                        sleep: &mut std::thread::sleep,
                        direct: &mut leave::perform,
                    },
                )
            },
            unregister: &mut || {
                autostart::run(
                    autostart::Verb::Remove,
                    &brand.name,
                    &brand.slug,
                    &exe,
                    given,
                )
            },
        },
    )
}

/// A report file (`report/1`, spec/report-v1.md, 2026-09-28): gathered from
/// this machine's own files without starting a probe, creating state or
/// minting an identity, gzipped, and written where the person will find it
/// — `--out`, else the Downloads folder, else the current directory — under
/// a name that never replaces another file. Prints the path.
fn report_file_cli(state_dir: &Path, hours: Option<u32>, out: Option<&Path>) -> i32 {
    use hopsense_core::reportfile;
    let result = (|| -> Result<PathBuf, String> {
        let report = report_file(state_dir, hours.unwrap_or(reportfile::HOURS[0]))?;
        match out {
            Some(path) => reportfile::write_gz(&report, path).map(|()| path.to_path_buf()),
            None => {
                let downloads = dirs::download_dir().filter(|d| d.is_dir());
                reportfile::save_in(&report, &downloads.unwrap_or_else(|| PathBuf::from(".")))
            }
        }
    })();
    match result {
        Ok(path) => {
            println!("{}", path.display());
            0
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

/// The report file over the last `hours`, from this machine's own files,
/// with no support report inside it: what the CLI writes, and the tray's
/// "Download a report" where there is no panel to choose a window in.
fn report_file(state_dir: &Path, hours: u32) -> Result<hopsense_core::reportfile::Report, String> {
    use hopsense_core::reportfile;
    let inputs = reportfile::gather(
        state_dir,
        hours,
        hopsense_core::wire::unix_now(),
        platform::tz_offset_s().unwrap_or(0),
        AGENT_VERSION,
        &brand().name,
        None,
    )?;
    Ok(reportfile::build(&inputs))
}

/// The plain-text report (`report --text`), read from the store: no probes
/// are started, nothing is uploaded, and a running agent is not disturbed
/// (the store is in WAL mode, so a reader is welcome beside it).
fn report(state_dir: &Path, hours: u32) -> i32 {
    logger::init("warn", None);
    let store = match Store::open(&state_dir.join("history.db")) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("cannot read the local history: {e}");
            return 1;
        }
    };
    let identity = match Identity::load_or_create(state_dir) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("identity: {e}");
            return 1;
        }
    };
    let now = hopsense_core::probe::wall_now();
    print!(
        "{}",
        reportbuild::report_from_store(
            &store,
            &identity,
            now,
            hours.max(1) as f64 * 3600.0,
            platform::tz_offset_s().unwrap_or(0),
        )
    );
    0
}

/// The CLI's door to `update`. Everything it decides is in
/// `updateask::update`, tested with a fake terminal and clock; here are the
/// real ones and the agent's lock.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn update_cmd(brand: &config::Brand, state_dir: &Path) -> i32 {
    let (mut out, mut err) = (std::io::stdout(), std::io::stderr());
    updateask::update(
        state_dir,
        &brand.name,
        &mut updateask::Console {
            out: &mut out,
            err: &mut err,
        },
        &mut updateask::World {
            now: &mut hopsense_core::probe::wall_now,
            sleep: &mut std::thread::sleep,
            running: &mut updateask::agent_running,
        },
    )
}

/// The CLI's door to `peak`: the real terminal, clock and snapshot
/// around `modules::peak_cli::peak`.
fn peak_cmd(brand: &config::Brand, state_dir: &Path, no_wait: bool) -> i32 {
    use modules::peak_cli as pc;
    let (mut out, mut err) = (std::io::stdout(), std::io::stderr());
    pc::peak(
        state_dir,
        &brand.name,
        pc::Args { no_wait },
        &mut pc::Console {
            out: &mut out,
            err: &mut err,
        },
        &mut pc::World {
            now: &mut hopsense_core::probe::wall_now,
            sleep: &mut std::thread::sleep,
            running: &mut doctor::agent_running,
            live: &mut pc::live_now,
        },
    )
}

fn updates_cmd(state_dir: &Path, verb: &str) -> i32 {
    let store = match Store::open(&state_dir.join("history.db")) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("updates: {e}");
            return 1;
        }
    };
    let set = match verb {
        "on" => Some(true),
        "off" => Some(false),
        "status" => None,
        _ => {
            eprintln!("updates: on | off | status");
            return 2;
        }
    };
    if let Some(on) = set
        && let Err(e) = autoupdate::set_allowed(&store, on)
    {
        eprintln!("updates: {e}");
        return 1;
    }
    println!(
        "{}",
        if autoupdate::allowed(&store) {
            "updates install automatically, and when your provider or household asks"
        } else {
            "updates are turned off: nothing installs without you, and with no account nothing is asked"
        }
    );
    0
}

/// `settings` and `settings get [<key>]`: `key value` lines. Reads only:
/// a computer with no history has chosen nothing, and no folder is made.
fn settings_get(state_dir: &Path, only: Option<settings::Key>) -> i32 {
    if only.is_some_and(|k| !k.here()) {
        eprintln!("settings: {}", settings::NO_TRAY_ICON_HERE);
        return 2;
    }
    let db = state_dir.join("history.db");
    let chosen = if db.exists() {
        match Store::open_read_only(&db) {
            Ok(store) => settings::All::load(&store),
            Err(e) => {
                eprintln!("settings: the history could not be read: {e}");
                return 1;
            }
        }
    } else {
        settings::All::default()
    };
    for line in settings::lines(&chosen, only) {
        println!("{line}");
    }
    0
}

/// `settings set <key> <value>`: written to the store's meta; the running
/// agent reads it again within a few seconds.
fn settings_set(state_dir: &Path, args: &[String]) -> i32 {
    let Ok(settings::Verb::Set(key, value)) = settings::parse(args) else {
        eprintln!("{}", settings::USAGE);
        return 2;
    };
    let store = match Store::open(&state_dir.join("history.db")) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("settings: {e}");
            return 1;
        }
    };
    let chosen = match settings::All::load(&store).with(key, &value) {
        Ok(s) => s,
        Err(why) => {
            eprintln!("settings: {why}");
            return 2;
        }
    };
    if let Err(e) = chosen.save(&store, key) {
        eprintln!("settings: {e}");
        return 1;
    }
    for line in settings::lines(&chosen, Some(key)) {
        println!("{line}");
    }
    if key == settings::Key::TrayIcon {
        println!("{}", settings::tray_icon_said(&chosen.local));
    }
    0
}

/// `modules` and `modules list`: the lines, or with `--json` the local-v1
/// document. Reads only: no state folder is made.
fn modules_list(state_dir: &Path, json: bool, v: u32) -> i32 {
    if json && v != local::V {
        eprintln!(
            "This agent serves version {} of the local read interface, not {v}.",
            local::V
        );
        return 3;
    }
    let here = hopsense_core::modules::Here::this(modules::server_install());
    let doc = match modules::cli::doc(state_dir, here, local::V) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("modules: {e}");
            return 1;
        }
    };
    if json {
        println!("{}", serde_json::to_string(&doc).unwrap_or_default());
    } else {
        for line in modules::cli::lines(&doc) {
            println!("{line}");
        }
    }
    0
}

/// `modules on|off|defaults nexthop|told nexthop`: written to the store's
/// meta, as `updates` is; the running agent reads it again within a
/// second or two.
fn modules_cmd(state_dir: &Path, args: &[String], yes: bool) -> i32 {
    use std::io::IsTerminal;
    let verb = match modules::cli::parse(args) {
        Ok(v) => v,
        Err(usage) => {
            eprintln!("{usage}");
            return 2;
        }
    };
    let store = match Store::open(&state_dir.join("history.db")) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("modules: {e}");
            return 1;
        }
    };
    let stdin = std::io::stdin();
    let interactive = stdin.is_terminal();
    let mut input = stdin.lock();
    let (mut out, mut err) = (std::io::stdout(), std::io::stderr());
    modules::cli::act(
        &store,
        hopsense_core::modules::Here::this(modules::server_install()),
        &verb,
        yes,
        hopsense_core::wire::unix_now(),
        &mut leave::cli::Console {
            interactive,
            input: &mut input,
            out: &mut out,
            err: &mut err,
        },
    )
}

/// What `install.sh` asks after copying the binaries, so it tells a person
/// to paste a setup link only when this computer is not enrolled: an upgrade
/// printed the enrolment instructions to someone enrolled for days
/// (2026-09-13). Read-only, unlike `status`, which creates an identity on a
/// computer that has none.
fn enrolled(state_dir: &Path) -> i32 {
    let (code, line) = enrolled_line(Identity::load(state_dir));
    if code == 0 {
        println!("{line}");
    } else {
        eprintln!("{line}");
    }
    code
}

fn enrolled_line(identity: std::io::Result<Option<Identity>>) -> (i32, String) {
    match identity {
        Ok(Some(i)) if i.enrolled() => (
            0,
            format!(
                "enrolled as {} with {}",
                i.device_id.as_deref().unwrap_or_default(),
                i.sink_url.as_deref().unwrap_or_default()
            ),
        ),
        Ok(_) => (3, "not enrolled".into()),
        Err(e) => (1, format!("identity: {e}")),
    }
}

fn status(state_dir: &Path) -> i32 {
    let live_dir = hopsense_core::statedir::live_dir(state_dir);
    let identity = match Identity::load_or_create(state_dir) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("identity: {e}");
            return 1;
        }
    };
    let store = match Store::open(&state_dir.join("history.db")) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("store: {e}");
            return 1;
        }
    };
    let get = |k: &str| store.meta_get(k).ok().flatten().filter(|v| !v.is_empty());
    let update = UpdateNotice::load(&store);
    let failures: u32 = get(daemon::META_UPLOAD_FAILURES)
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let failing_since: Option<i64> =
        get(daemon::META_UPLOAD_FAILING_SINCE).and_then(|v| v.parse().ok());
    let out = serde_json::json!({
        "brand": brand().name,
        "agent_version": AGENT_VERSION,
        "spec_version": hopsense_core::SPEC_VERSION,
        "state_dir": state_dir,
        "live_dir": live_dir,
        "public_key": identity.public_key_str(),
        "enrolled": identity.enrolled(),
        "device_id": identity.device_id,
        "sink": identity.sink_url,
        "tenant": get(daemon::META_TENANT),
        "dashboard_url": get(daemon::META_DASHBOARD_URL),
        "probe_config_version": get(daemon::META_PROBE_CONFIG)
            .and_then(|j| serde_json::from_str::<serde_json::Value>(&j).ok())
            .and_then(|v| v.get("version").cloned()),
        "queue_len": store.queue_len().unwrap_or(0),
        "last_upload_ts": get(daemon::META_LAST_UPLOAD).and_then(|s| s.parse::<i64>().ok()),
        "last_upload_error": get(daemon::META_LAST_UPLOAD_ERROR),
        "upload_failures": failures,
        "upload_failing_since": failing_since,
        "sink_unreachable": if failures > UNREACHABLE_AFTER_FAILURES {
            Some(unreachable_text(failing_since.unwrap_or(0), failures))
        } else {
            None
        },
        "last_minute_ts": store.last_minute().ok().flatten().map(|r| r.ts),
        "last_content_ts": get(daemon::META_LAST_CONTENT).and_then(|s| s.parse::<i64>().ok()),
        "update": update.as_ref().map(|u| serde_json::json!({
            "latest": u.latest,
            "available": u.available(AGENT_VERSION),
            "required": u.required(AGENT_VERSION),
            "download_url": u.download_url,
            "min_supported": u.min_supported,
            "checked_ts": u.checked_ts,
        })),
        "running": live_dir.join(hopsense_core::statedir::LIVE_FILE).exists(),
    });
    if !identity.enrolled() {
        println!("not enrolled (state dir: {})", state_dir.display());
    }
    println!("{}", serde_json::to_string_pretty(&out).unwrap());
    0
}

/// The most of `live.json` `live` reads, as `doctor` does.
const LIVE_MAX_BYTES: usize = 1024 * 1024;

fn live(state_dir: &Path) -> i32 {
    let path =
        hopsense_core::statedir::live_dir(state_dir).join(hopsense_core::statedir::LIVE_FILE);
    let read = std::fs::File::open(&path)
        .and_then(|mut f| hopsense_core::wire::read_capped(&mut f, LIVE_MAX_BYTES));
    match read.map(|(bytes, over)| (String::from_utf8(bytes), over)) {
        Ok((_, true)) => {
            eprintln!(
                "the live snapshot at {} is larger than {} KB; not shown",
                path.display(),
                LIVE_MAX_BYTES / 1024
            );
            1
        }
        Ok((Ok(text), false)) => {
            // The file is compact; a person reads it laid out.
            let shown = serde_json::from_str::<serde_json::Value>(&text)
                .ok()
                .and_then(|v| serde_json::to_string_pretty(&v).ok())
                .unwrap_or(text);
            println!("{shown}");
            0
        }
        Ok((Err(_), false)) | Err(_) => {
            eprintln!(
                "no live snapshot at {}; is the agent running?",
                path.display()
            );
            1
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn enrolled_answers_from_the_identity_and_never_creates_one() {
        let dir = tempfile::tempdir().unwrap();
        // Nothing on disk: not enrolled, and nothing written.
        assert_eq!(super::enrolled_line(Identity::load(dir.path())).0, 3);
        assert!(
            std::fs::read_dir(dir.path()).unwrap().next().is_none(),
            "a check wrote an identity"
        );
        // An identity that never enrolled (local-only use): not enrolled.
        let mut id = Identity::load_or_create(dir.path()).unwrap();
        assert_eq!(super::enrolled_line(Identity::load(dir.path())).0, 3);
        id.set_enrolment("d_TEST", "https://sink.example").unwrap();
        let (code, line) = super::enrolled_line(Identity::load(dir.path()));
        assert_eq!(
            (code, line.as_str()),
            (0, "enrolled as d_TEST with https://sink.example")
        );
        let cli = Cli::try_parse_from(["hopsense-agent", "enrolled"]).unwrap();
        assert!(matches!(cli.command, Some(Command::Enrolled)));
    }

    /// On macOS and Windows the tray's event loop ended every run with 0,
    /// so a measurement loop that could not start ("cannot start: database
    /// is locked", 2026-10-18) left the process stopped for good: launchd
    /// and the logon task restart only after a failure. Only Linux's tray
    /// returned the measurement's 1.
    #[test]
    fn a_tray_whose_measurement_could_not_start_ends_as_a_failure_unless_asked_to_end() {
        assert_eq!(tray_exit_code(false, 1), 1, "restarted by its supervisor");
        assert_eq!(tray_exit_code(false, 0), 0, "a signal after a good start");
        assert_eq!(tray_exit_code(true, 1), 0, "a Quit is never restarted");
        assert_eq!(tray_exit_code(true, 0), 0);
    }

    use super::*;

    /// The shapes every script and the installer rely on. A global option
    /// before the subcommand must parse: `args_conflicts_with_subcommands`
    /// once broke `--state-dir X run` and nothing caught it.
    #[test]
    fn cli_accepts_global_options_before_a_subcommand_and_a_bare_version() {
        let cli = Cli::try_parse_from(["hopsense-agent", "--state-dir", "/x", "run", "--headless"])
            .expect("global option then subcommand");
        assert!(matches!(
            cli.command,
            Some(Command::Run {
                headless: true,
                with_parent: false,
                parent_pid: None,
            })
        ));
        assert_eq!(cli.state_dir.as_deref(), Some(std::path::Path::new("/x")));
        let cli = Cli::try_parse_from([
            "hopsense-agent",
            "--state-dir",
            "/x",
            "enrol",
            "--link",
            "https://sink.example/e/H7K29QWD",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Enrol { link: Some(_), .. })
        ));
        let cli = Cli::try_parse_from(["hopsense-agent", "status", "--state-dir", "/y"]).unwrap();
        assert!(matches!(cli.command, Some(Command::Status)));
        assert_eq!(cli.state_dir.as_deref(), Some(std::path::Path::new("/y")));
        let cli = Cli::try_parse_from(["hopsense-agent", "--version"]).unwrap();
        assert!(cli.version && cli.command.is_none());
        let cli = Cli::try_parse_from(["hopsense-agent", "-V"]).unwrap();
        assert!(cli.version);
        let bare = Cli::try_parse_from(["hopsense-agent"]).unwrap();
        assert!(
            !bare.version && bare.command.is_none(),
            "bare invocation prints help in main"
        );
        assert!(Cli::try_parse_from(["hopsense-agent", "autostart", "install"]).is_ok());
        let cli =
            Cli::try_parse_from(["hopsense-agent", "autostart", "install", "--server"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Autostart { server: true, .. })
        ));
        // --server is install's alone.
        assert_eq!(autostart_server(&brand(), "remove", None), 2);
        for verb in ["unenrol", "leave"] {
            let cli = Cli::try_parse_from(["hopsense-agent", verb, "--yes"]).unwrap();
            assert!(matches!(cli.command, Some(Command::Unenrol { yes: true })));
            let cli = Cli::try_parse_from(["hopsense-agent", verb]).unwrap();
            assert!(matches!(cli.command, Some(Command::Unenrol { yes: false })));
        }
        // The web installer's last line is `Undo: hopsense-agent uninstall`.
        let cli = Cli::try_parse_from(["hopsense-agent", "uninstall"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Uninstall { yes: false })
        ));
        let cli =
            Cli::try_parse_from(["hopsense-agent", "--state-dir", "/x", "uninstall", "--yes"])
                .unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Uninstall { yes: true })
        ));
        assert_eq!(cli.state_dir.as_deref(), Some(std::path::Path::new("/x")));
        assert!(Cli::try_parse_from(["hopsense-agent", "frobnicate"]).is_err());
    }

    /// `update` asks the running agent to update now; `updates` is the
    /// setting, one letter away, and stays its own command.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn update_is_a_command_of_its_own_beside_the_updates_setting() {
        let cli = Cli::try_parse_from(["hopsense-agent", "update"]).unwrap();
        assert!(matches!(cli.command, Some(Command::Update)));
        let cli = Cli::try_parse_from(["hopsense-agent", "--state-dir", "/x", "update"]).unwrap();
        assert!(matches!(cli.command, Some(Command::Update)));
        assert_eq!(cli.state_dir.as_deref(), Some(std::path::Path::new("/x")));
        let cli = Cli::try_parse_from(["hopsense-agent", "updates", "status"]).unwrap();
        assert!(matches!(cli.command, Some(Command::Updates { verb }) if verb == "status"));
        assert!(Cli::try_parse_from(["hopsense-agent", "update", "now"]).is_err());
    }

    /// `skill install`, as the AI agents page and the Windows uninstaller
    /// (`skill remove`) type it.
    #[test]
    fn skill_takes_its_verb() {
        for verb in ["install", "remove", "status"] {
            let cli = Cli::try_parse_from(["hopsense-agent", "skill", verb]).unwrap();
            assert!(matches!(cli.command, Some(Command::Skill { verb: v }) if v == verb));
        }
        assert!(Cli::try_parse_from(["hopsense-agent", "skill"]).is_err());
    }

    /// What `claude mcp add -s user hopsense -- hopsense-agent mcp` runs,
    /// and the same with a state directory named before it. It speaks over
    /// stdio alone, so it takes no address or port to listen on.
    #[test]
    fn mcp_parses_bare_and_after_the_global_options_and_takes_no_port() {
        let cli = Cli::try_parse_from(["hopsense-agent", "mcp"]).unwrap();
        assert!(matches!(cli.command, Some(Command::Mcp)));
        let cli = Cli::try_parse_from(["hopsense-agent", "--state-dir", "/x", "mcp"]).unwrap();
        assert!(matches!(cli.command, Some(Command::Mcp)));
        assert_eq!(cli.state_dir.as_deref(), Some(std::path::Path::new("/x")));
        let cli = Cli::try_parse_from(["hopsense-agent", "mcp", "--log-level", "debug"]).unwrap();
        assert!(matches!(cli.command, Some(Command::Mcp)));
        assert_eq!(cli.log_level.as_deref(), Some("debug"));
        for transport in [["--port", "8080"], ["--listen", "127.0.0.1:8080"]] {
            let mut args = vec!["hopsense-agent", "mcp"];
            args.extend(transport);
            assert!(Cli::try_parse_from(args).is_err(), "{transport:?}");
        }
    }

    #[test]
    fn version_line_carries_brand_version_protocol_and_spec() {
        let v = version_line("Acme");
        assert_eq!(
            v,
            format!(
                "Acme {AGENT_VERSION} (protocol 1, spec {})",
                hopsense_core::SPEC_VERSION
            )
        );
    }

    fn a_brand(name: &str, slug: &str) -> config::Brand {
        config::Brand {
            name: name.into(),
            slug: slug.into(),
            tagline: String::new(),
            publisher: String::new(),
            default_sink: String::new(),
            updates: String::new(),
            website: String::new(),
            home_services: Vec::new(),
            engine: false,
            yield_to: Vec::new(),
        }
    }

    #[test]
    fn the_busy_lock_names_the_process_and_how_to_stop_it() {
        let path = Path::new("/Users/ana/Library/Application Support/HopSense/agent.lock");
        let brand = a_brand("HopSense", "hopsense");
        let m = lock_busy_message(path, Some(4321), &brand);
        assert!(m.contains("pid 4321"), "{m}");
        assert!(m.contains("agent.lock"), "the file is still named: {m}");
        assert!(m.contains("HopSense is already running"), "{m}");
        // Every platform offers one command that ends it.
        if cfg!(target_os = "macos") {
            assert!(
                m.contains("launchctl bootout gui/$(id -u)/io.hopsense.hopsense"),
                "{m}"
            );
            assert!(m.contains("kill 4321"), "{m}");
        } else if cfg!(windows) {
            assert!(m.contains("taskkill /PID 4321"), "{m}");
        } else {
            assert!(m.contains("kill 4321"), "{m}");
        }
    }

    #[test]
    fn a_lock_with_no_pid_still_says_something_useful() {
        // A lock written by an older build, or a truncated file.
        let m = lock_busy_message(Path::new("/s/agent.lock"), None, &a_brand("Acme", "acme"));
        assert!(m.contains("another Acme is already running"), "{m}");
        assert!(!m.contains("pid"), "no invented number: {m}");
        assert!(m.contains("/s/agent.lock"), "{m}");
        if cfg!(target_os = "macos") {
            assert!(m.contains("io.hopsense.acme"), "the brand's own label: {m}");
        }
    }

    #[test]
    fn launch_services_arguments_are_not_ours() {
        // `-psn_0_1234` arrives when Finder or LaunchServices starts a
        // bundle. Clap would reject it and the app would die at login.
        let args: Vec<std::ffi::OsString> = ["hopsense-agent", "-psn_0_1234", "status"]
            .iter()
            .map(std::ffi::OsString::from)
            .collect();
        let kept: Vec<String> = args
            .iter()
            .filter(|a| !a.to_string_lossy().starts_with("-psn_"))
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(kept, ["hopsense-agent", "status"]);
        let cli = Cli::parse_from(kept);
        assert!(matches!(cli.command, Some(Command::Status)));
    }

    #[test]
    fn a_bundle_launch_with_no_arguments_means_run() {
        // The rule the bundle depends on: `.app` bundles cannot pass
        // arguments, so the executable must default to `run` when it is
        // one. Off a Mac this is the shape test; `launched_from_bundle`
        // is what wires it to the real path.
        let dir = tempfile::tempdir().unwrap();
        let contents = dir.path().join("HopSense.app/Contents");
        std::fs::create_dir_all(contents.join("MacOS")).unwrap();
        std::fs::write(
            contents.join("Info.plist"),
            macbundle::info_plist(&a_brand("HopSense", "hopsense"), "0.1.0", "hopsense-agent"),
        )
        .unwrap();
        let exe = contents.join("MacOS/hopsense-agent");
        std::fs::write(&exe, b"").unwrap();
        assert!(
            macbundle::bundle_of(&exe).is_some(),
            "the launch rule fires"
        );
        let bare = dir.path().join("hopsense-agent");
        std::fs::write(&bare, b"").unwrap();
        assert!(
            macbundle::bundle_of(&bare).is_none(),
            "a development binary still prints help"
        );
        // And an explicit subcommand always wins over the default.
        let cli = Cli::parse_from(["hopsense-agent", "status"]);
        assert!(matches!(cli.command, Some(Command::Status)));
    }
}
