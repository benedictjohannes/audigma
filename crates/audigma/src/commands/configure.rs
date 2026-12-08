//! Handler for `audigma configure`.

use std::path::PathBuf;

use clap::{Args, Subcommand};

use crate::error::CliError;

#[derive(Args, Debug)]
pub struct ConfigureArgs {
    /// Configuration file to edit or create (default: $AUDIGMA_CONFIG, else
    /// ~/.config/audigma/config.toml)
    // The environment is read by `resolve_config_path`, not by clap, so that `--live` can tell
    // an explicit `-c` (an error) from `$AUDIGMA_CONFIG` (ignored).
    #[arg(short = 'c', long = "config", visible_alias = "out", global = true)]
    pub config: Option<PathBuf>,

    #[command(subcommand)]
    pub frontend: Option<ConfigureFrontend>,
}

#[derive(Subcommand, Debug, Clone)]
pub enum ConfigureFrontend {
    /// Edit in the terminal (the default); with --live, edit a running daemon
    Tui(TuiArgs),
    /// Edit in a browser: serves a local page and a JSON API until you save or quit
    Web(WebArgs),
}

#[derive(Args, Debug, Clone, Default)]
pub struct TuiArgs {
    #[command(flatten)]
    pub live: LiveArgs,
}

#[derive(Args, Debug, Clone)]
pub struct WebArgs {
    /// Address to listen on, `IP` or `IP:PORT` (default 127.0.0.1 on a random port). An address
    /// other than loopback serves plain HTTP: the access token is visible on that network.
    #[arg(long, value_name = "ADDR")]
    pub bind: Option<String>,

    /// Stop after this many minutes without a request (0 = never; default 30, or never with
    /// --live: an editor of a running daemon ends with the daemon, on quit or on save)
    #[arg(long, value_name = "MINUTES")]
    pub idle_timeout: Option<u64>,

    /// Print the URL but do not open a browser
    #[arg(long)]
    pub no_open: bool,

    /// Machine mode, for a program that opens the page itself (implies --no-open): print no
    /// text, and write JSON lines on stdout: `{"event":"ready","url","addr","pid","instance"}`
    /// once the page is served, then `{"event":"ended","reason","path"}` when it ends
    #[arg(long)]
    pub json: bool,

    #[command(flatten)]
    pub live: LiveArgs,
}

/// Edit the configuration of a running daemon instead of a file.
#[derive(Args, Debug, Clone, Default)]
pub struct LiveArgs {
    /// Edit the running configuration of a daemon: Apply sends the draft to it, Apply & Save
    /// also writes its config file. Cannot be combined with -c
    #[arg(short = 'l', long, conflicts_with = "config")]
    pub live: bool,

    /// Daemon instance to edit with --live (default: $AUDIGMA_INSTANCE, else the only running
    /// one)
    #[arg(short = 'i', long = "instance", requires = "live")]
    pub instance: Option<String>,
}

impl LiveArgs {
    /// The instance to edit: `-i`, else `$AUDIGMA_INSTANCE`. The environment is read here and
    /// not by clap, which would count it as `-i` given without `--live`.
    fn instance_name(&self) -> Option<String> {
        self.instance.clone().or_else(|| {
            std::env::var("AUDIGMA_INSTANCE")
                .ok()
                .filter(|v| !v.is_empty())
        })
    }
}

pub fn run_configure(args: ConfigureArgs) -> Result<(), CliError> {
    let path = super::resolve_config_path(args.config.as_deref());
    match args
        .frontend
        .unwrap_or(ConfigureFrontend::Tui(TuiArgs::default()))
    {
        ConfigureFrontend::Tui(tui) => run_tui(path, &tui),
        ConfigureFrontend::Web(web) => run_web(path, &web),
    }
}

#[cfg(feature = "tui")]
fn run_tui(path: PathBuf, args: &TuiArgs) -> Result<(), CliError> {
    use std::io::IsTerminal;

    use audigma_configurator::tui::{self, App};

    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        return Err(CliError::Config(
            "`audigma configure` needs an interactive terminal".into(),
        ));
    }
    if args.live.live {
        return run_tui_live(args);
    }
    // A file that cannot be loaded is reported here, before the screen switches, so the
    // message stays in the terminal. Nothing is edited or written in that case.
    let mut app = App::open(&path).map_err(|e| CliError::Config(e.to_string()))?;
    tui::run(&mut app)?;
    if let Some(Ok(report)) = &app.save.outcome {
        let shown = app.save.path.as_str();
        if report.unchanged {
            println!("{shown} is already up to date.");
        } else {
            println!("Wrote {shown}.");
        }
        if let Some(b) = &report.backup {
            println!("Backup: {}", b.display());
        }
        println!("Next:\n  audigma play -i <file> -c {shown}\n  audigma run -c {shown}");
    }
    Ok(())
}

/// The terminal form on the running configuration of a daemon. What was applied keeps running
/// after the form ends.
#[cfg(feature = "tui")]
fn run_tui_live(args: &TuiArgs) -> Result<(), CliError> {
    use std::sync::Arc;

    use audigma_configurator::tui::{self, App};

    use crate::ipc::IpcLink;

    // A daemon that cannot be reached is reported before the screen switches.
    let target = super::control::resolve_target(args.live.instance_name().as_deref())?;
    let name = target.name().to_string();
    let mut app = App::open_live(Arc::new(IpcLink::new(target)), &name)
        .map_err(|e| CliError::Daemon(e.to_string()))?;
    tui::run(&mut app)?;
    if let Some(done) = app.live_saved() {
        println!("Applied, and saved to {}.", done.path.display());
        if let Some(b) = &done.backup {
            println!("Backup: {}", b.display());
        }
    } else {
        println!("Quit. What you applied keeps running.");
        if app.live_unsaved() {
            println!("The running configuration is not saved: `audigma config save` writes it.");
        }
    }
    Ok(())
}

#[cfg(feature = "web")]
fn run_web(path: PathBuf, args: &WebArgs) -> Result<(), CliError> {
    use std::net::{IpAddr, SocketAddr};
    use std::sync::Arc;
    use std::time::Duration;

    use audigma_configurator::web::{EndReason, ServeOptions, Server, Session, SystemBackend};

    use crate::ipc::IpcLink;

    let bind: SocketAddr = match args.bind.as_deref() {
        None => SocketAddr::from(([127, 0, 0, 1], 0)),
        Some(text) => text
            .parse::<SocketAddr>()
            .or_else(|_| text.parse::<IpAddr>().map(|ip| SocketAddr::new(ip, 0)))
            .map_err(|_| CliError::Config(format!("--bind `{text}`: expected IP or IP:PORT")))?,
    };
    // A file or daemon that cannot be loaded is refused before the server starts.
    let live = args.live.live;
    let (session, what, instance) = if live {
        let target = super::control::resolve_target(args.live.instance_name().as_deref())?;
        let name = target.name().to_string();
        let what = format!("the running configuration of instance '{name}'");
        let link = Arc::new(IpcLink::new(target));
        (
            Session::open_live(link, &name).map_err(|e| CliError::Daemon(e.to_string()))?,
            what,
            Some(name),
        )
    } else {
        (
            Session::open(&path).map_err(|e| CliError::Config(e.to_string()))?,
            path.display().to_string(),
            None,
        )
    };
    let idle_minutes = args.idle_timeout.unwrap_or(if live { 0 } else { 30 });
    let opts = ServeOptions {
        bind,
        idle_timeout: (idle_minutes > 0).then(|| Duration::from_secs(idle_minutes * 60)),
        ..ServeOptions::default()
    };
    let server = Server::start(session, Arc::new(SystemBackend), &opts)
        .map_err(|e| CliError::Config(format!("cannot listen on {bind}: {e}")))?;
    if audigma_configurator::web::is_exposed(&server.addr) {
        eprintln!(
            "warning: {} is not a loopback address. The server speaks plain HTTP, so anyone on \
             that network can read the access token. Prefer SSH port forwarding or a TLS proxy.",
            server.addr
        );
    }
    let url = server.url();
    // With --json stdout is a stream of JSON lines for the program that spawned this process
    // (`ready`, then `ended`) and no human text is printed: the access token in the URL must
    // never reach a log.
    macro_rules! say {
        ($($arg:tt)*) => {
            if !args.json { println!($($arg)*) }
        };
    }
    if args.json {
        println!(
            "{}",
            serde_json::json!({
                "event": "ready",
                "url": url,
                "addr": server.addr.to_string(),
                "pid": std::process::id(),
                "instance": instance,
            })
        );
    }
    say!("Configuring {what}");
    say!("Open {url}");
    say!("The page signs you in with the token in that URL. Stop with Ctrl-C.");
    if !args.no_open && !args.json {
        // The URL is printed above; a failed open needs no report here.
        let _ = open_browser(&url);
    }
    // What was applied to a daemon keeps running when the configurator ends.
    let kept = if live {
        " What you applied keeps running."
    } else {
        ""
    };
    let (reason, saved_path) = match server.wait() {
        EndReason::Saved(done) => {
            if done.unchanged {
                say!("{} is already up to date.", done.path);
            } else {
                say!("Wrote {}.", done.path);
            }
            if let Some(b) = &done.backup {
                say!("Backup: {b}");
            }
            say!("Next:\n  {}\n  {}", done.next[0], done.next[1]);
            ("saved", Some(done.path.to_string()))
        }
        EndReason::AppliedAndSaved(done) => {
            say!("Applied, and saved to {}.", done.path.display());
            if let Some(b) = &done.backup {
                say!("Backup: {}", b.display());
            }
            ("applied_and_saved", Some(done.path.display().to_string()))
        }
        EndReason::Quit if live => {
            say!("Quit.{kept}");
            ("quit", None)
        }
        EndReason::Quit => {
            say!("Quit without saving.");
            ("quit", None)
        }
        EndReason::Idle => {
            say!(
                "Stopped after {idle_minutes} minutes without activity. Nothing was written.{kept}"
            );
            ("idle", None)
        }
        EndReason::DaemonGone => {
            say!("The daemon stopped answering, so the configurator closed.");
            ("daemon_gone", None)
        }
    };
    if args.json {
        println!(
            "{}",
            serde_json::json!({ "event": "ended", "reason": reason, "path": saved_path })
        );
    }
    Ok(())
}

/// Opens `url` in the default browser. Fails when there is no graphical session or `xdg-open`
/// cannot start; the child is returned so a caller that cares can see how it exits.
#[cfg(feature = "web")]
pub(crate) fn open_browser(url: &str) -> Result<std::process::Child, String> {
    let graphical =
        std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some();
    if !graphical {
        return Err("no graphical session (DISPLAY and WAYLAND_DISPLAY are unset)".into());
    }
    std::process::Command::new("xdg-open")
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| format!("cannot start xdg-open: {e}"))
}

#[cfg(not(feature = "web"))]
fn run_web(_path: PathBuf, _args: &WebArgs) -> Result<(), CliError> {
    Err(CliError::Config(
        "this build has no web configurator (feature `web`)".into(),
    ))
}

#[cfg(not(feature = "tui"))]
fn run_tui(_path: PathBuf, _args: &TuiArgs) -> Result<(), CliError> {
    Err(CliError::Config(
        "this build has no terminal configurator (feature `tui`)".into(),
    ))
}
