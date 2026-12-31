mod agent_api;
mod agent_passkeys;
mod api;
mod audible;
mod audio;
mod auth;
mod auth_api;
mod auth_export;
mod autofill;
mod backups;
mod bidi;
mod browser;
mod cdp_ws;
mod clients;
mod ctl;
mod display;
mod downloads;
mod egress;
mod ephemeral;
mod ephemeral_surface;
mod extension;
mod favicon;
mod history;
mod httpproxy;
mod human_input;
mod idle;
mod json_api;
mod labels;
mod live_ws;
mod local;
mod login_api;
mod looks;
mod mcp;
mod mesh;
mod names;
mod notes;
mod oidc;
mod overview;
mod page_input;
mod page_save;
mod pages;
mod passkeys;
mod passkeys_api;
mod peer_memory;
mod peerproc;
mod peers;
mod persist;
mod proc;
mod profile_transfer;
mod profiles;
mod profiles_api;
mod proxies;
mod proxy;
mod rbw_api;
mod rbw_mcp;
mod rec_audio;
mod rec_export;
mod recorder;
mod recordings_api;
mod relay;
mod replication;
mod run_api;
mod scoped;
mod secret_agent;
mod secrets;
mod session_actions;
mod sessions;
mod settings;
mod settings_api;
mod shares;
mod state;
mod thumbnail;
mod tui;
mod video;
mod view_extensions;
mod viewers;

use axum::body::Bytes;
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{any, delete, get, post, put};
use axum::{Json, Router};
use clap::Parser;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::fs;
use tokio::io::AsyncWriteExt;
use tokio::sync::{Mutex, RwLock};
use tracing::{error, info, warn};
use uuid::Uuid;

use crate::agent_api::*;
use crate::api::*;
use crate::auth_api::*;
use crate::bidi::BidiHub;
use crate::browser::{ActiveBrowser, BrowserConfig, BrowserEngine, SessionState};
use crate::cdp_ws::*;
use crate::json_api::*;
use crate::live_ws::*;
use crate::mesh::*;
use crate::overview::*;
use crate::pages::*;
use crate::passkeys_api::*;
use crate::peers::*;
use crate::profile_transfer::*;
use crate::profiles::{ColorScheme, Profile};
use crate::profiles_api::*;
use crate::proxy::bridge_websockets;
use crate::recorder::{RecorderConfig, RecordingMeta, SessionRecorderHandle};
use crate::recordings_api::*;
use crate::session_actions::*;
use crate::sessions::*;
use crate::settings_api::*;
use crate::shares::*;
use crate::state::*;

/// Git commit this build comes from, passed in by the Nix build.
pub const REVISION: Option<&str> = option_env!("BROWSER_DAEMON_REV");

/// `--version`: the crate's version and, when known, the git commit.
static VERSION: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| match REVISION {
    Some(rev) => format!("{} ({rev})", env!("CARGO_PKG_VERSION")),
    None => env!("CARGO_PKG_VERSION").to_string(),
});

/// `browser-daemon <command>`: the daemon itself (`run`) and clients of its API.
#[derive(Parser, Debug)]
#[command(
    author,
    version = VERSION.as_str(),
    about = "Native NixOS remote browser daemon, and its command-line client"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

/// `browser-daemon --url X session list` as well as `browser-daemon session --url X
/// list`: the client options given before the command move to just after it, where
/// clap reads them.
/// The command line, where every (sub)command also answers to an unambiguous
/// prefix of its name or alias: `browser-daemon no` is `node`, `p ls` is
/// `profile list`.
fn cli_command() -> clap::Command {
    fn infer(cmd: clap::Command) -> clap::Command {
        cmd.infer_subcommands(true).mut_subcommands(infer)
    }
    infer(<Cli as clap::CommandFactory>::command())
}

fn hoist_conn_args(argv: Vec<std::ffi::OsString>) -> Vec<std::ffi::OsString> {
    const WITH_VALUE: [&str; 2] = ["--url", "--secret-file"];
    let mut out = argv.iter().take(1).cloned().collect::<Vec<_>>();
    let mut hoisted = Vec::new();
    let mut rest = argv.into_iter().skip(1).peekable();
    while let Some(a) = rest.next() {
        let s = a.to_string_lossy();
        if s == "--json" || WITH_VALUE.iter().any(|f| s.starts_with(&format!("{f}="))) {
            hoisted.push(a);
        } else if WITH_VALUE.contains(&s.as_ref()) {
            hoisted.push(a);
            hoisted.extend(rest.next());
        } else {
            out.push(a);
            break;
        }
    }
    out.extend(hoisted);
    out.extend(rest);
    out
}

/// Keep implicit list calls and older flag placement working. Move options to
/// the selected action before parsing, so its parser still checks every flag.
fn scope_list_args(mut args: Vec<std::ffi::OsString>) -> Vec<std::ffi::OsString> {
    let group = args.get(1).and_then(|arg| arg.to_str());
    let commands = match group {
        Some("ta" | "tab" | "tabs") => &[
            "list",
            "ls",
            "active",
            "get",
            "show",
            "activate",
            "focus",
            "close",
            "screenshot",
            "pdf",
            "text",
            "html",
            "new",
            "open",
        ][..],
        Some("n" | "no" | "nod" | "node" | "nodes") => {
            &["list", "ls", "show", "get", "set", "add", "remove", "rm"][..]
        }
        _ => return args,
    };
    let value_flags = [
        "--url",
        "--secret-file",
        "--socket",
        "--token-file",
        "--output",
        "-o",
        "--site",
        "--title",
        "--browser",
        "--node",
        "--daemon",
        "--session",
        "--tab-group",
    ];
    let mut index = 2;
    while let Some(arg) = args.get(index).and_then(|arg| arg.to_str()) {
        match arg {
            "--help" | "-h" | "help" => return args,
            "--" => break,
            _ if value_flags.contains(&arg) => index += 2,
            _ if arg.starts_with('-') => index += 1,
            _ => {
                if commands.iter().any(|cmd| cmd.starts_with(arg)) && index > 2 {
                    let action = args.remove(index);
                    args.insert(2, action);
                }
                return args;
            }
        }
    }
    if index <= args.len() {
        args.insert(2, "list".into());
    }
    args
}

/// Options of `browser-daemon run`.
#[derive(clap::Args, Debug)]
pub struct Args {
    #[arg(short, long, default_value = "127.0.0.1:3001")]
    pub bind: SocketAddr,

    #[arg(long, default_value = "chromium")]
    pub chromium: PathBuf,

    #[arg(long)]
    pub firefox: Option<PathBuf>,

    /// Node.js (22 or newer) for `POST /api/run`; runs stay off without it.
    #[arg(long)]
    pub run_node: Option<PathBuf>,

    /// The playwright-core package (its directory) the runs use.
    #[arg(long)]
    pub playwright_core: Option<PathBuf>,

    #[arg(long)]
    pub display: Option<String>,

    #[arg(long, default_value = "8")]
    pub max_sessions: usize,

    #[arg(long, default_value = "/var/lib/browser-daemon/profiles")]
    pub profile_dir: PathBuf,

    #[arg(long, default_value_t = 1600)]
    pub default_width: u32,

    #[arg(long, default_value_t = 1000)]
    pub default_height: u32,

    #[arg(long)]
    pub node_name: Option<String>,

    /// Groups this node belongs to (repeatable).
    #[arg(long = "node-group")]
    pub node_groups: Vec<String>,

    /// Dedicated disposable node: accept one non-persistent session only.
    #[arg(long)]
    pub ephemeral_node: bool,

    /// Executable that creates an ephemeral node and prints its JSON descriptor.
    #[arg(long, requires = "ephemeral_down")]
    pub ephemeral_up: Option<PathBuf>,

    /// Executable called with the node's opaque id to destroy it.
    #[arg(long, requires = "ephemeral_up")]
    pub ephemeral_down: Option<PathBuf>,

    #[arg(long)]
    pub public_url: Option<String>,

    /// Base URL of public share links (`<URL>/share/...`), e.g. the reverse proxy
    /// that serves `/share/` without a login; the public URL when absent.
    #[arg(long)]
    pub share_url: Option<String>,

    #[arg(long = "peer")]
    pub peers: Vec<String>,

    #[arg(long, help = "Shared cluster secret for peer-to-peer authentication")]
    pub cluster_secret: Option<String>,

    #[arg(long, help = "Path to file containing shared cluster secret")]
    pub cluster_secret_file: Option<PathBuf>,

    /// Run tokens: a JSON file with what each may do (docs/access-control.md). Such a
    /// token starts given scripts in given profiles, without the cluster secret.
    #[arg(long)]
    pub run_tokens: Option<PathBuf>,

    /// A `Host` (HOST[:PORT]) the node answers to besides its public URL's and
    /// loopback's (repeat for several); other hosts get 403.
    #[arg(long = "allowed-host")]
    pub allowed_hosts: Vec<String>,

    /// Issuer of the OpenID Connect provider that signs people in to the dashboard
    /// and the live view (discovery at `<ISSUER>/.well-known/openid-configuration`).
    /// Needs a cluster secret, `--oidc-client-id` and `--oidc-client-secret-file`;
    /// without it the pages stay as before (a gate in front, if any).
    #[arg(long, env = "BROWSER_DAEMON_OIDC_ISSUER_URL", requires_all = ["oidc_client_id", "oidc_client_secret_file"])]
    pub oidc_issuer_url: Option<String>,

    /// Client id registered at the OIDC provider.
    #[arg(long, env = "BROWSER_DAEMON_OIDC_CLIENT_ID")]
    pub oidc_client_id: Option<String>,

    /// File with the OIDC client secret (never an argument or a variable).
    #[arg(long, env = "BROWSER_DAEMON_OIDC_CLIENT_SECRET_FILE")]
    pub oidc_client_secret_file: Option<PathBuf>,

    /// A group (short name or SPN) of which a user must be a member (repeat for
    /// several; comma-separated in the environment). Any user the provider signs in
    /// when none is given.
    #[arg(
        long = "oidc-allowed-group",
        env = "BROWSER_DAEMON_OIDC_ALLOWED_GROUPS",
        value_delimiter = ','
    )]
    pub oidc_allowed_groups: Vec<String>,

    /// Exact origins extensions may use to connect to this daemon cluster.
    #[arg(long = "extension-origin")]
    pub extension_origins: Vec<String>,

    #[arg(long, default_value = "/var/lib/browser-daemon/recordings")]
    pub recordings_dir: PathBuf,

    /// Forget a remembered browser (extension node) that has not connected for
    /// this many hours, revoking its key; 0 keeps them until revoked.
    #[arg(long, default_value_t = 720)]
    pub browser_forget_after_hours: u64,

    /// Record new sessions unless they opt out (`--record-sessions false` to turn off).
    #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
    pub record_sessions: bool,

    /// Record the session's sound with its recording (needs --pulse-server); a
    /// recording can still be started without (`POST .../record?audio=false`).
    #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
    pub record_audio: bool,

    #[arg(long, default_value_t = 2048)]
    pub recording_max_storage_mb: u64,

    #[arg(long, default_value_t = 168)]
    pub recording_max_age_hours: u64,

    #[arg(long, default_value_t = 100)]
    pub recording_max_count: usize,

    #[arg(
        long,
        help = "Maximum memory per Chromium browser process in MB (sets --js-flags=--max-old-space-size=N)"
    )]
    pub max_session_memory_mb: Option<u64>,

    #[arg(
        long,
        default_value_t = 30,
        help = "Stop sessions nobody used for this many minutes (0 = never)"
    )]
    pub idle_timeout_minutes: u64,

    #[arg(
        long,
        help = "Unpacked ad blocker extension (uBlock Origin Lite) for Chromium"
    )]
    pub chromium_adblock: Option<PathBuf>,

    #[arg(long, help = "Ad blocker add-on (uBlock Origin .xpi) for Firefox")]
    pub firefox_adblock: Option<PathBuf>,

    #[arg(
        long,
        default_value = option_env!("BROWSER_DAEMON_SINGLE_FILE"),
        help = "SingleFile's page script (single-file.js), for saving pages as one HTML file; the Nix package brings its own"
    )]
    pub single_file: Option<PathBuf>,

    #[arg(
        long,
        default_value_t = true,
        action = clap::ArgAction::Set,
        help = "Block ads in new sessions unless they opt out"
    )]
    pub adblock_default: bool,

    #[arg(
        long,
        default_value_t = false,
        action = clap::ArgAction::Set,
        help = "Reshape the input of /chromium clients to look human unless they opt out (human_input=0)"
    )]
    pub human_input_default: bool,

    #[arg(
        long,
        help = "JSON list of upstream proxies sessions can use: [{\"id\", \"name\", \"url\"}]"
    )]
    pub proxies_file: Option<PathBuf>,

    #[arg(
        long,
        env = "BROWSER_DAEMON_AGENTS_FILE",
        help = "JSON list of how agents look: [{\"id\", \"kind\", \"label\", \"icon\", \"color\"}]"
    )]
    pub agents_file: Option<PathBuf>,

    #[arg(
        long,
        default_value_t = true,
        action = clap::ArgAction::Set,
        help = "Icons and colors for agents in the dashboard, the live view, the CLI and the TUI"
    )]
    pub agent_looks: bool,

    #[arg(
        long,
        help = "Serve a SOCKS5 proxy on this address (HOST:PORT) so other nodes can route sessions through this node's network"
    )]
    pub socks_listen: Option<SocketAddr>,

    #[arg(
        long,
        help = "Address peers reach --socks-listen at, when it is not the host they know this node by"
    )]
    pub socks_advertise: Option<String>,

    #[arg(
        long = "socks-allow",
        help = "Network (CIDR or address) allowed to use --socks-listen; repeatable. Others are dropped"
    )]
    pub socks_allow: Vec<egress::Network>,

    #[arg(
        long,
        help = "File with `user:password` clients of --socks-listen must log in with (RFC 1929)"
    )]
    pub socks_credentials_file: Option<PathBuf>,

    #[arg(
        long,
        help = "Serve an HTTP proxy on this address (HOST:PORT) that paired browser extensions route their traffic through, via any of this node's proxies"
    )]
    pub http_proxy_listen: Option<SocketAddr>,

    #[arg(
        long,
        help = "Host a browser reaches --http-proxy-listen at, when it is not the host it knows this daemon by"
    )]
    pub http_proxy_advertise: Option<String>,

    #[arg(
        long = "http-proxy-allow",
        help = "Network (CIDR or address) allowed to use --http-proxy-listen; repeatable. Others are dropped"
    )]
    pub http_proxy_allow: Vec<egress::Network>,

    #[arg(
        long,
        help = "File with the password browsers log in to --http-proxy-listen with (default: derived from the cluster secret)"
    )]
    pub http_proxy_password_file: Option<PathBuf>,

    #[arg(
        long = "extension-dir",
        help = "Live-view extension to load (a directory with manifest.json), such as rbw's vault"
    )]
    pub extension_dirs: Vec<PathBuf>,

    #[arg(
        long,
        help = "PulseAudio socket for session audio (per-session sinks, streamed on /audio)"
    )]
    pub pulse_server: Option<PathBuf>,

    #[arg(long, default_value = "pactl")]
    pub pactl: PathBuf,

    #[arg(long, default_value = "ffmpeg")]
    pub ffmpeg: PathBuf,

    #[arg(
        long,
        value_enum,
        default_value_t = DisplayMode::Shared,
        help = "X display per session (own Xvfb, needed for video streaming) or one shared --display"
    )]
    pub display_mode: DisplayMode,

    #[arg(
        long,
        default_value = "Xvfb",
        help = "Xvfb binary for --display-mode per-session"
    )]
    pub xvfb: PathBuf,

    #[arg(long, help = "xdotool, to park the X pointer on per-session displays")]
    pub xdotool: Option<PathBuf>,

    #[arg(
        long,
        value_enum,
        help = "Offer the live view as H.264 video (needs --display-mode per-session)"
    )]
    pub video_encoder: Option<VideoEncoderArg>,

    #[arg(
        long,
        default_value = "ffmpeg",
        help = "ffmpeg with x11grab (ffmpeg-full) for --video-encoder"
    )]
    pub video_ffmpeg: PathBuf,

    #[arg(long, default_value = "/dev/dri/renderD128")]
    pub vaapi_device: PathBuf,

    #[arg(
        long,
        value_enum,
        default_value = "none",
        help = "Render Chromium on the GPU: vulkan (ANGLE on Vulkan), or none (software)"
    )]
    pub chromium_gpu: ChromiumGpuArg,
}

#[derive(clap::ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChromiumGpuArg {
    None,
    Vulkan,
}

#[derive(clap::ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoEncoderArg {
    Vaapi,
    X264,
}

#[derive(clap::ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisplayMode {
    Shared,
    PerSession,
}

#[derive(clap::Subcommand, Debug)]
pub enum Command {
    /// Run the daemon (what the systemd service does).
    Run(Box<Args>),
    /// Browser sessions: list, start, stop, record, tabs.
    #[command(visible_alias = "sessions")]
    Session(ctl::SessionArgs),
    /// Profiles: list, create, back up, clear, export, import, move between nodes.
    #[command(visible_alias = "profiles")]
    Profile(ctl::ProfileArgs),
    /// Recordings: list, export, delete.
    #[command(visible_alias = "recordings")]
    Recording(ctl::RecordingArgs),
    /// Labels on nodes, profiles, sessions and recordings: list, edit, delete, apply.
    #[command(visible_alias = "labels")]
    Label(ctl::LabelArgs),
    /// The mesh's nodes: list, show, add, remove.
    #[command(visible_alias = "nodes")]
    Node(ctl::NodeArgs),
    /// Pair, list, control or disconnect temporary browser extensions.
    Extension(ctl::ExtensionArgs),
    /// Terminal UI for the mesh: sessions, profiles, recordings and nodes.
    Tui(ctl::Endpoint),
    /// MCP server for AI agents: one browser tool set for every node and profile.
    Mcp(mcp::McpArgs),
    /// Print a shell completion script (bash, zsh, fish, ...).
    Completions { shell: clap_complete::Shell },
    /// Serve the live views' vault (passkeys, logins) from the local rbw vault.
    SecretAgent(secret_agent::SecretAgentArgs),
    /// The tabs of your own browsers on this machine (needs the local server).
    Tabs(local::TabsArgs),
    /// The local tab API: server, tokens, native messaging host registration.
    Local(local::LocalArgs),
}

pub(crate) fn default_true() -> bool {
    true
}

/// Report a failed client command on one line and exit non-zero.
fn ctl_exit(
    result: Result<(), Box<dyn std::error::Error>>,
) -> Result<(), Box<dyn std::error::Error>> {
    if let Err(e) = result {
        eprintln!("error: {e}");
        std::process::exit(ctl::exit_code(e.as_ref()));
    }
    Ok(())
}

/// Half-unpacked imports a crash or a restart left behind.
async fn remove_stale_imports(profiles_dir: &Path) {
    let Ok(mut entries) = fs::read_dir(profiles_dir).await else {
        return;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with(IMPORT_PREFIX)
        {
            let _ = fs::remove_dir_all(entry.path()).await;
        }
    }
}

fn meta_profile(profile: &Profile, meta: profiles::ProfileMeta) -> Profile {
    Profile {
        meta,
        dir: profile.dir.clone(),
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // The browsers start the native messaging host by this name, with their
    // own arguments (manifest path or extension origin).
    if std::env::args_os()
        .next()
        .map(PathBuf::from)
        .and_then(|p| p.file_name().map(|n| n == local::HOST_PROGRAM))
        == Some(true)
    {
        return ctl_exit(local::native_host().await);
    }
    // `COMPLETE=<shell> browser-daemon ...`: answer the shell's completion
    // request (also with live values, such as tab ids) and exit.
    clap_complete::CompleteEnv::with_factory(cli_command).complete();
    let matches = cli_command().get_matches_from(scope_list_args(hoist_conn_args(
        std::env::args_os().collect(),
    )));
    let command = match <Cli as clap::FromArgMatches>::from_arg_matches(&matches) {
        Ok(cli) => cli.command,
        Err(e) => e.exit(),
    };
    // The server and the native host write to sockets and pipes that may close:
    // a closed peer is an error there, not a reason to die.
    if !matches!(command, Command::Run(_) | Command::Local(_)) {
        // `browser-daemon session list | head`: end quietly instead of panicking.
        // SAFETY: restoring the default disposition of SIGPIPE.
        unsafe {
            libc::signal(libc::SIGPIPE, libc::SIG_DFL);
        }
    }
    let args = match command {
        Command::Run(args) => *args,
        Command::Session(a) => return ctl_exit(ctl::session(a).await),
        Command::Profile(a) => return ctl_exit(ctl::profile(a).await),
        Command::Recording(a) => return ctl_exit(ctl::recording(a).await),
        Command::Label(a) => return ctl_exit(ctl::label(a).await),
        Command::Node(a) => return ctl_exit(ctl::node(a).await),
        Command::Extension(a) => return ctl_exit(ctl::extension(a).await),
        // stdout carries the protocol: the log goes to stderr, unset.
        Command::Mcp(a) => return mcp::run(a).await,
        Command::Completions { shell } => {
            ctl::completions(shell);
            return Ok(());
        }
        // The TUI owns the terminal: no log output.
        Command::Tui(conn) => return ctl_exit(tui::run(conn).await),
        Command::Tabs(a) => return ctl_exit(local::tabs(a).await),
        Command::Local(a) => return ctl_exit(local::local(a).await),
        Command::SecretAgent(agent_args) => {
            tracing_subscriber::fmt()
                .with_env_filter(
                    tracing_subscriber::EnvFilter::try_from_default_env()
                        .unwrap_or_else(|_| "browser_daemon=info".into()),
                )
                .init();
            return secret_agent::run(agent_args).await;
        }
    };

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "browser_daemon=info,tower_http=info".into()),
        )
        .init();

    let node_name = args.node_name.unwrap_or_else(|| {
        std::env::var("HOSTNAME")
            .or_else(|_| std::env::var("HOST"))
            .or_else(|_| std::fs::read_to_string("/etc/hostname").map(|s| s.trim().to_string()))
            .unwrap_or_else(|_| "node".to_string())
    });

    let public_url = args
        .public_url
        .unwrap_or_else(|| format!("https://browser.{}.ts.brkn.lol", node_name));

    let mut peer_map = HashMap::new();
    // An ephemeral node has no peers: it must not reach, or be told about, the mesh.
    for p in args.peers.into_iter().filter(|_| !args.ephemeral_node) {
        let trimmed = p.trim().trim_end_matches('/').to_string();
        if trimmed.is_empty() || trimmed == public_url.trim_end_matches('/') {
            continue;
        }
        if let Some(inferred) = infer_peer_name(&trimmed, &node_name) {
            if inferred != node_name {
                peer_map.insert(inferred, trimmed);
            }
        } else {
            peer_map.insert(trimmed.clone(), trimmed);
        }
    }
    // Explicit --extension-origin flags are strictly validated (HTTPS or loopback).
    // public_url may be plain HTTP on a private VPN mesh (e.g. a Home Assistant app),
    // so only include it as an extension origin when it qualifies.
    let mut extension_origins = extension::normalize_origins(args.extension_origins)?;
    if let Ok(extra) = extension::normalize_origins(std::iter::once(public_url.clone())) {
        for origin in extra {
            if !extension_origins.contains(&origin) {
                extension_origins.push(origin);
            }
        }
    }

    let cluster_secret = if let Some(ref path) = args.cluster_secret_file {
        match fs::read_to_string(path).await {
            Ok(content) => {
                let trimmed = content.trim().to_string();
                if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed)
                }
            }
            Err(e) => {
                eprintln!(
                    "Failed to read cluster secret file {}: {}",
                    path.display(),
                    e
                );
                std::process::exit(1);
            }
        }
    } else {
        if args.cluster_secret.is_some() {
            warn!(
                "--cluster-secret shows the secret in the process list: use --cluster-secret-file"
            );
        }
        args.cluster_secret.or_else(|| {
            std::env::var("CLUSTER_SECRET")
                .or_else(|_| std::env::var("BROWSER_CLUSTER_SECRET"))
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
    };

    info!(
        node = %node_name,
        public_url = %public_url,
        peers = ?peer_map.keys().collect::<Vec<_>>(),
        has_cluster_secret = cluster_secret.is_some(),
        "Starting browser-daemon on {}",
        args.bind
    );

    let chromium_adblock = match args.chromium_adblock.clone() {
        Some(src) => {
            let profile_dir = args.profile_dir.clone();
            tokio::task::spawn_blocking(move || writable_extension_copy(&src, &profile_dir))
                .await
                .ok()
                .flatten()
        }
        None => None,
    };
    profiles::migrate(&args.profile_dir).await;
    remove_stale_imports(&args.profile_dir).await;
    let view_extensions = match view_extensions::Registry::load(&args.extension_dirs) {
        Ok(registry) => Arc::new(registry),
        Err(e) => {
            eprintln!("Invalid extension: {e}");
            std::process::exit(1);
        }
    };
    looks::init(args.agent_looks, args.agents_file.as_deref());
    let proxies = match args.proxies_file {
        Some(ref path) => match proxies::load(path) {
            Ok(list) => list,
            Err(e) => {
                eprintln!("Invalid proxies file: {e}");
                std::process::exit(1);
            }
        },
        None => Vec::new(),
    };
    // Next to the profiles directory (the state directory).
    let settings_path = args
        .profile_dir
        .parent()
        .unwrap_or(&args.profile_dir)
        .join("node-settings.json");
    // Tag every browser and display this daemon starts (see `proc::sweep_orphans`).
    proc::set_instance(proc::instance_id(
        args.profile_dir.parent().unwrap_or(&args.profile_dir),
    ));
    let config = Arc::new(BrowserConfig {
        chromium_bin: args.chromium,
        firefox_bin: args.firefox,
        display: args.display,
        profiles_dir: args.profile_dir,
        default_width: args.default_width,
        default_height: args.default_height,
        max_session_memory_mb: args.max_session_memory_mb,
        chromium_adblock,
        firefox_adblock: args.firefox_adblock,
        single_file: args.single_file,
        proxies,
        chromium_gpu: args.chromium_gpu == ChromiumGpuArg::Vulkan,
        video: match (args.video_encoder, args.display_mode) {
            (Some(enc), DisplayMode::PerSession) => Some(video::VideoConfig {
                ffmpeg: args.video_ffmpeg.clone(),
                encoder: match enc {
                    VideoEncoderArg::Vaapi => video::Encoder::Vaapi(args.vaapi_device.clone()),
                    VideoEncoderArg::X264 => video::Encoder::X264,
                },
            }),
            (Some(_), DisplayMode::Shared) => {
                eprintln!("--video-encoder needs --display-mode per-session; video disabled");
                None
            }
            _ => None,
        },
        session_displays: (args.display_mode == DisplayMode::PerSession).then(|| {
            display::DisplayConfig {
                xvfb: args.xvfb.clone(),
                xdotool: args.xdotool.clone(),
            }
        }),
        audio: args.pulse_server.clone().map(|server| audio::AudioConfig {
            server,
            pactl: args.pactl.clone(),
            ffmpeg: args.ffmpeg.clone(),
        }),
    });

    let recorder_config = Arc::new(RecorderConfig {
        enabled: args.record_sessions,
        recordings_dir: args.recordings_dir.clone(),
        max_storage_bytes: args.recording_max_storage_mb * 1024 * 1024,
        max_age_secs: args.recording_max_age_hours * 3600,
        max_count: args.recording_max_count,
        audio: args.record_audio,
        ffmpeg: Some(args.ffmpeg.clone()),
    });
    let active_recordings = Arc::new(RwLock::new(HashMap::new()));
    let orphaned = recorder::mark_orphaned_recordings(&recorder_config).await;
    if orphaned > 0 {
        info!(
            count = orphaned,
            "Marked recordings of a previous run as interrupted"
        );
    }

    // Run initial auto-vacuum and background periodic vacuum every 10 mins
    let vac_cfg = (*recorder_config).clone();
    tokio::spawn(async move {
        recorder::vacuum_recordings(&vac_cfg).await;
        let mut interval = tokio::time::interval(Duration::from_secs(600));
        loop {
            interval.tick().await;
            recorder::vacuum_recordings(&vac_cfg).await;
        }
    });

    let settings = Arc::new(settings::Store::load(&settings_path)?);
    let history = Arc::new(history::History::new(config.state_dir().join("history")));
    let thumbnails = Arc::new(thumbnail::Thumbnails::default());
    let shares = Arc::new(shares::Store::load(&config.state_dir().join("shares.json")));
    let peer_memory = Arc::new(peer_memory::PeerMemory::load(
        &config.state_dir().join("peer-profiles.json"),
    ));
    let share_url = args.share_url.clone().unwrap_or_else(|| public_url.clone());
    let hosts = auth::HostPolicy::new(&public_url, &args.allowed_hosts, args.bind.port());
    // The browsers must not reach the daemon (or its mesh) through their relay.
    relay::deny_hosts(hosts.names());
    relay::deny_ports(
        [Some(args.bind), args.socks_listen, args.http_proxy_listen]
            .into_iter()
            .flatten()
            .map(|a| a.port()),
    );
    for url in peer_map.values() {
        relay::deny_url(url);
    }
    let egress_advert = if let Some(listen) = args.socks_listen {
        // The mesh's own login (from the cluster secret) always works, so peers
        // find this node's proxy without any setup; a file adds a login for others.
        let mut credentials: Vec<(String, String)> = cluster_secret
            .iter()
            .map(|s| egress::mesh_login(s))
            .collect();
        if let Some(ref path) = args.socks_credentials_file {
            match std::fs::read_to_string(path)
                .map_err(|e| e.to_string())
                .and_then(|raw| egress::parse_credentials(&raw))
            {
                Ok(login) => credentials.push(login),
                Err(e) => {
                    eprintln!("Invalid --socks-credentials-file {}: {e}", path.display());
                    std::process::exit(1);
                }
            }
        }
        let config = egress::Config {
            listen,
            allow: args.socks_allow.clone(),
            credentials,
        };
        if let Err(e) = config.check() {
            eprintln!("{e}");
            std::process::exit(1);
        }
        if let Err(e) = egress::start(config, relay::Policy::strict()).await {
            eprintln!("Cannot start the SOCKS5 listener on {listen}: {e}");
            std::process::exit(1);
        }
        Some(egress::Advert {
            host: args.socks_advertise.clone(),
            port: listen.port(),
        })
    } else {
        None
    };
    let http_proxy_choices = httpproxy::Choices::default();
    let http_proxy = if let Some(listen) = args.http_proxy_listen {
        let password = match args.http_proxy_password_file {
            Some(ref path) => match std::fs::read_to_string(path) {
                Ok(raw) if !raw.trim().is_empty() => Some(raw.trim().to_string()),
                Ok(_) => {
                    eprintln!("--http-proxy-password-file {} is empty", path.display());
                    std::process::exit(1);
                }
                Err(e) => {
                    eprintln!(
                        "Cannot read --http-proxy-password-file {}: {e}",
                        path.display()
                    );
                    std::process::exit(1);
                }
            },
            None => cluster_secret.as_deref().map(httpproxy::login_password),
        };
        let proxy_config = httpproxy::Config {
            listen,
            allow: args.http_proxy_allow.clone(),
            password: password.clone(),
            choices: http_proxy_choices.clone(),
        };
        if let Err(e) = proxy_config.check() {
            eprintln!("{e}");
            std::process::exit(1);
        }
        if let Err(e) = httpproxy::start(
            proxy_config,
            config.proxies.clone(),
            relay::Policy::strict(),
        )
        .await
        {
            eprintln!("Cannot start the HTTP proxy on {listen}: {e}");
            std::process::exit(1);
        }
        password.map(|password| httpproxy::Offer {
            host: args.http_proxy_advertise.clone(),
            port: listen.port(),
            password,
        })
    } else {
        None
    };
    // A mistake in them turns them off, all of them, and nothing else on the node.
    let run_tokens = match args.run_tokens.as_deref() {
        Some(path) => {
            let credentials = std::env::var_os("CREDENTIALS_DIRECTORY").map(PathBuf::from);
            scoped::load(
                path,
                credentials.as_deref(),
                cluster_secret.as_deref(),
                |proxy| proxies::find(&config.proxies, proxy).is_some(),
            )
            .unwrap_or_else(|e| {
                error!("Run tokens are off: {e}");
                Vec::new()
            })
        }
        None => Vec::new(),
    };
    for scope in &run_tokens {
        info!(token = %scope.name, "Run token configured");
    }
    let auth = Arc::new(auth::Auth::new(cluster_secret.clone(), hosts).with_run_tokens(run_tokens));
    let oidc = match (
        args.oidc_issuer_url.clone(),
        args.oidc_client_id.clone(),
        args.oidc_client_secret_file.clone(),
    ) {
        (Some(issuer_url), Some(client_id), Some(secret_file)) => {
            let client_secret = match fs::read_to_string(&secret_file).await {
                Ok(s) => s.trim().to_string(),
                Err(e) => {
                    eprintln!(
                        "Failed to read OIDC client secret file {}: {}",
                        secret_file.display(),
                        e
                    );
                    std::process::exit(1);
                }
            };
            let cfg = oidc::OidcConfig {
                issuer_url,
                client_id,
                client_secret,
                allowed_groups: args.oidc_allowed_groups.clone(),
            };
            match oidc::Oidc::new(cfg, auth.clone(), public_url.clone()) {
                Ok(o) => {
                    info!(issuer = %args.oidc_issuer_url.as_deref().unwrap_or_default(), "OIDC sign-in enabled");
                    Some(Arc::new(o))
                }
                Err(e) => {
                    eprintln!("OIDC: {e}");
                    std::process::exit(1);
                }
            }
        }
        (None, None, None) => None,
        _ => {
            eprintln!(
                "OIDC: --oidc-issuer-url, --oidc-client-id and --oidc-client-secret-file go together"
            );
            std::process::exit(1);
        }
    };
    let extensions = Arc::new(extension::Broker::load(
        &config.state_dir().join("browser-keys.json"),
        (args.browser_forget_after_hours > 0)
            .then(|| Duration::from_secs(args.browser_forget_after_hours * 3600)),
    ));
    let runner = match (args.run_node.clone(), args.playwright_core.clone()) {
        (Some(node), Some(core)) => match run_api::Runner::new(node, core, args.bind).await {
            Ok(runner) => Some(Arc::new(runner)),
            Err(e) => {
                eprintln!("Runs disabled: {e}");
                None
            }
        },
        (None, None) => None,
        _ => {
            eprintln!("Runs disabled: --run-node and --playwright-core go together");
            None
        }
    };
    let state = AppState {
        config,
        max_sessions: args.max_sessions,
        sessions: Arc::new(RwLock::new(HashMap::new())),
        http_client: reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(3))
            .build()?,
        peer_client: reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .build()?,
        node_name,
        node_groups: args.node_groups,
        ephemeral_node: args.ephemeral_node,
        ephemeral_up: args.ephemeral_up,
        ephemeral_down: args.ephemeral_down,
        ephemeral_locks: Arc::new(Mutex::new(HashMap::new())),
        public_url,
        extension_origins,
        share_url,
        egress: egress_advert,
        http_proxy,
        http_proxy_choices,
        shares,
        peer_memory,
        peer_lists: Arc::default(),
        peers: Arc::new(RwLock::new(peer_map)),
        start_time: Instant::now(),
        auth,
        oidc: oidc.clone(),
        cluster_secret,
        recorder_config,
        active_recordings,
        idle_timeout_secs: idle::minutes_to_secs(args.idle_timeout_minutes),
        adblock_default: args.adblock_default,
        human_input_default: args.human_input_default,
        profiles_lock: Arc::new(Mutex::new(())),
        tab_order: Arc::new(std::sync::Mutex::new(TabOrder::default())),
        audible_pages: Arc::default(),
        viewers: Arc::default(),
        passkeys: Arc::default(),
        agent_passkeys: Arc::default(),
        settings,
        history,
        thumbnails,
        starting: Arc::default(),
        profile_locks: Arc::default(),
        dir_sizes: Arc::default(),
        overview: Arc::default(),
        downloads: Arc::default(),
        extensions,
        view_extensions,
        runner,
    };
    // Sessions of the previous run keep their browsers (the service does not
    // kill them on a restart): adopt them before anything else touches the nodes.
    let known_displays = persist::display_numbers(state.config.state_dir()).await;
    // The peers' proxies first: a session that was routed through one must find it.
    let _ = tokio::time::timeout(Duration::from_secs(4), mesh::refresh_mesh_proxies(&state)).await;
    state.adopt_sessions().await;
    ephemeral::recover(&state).await;
    let mesh_state = state.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(30));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            mesh::refresh_mesh_proxies(&mesh_state).await;
        }
    });
    {
        let adopted = snapshot_sessions(&state).await;
        let mut keep = std::collections::HashSet::new();
        for session in &adopted {
            if let Some(b) = session.browser.lock().await.as_ref() {
                keep.insert(b.proc.pid);
                if let Some(d) = b.display.as_ref() {
                    keep.insert(d.identity().0);
                }
            }
        }
        let dirs = [
            state.config.profiles_dir.clone(),
            state.config.state_dir().to_path_buf(),
        ];
        let temp_prefix = format!("{}/browserd-", std::env::temp_dir().display());
        let scope = proc::SweepScope {
            instance: &proc::instance_id(state.config.state_dir()),
            dirs: &dirs,
            temp_prefix: &temp_prefix,
            displays: &known_displays,
        };
        let swept = proc::sweep_orphans(&keep, &scope);
        if swept > 0 {
            warn!(
                count = swept,
                "Killed browsers and displays no session record claimed"
            );
        }
        let mut files = std::collections::HashSet::new();
        for session in &adopted {
            if let Some(b) = session.browser.lock().await.as_ref() {
                files.extend(b.files().cloned());
            }
        }
        let live: std::collections::HashSet<Uuid> = adopted.iter().map(|s| s.id).collect();
        let swept_downloads = downloads::sweep(state.config.state_dir(), &live).await;
        if swept_downloads > 0 {
            info!(
                count = swept_downloads,
                "Removed downloads of sessions that are gone"
            );
        }
        let removed = proc::sweep_leftover_files(&persist::dir(state.config.state_dir()), &files);
        if removed > 0 {
            info!(
                count = removed,
                "Removed temporary profiles and logs no session claimed"
            );
        }
    }
    if let Some(ref cfg) = state.config.audio {
        let keep: std::collections::HashSet<String> = state
            .sessions
            .read()
            .await
            .values()
            .filter_map(|s| s.audio_sink.clone())
            .collect();
        audio::remove_stale_sinks(cfg, &keep).await;
    }
    let saver = state.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(60));
        loop {
            interval.tick().await;
            let sessions: Vec<ManagedSession> =
                saver.sessions.read().await.values().cloned().collect();
            for session in sessions {
                saver.persist_session(&session).await;
            }
            saver.history.flush().await;
        }
    });
    // Note the pages the tabs are on, for the address bar's suggestions.
    let tracker = state.clone();
    tokio::spawn(async move {
        let mut seen: HashMap<String, String> = HashMap::new();
        let mut interval = tokio::time::interval(Duration::from_secs(4));
        loop {
            interval.tick().await;
            let targets = get_local_targets(&tracker).await;
            let sessions = tracker.sessions.read().await;
            let mut live = std::collections::HashSet::new();
            for t in targets.iter().filter(|t| t.target_type == "page") {
                let Some(session) = t.session_id.and_then(|sid| sessions.get(&sid)) else {
                    continue;
                };
                live.insert(t.id.clone());
                let arrived = seen.get(&t.id) != Some(&t.url);
                tracker.history.record(
                    &history_key(session.profile_id, session.id),
                    &t.url,
                    t.title.as_deref(),
                    arrived,
                );
                if arrived {
                    seen.insert(t.id.clone(), t.url.clone());
                }
            }
            seen.retain(|id, _| live.contains(id));
        }
    });
    audible::spawn_monitor(state.clone());

    // The overview every connected dashboard gets, computed once per tick and only
    // while somebody listens.
    let overview_state = state.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(2));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            if overview_state.overview.latest.receiver_count() > 0 {
                overview_state
                    .overview_snapshot(Duration::from_millis(1500))
                    .await;
            }
        }
    });

    // Keep the replicas of pooled profiles current, and settle double owners.
    if !state.ephemeral_node {
        let replication_state = state.clone();
        tokio::spawn(async move {
            // Not right at startup: the peers are found first.
            tokio::time::sleep(Duration::from_secs(60)).await;
            let mut interval = tokio::time::interval(replication::RECONCILE_EVERY);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                interval.tick().await;
                replication::reconcile(&replication_state).await;
            }
        });
    }

    // Stop sessions that nobody has used for a while, and those whose browser is gone.
    let reaper_state = state.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(30));
        loop {
            interval.tick().await;
            let expired: Vec<(Uuid, u64)> = reaper_state
                .sessions
                .read()
                .await
                .values()
                .filter(|s| s.activity.expired())
                .map(|s| (s.id, s.activity.idle_secs()))
                .collect();
            for (id, idle) in expired {
                info!(session_id = %id, idle_secs = idle, "Stopping idle session");
                reaper_state.terminate_session(&id).await;
            }
            for id in reaper_state.sessions_with_exited_browser().await {
                warn!(session_id = %id, "Stopping session whose browser exited");
                reaper_state.terminate_session(&id).await;
            }
        }
    });

    let app = Router::new()
        .route("/", get(dashboard_page))
        .route("/dashboard", get(|| async { Redirect::to("/") }))
        .route("/favicon.ico", get(favicon_ico))
        .route("/favicon.svg", get(favicon_svg))
        .route("/handoff/favicon.ico", get(handoff_favicon_ico))
        .route("/handoff/favicon.svg", get(handoff_favicon_svg))
        .route("/manifest.webmanifest", get(manifest_webmanifest))
        .route("/manifest.json", get(manifest_webmanifest))
        .route("/site.webmanifest", get(manifest_webmanifest))
        .route("/sw.js", get(service_worker_js))
        .route("/icon-192.png", get(icon_192_png))
        .route("/icon-512.png", get(icon_512_png))
        .route("/icon-maskable-512.png", get(icon_maskable_512_png))
        .route("/download-worker.js", get(download_worker_js))
        .route("/assets/common.js", get(common_js))
        .route("/assets/common.css", get(common_css))
        .route("/assets/iconsets/{file}", get(pages::icon_set))
        .route("/health", get(health_check))
        .route("/api/auth/token", get(api_auth_token))
        .route("/extension/", get(extension::page))
        .route("/assets/extension.js", get(extension::javascript))
        .route("/assets/pairing.js", get(extension::pairing_javascript))
        .route("/assets/extension.css", get(extension::stylesheet))
        .route("/api/extension/pair", post(extension::pair))
        .route("/api/extension/config", get(extension::config))
        .route("/api/extension/connect", get(extension::connect))
        .route("/api/extension/nodes", get(extension::list))
        .route("/api/extension/nodes/{id}", delete(extension::revoke))
        .route(
            "/api/extension/nodes/{id}/tabs/{tab}/cdp",
            get(extension::cdp),
        )
        .route("/api/extension/nodes/{id}/changes", get(extension::changes))
        .route(
            "/api/extension/signals/stream",
            get(extension::signals_stream),
        )
        .route(
            "/api/extension/nodes/{id}/cdp",
            get(extension::automation::socket),
        )
        .route(
            "/api/extension/nodes/{id}/json/version",
            get(extension::automation::version),
        )
        .route(
            "/api/extension/nodes/{id}/json/version/",
            get(extension::automation::version),
        )
        .route(
            "/api/extension/nodes/{id}/command",
            post(extension::command),
        )
        .route("/json/version", get(json_version))
        .route("/json", get(json_list))
        .route("/json/list", get(json_list))
        // PUT only, as Chromium's own: a GET (an <img src>) must not open tabs.
        .route("/json/new", put(json_new))
        .route("/json/close/{id}", put(json_close))
        .route("/json/activate/{id}", put(json_activate))
        .route("/handoff/", get(handoff_page))
        .route("/handoff", get(|| async { Redirect::to("/handoff/") }))
        .route("/handoff/extensions", get(view_extensions::list))
        .route("/handoff/ext/{name}/{*path}", get(view_extensions::file))
        // Public links (see shares.rs): no sign-in, and nothing else of the node.
        .route("/share/{node}/{token}", get(share_page))
        .route(
            "/share/{node}/{token}/{what}",
            get(share_resource).post(share_resource),
        )
        .route("/api/shares", get(api_list_shares).post(api_create_share))
        .route("/api/qr", get(api_qr))
        .route("/api/notes", get(notes::api_summaries))
        .route(
            "/api/notes/{kind}/{id}",
            get(notes::api_list).post(notes::api_add),
        )
        .route(
            "/api/notes/{kind}/{id}/{note}",
            put(notes::api_edit).delete(notes::api_delete),
        )
        .route("/api/labels", get(labels::api_list))
        .route(
            "/api/labels/{name}",
            put(labels::api_put).delete(labels::api_delete),
        )
        .route("/api/labels/{name}/icon", get(labels::api_icon))
        .route(
            "/api/item-labels/{kind}/{id}",
            get(labels::api_item_get).put(labels::api_item_put),
        )
        .route("/api/label-sync", get(labels::api_sync))
        .route("/api/label-sync/merge", post(labels::api_sync_merge))
        .route("/api/label-sync/{name}", get(labels::api_sync_def))
        .route("/api/shares/{id}", delete(api_delete_share))
        .route("/chromium", get(handle_chromium_ws))
        .route("/firefox", get(handle_firefox_ws))
        .route("/devtools/page/{page_id}", get(handle_page_ws))
        .route(
            "/devtools/frontend/{session_id}/{*path}",
            get(devtools_frontend),
        )
        .route("/audio", get(handle_audio_ws))
        .route("/video", get(handle_video_ws))
        .route("/viewers", get(handle_viewers_ws))
        // REST Management APIs for sessions and profiles
        .route(
            "/api/sessions",
            get(api_list_sessions).post(api_create_session),
        )
        .route(
            "/api/sessions/{id}",
            get(api_get_session).delete(api_delete_session),
        )
        .route("/api/proxies", get(api_list_proxies))
        .route("/api/agents", get(looks::api_agents))
        .route(
            "/api/settings",
            get(api_get_settings).patch(api_update_settings),
        )
        .route("/api/sessions/{id}/proxy", post(api_session_set_proxy))
        .route("/api/sessions/{id}/vault", post(api_session_set_vault))
        .route(
            "/api/sessions/{id}/expire-unattached",
            post(api_expire_unattached),
        )
        .route("/api/sessions/{id}/passkey", post(api_session_passkey))
        .route(
            "/api/sessions/{id}/agent-passkey",
            post(api_session_agent_passkey),
        )
        .route("/api/sessions/{id}/agent", get(api_session_agent))
        .route("/api/pages/{page_id}/auth", post(api_page_auth))
        .route("/api/pages/{page_id}/save", post(page_save::api_page_save))
        .route(
            "/api/extension/nodes/{id}/tabs/{tab}/auth",
            post(api_extension_auth),
        )
        .route(
            "/api/pages/{page_id}/insert-text",
            post(api_page_insert_text),
        )
        .route("/api/sessions/{id}/autofill", post(api_session_autofill))
        .route(
            "/api/sessions/{id}/login",
            post(login_api::api_session_login),
        )
        .route("/api/pages/{page_id}/autofill", post(api_page_autofill))
        .route(
            "/api/extension/nodes/{id}/tabs/{tab}/autofill",
            post(api_extension_autofill),
        )
        .route(
            "/api/extension/nodes/{id}/tabs/{tab}/passkey",
            post(api_extension_passkey),
        )
        .route("/api/sessions/{id}/name", post(api_session_rename))
        .route("/api/sessions/{id}/history", get(api_session_history))
        .route("/api/sessions/{id}/screenshot", get(api_session_screenshot))
        .route(
            "/api/sessions/{id}/save-as-profile",
            post(api_session_save_as_profile),
        )
        .route("/api/sessions/{id}/popups", get(api_session_popups))
        .route("/api/sessions/{id}/x-input", post(api_session_x_input))
        .route("/api/agent-topic", post(api_agent_topic))
        .route("/api/passkey/{req}", get(api_passkey_status))
        .route("/api/secret-agent", get(api_secret_agent_info))
        .route("/api/secret-agent/next", get(api_secret_agent_next))
        .route("/api/secret-agent/{req}", post(api_secret_agent_done))
        .route("/api/secret-agent/{req}/note", post(api_secret_agent_note))
        .route("/api/sessions/{id}/record", post(api_session_start_record))
        .route(
            "/api/sessions/{id}/files",
            put(api_session_upload_file)
                .layer(axum::extract::DefaultBodyLimit::max(MAX_UPLOAD_BYTES)),
        )
        .route("/api/sessions/{id}/downloads", get(downloads::api_list))
        .route(
            "/api/sessions/{id}/downloads/{dl}",
            get(downloads::api_get).delete(downloads::api_delete),
        )
        .route(
            "/api/sessions/{id}/stop-record",
            post(api_session_stop_record),
        )
        .route(
            "/api/sessions/{id}/idle-timeout",
            post(api_session_idle_timeout),
        )
        .route(
            "/api/sessions/{id}/record-audio",
            post(api_session_record_audio),
        )
        .route(
            "/api/sessions/{id}/flight-recorder",
            post(api_session_flight_recorder),
        )
        .route(
            "/api/sessions/{id}/pause-record",
            post(api_session_pause_record),
        )
        .route(
            "/api/sessions/{id}/resume-record",
            post(api_session_resume_record),
        )
        .route(
            "/api/profiles",
            get(api_list_profiles).post(api_create_profile),
        )
        .route(
            "/api/profiles/{name}",
            get(api_get_profile)
                .patch(api_update_profile)
                .put(api_update_profile)
                .delete(api_delete_profile),
        )
        .route(
            "/api/profiles/{name}/icon",
            get(api_get_profile_icon)
                .put(api_set_profile_icon)
                .delete(api_delete_profile_icon),
        )
        .route("/api/profiles/{name}/clone", post(api_clone_profile))
        .route("/api/profiles/{name}/export", get(api_export_profile))
        .route(
            "/api/profiles/{name}/import",
            post(api_import_profile).layer(axum::extract::DefaultBodyLimit::max(MAX_UPLOAD_BYTES)),
        )
        .route("/api/profiles/{name}/clear", post(api_clear_profile))
        .route(
            "/api/profiles/{name}/backups",
            get(api_list_backups).post(api_create_backup),
        )
        .route(
            "/api/profiles/{name}/backups/{backup}",
            delete(api_delete_backup),
        )
        .route(
            "/api/profiles/{name}/backups/{backup}/restore",
            post(api_restore_backup),
        )
        .route("/api/profiles/{name}/transfer", post(api_transfer_profile))
        .route(
            "/api/profiles/{name}/handoff",
            post(replication::api_handoff_profile),
        )
        .route("/api/replicas", get(replication::api_list_copies))
        .route(
            "/api/replicas/{id}",
            put(replication::api_replica_apply).delete(replication::api_delete_replica),
        )
        .route(
            "/api/replicas/{id}/plan",
            post(replication::api_replica_plan),
        )
        .route(
            "/api/replicas/{id}/promote",
            post(replication::api_promote_replica),
        )
        // Recording APIs
        .route("/api/recordings", get(api_list_recordings))
        .route(
            "/api/recordings/{id}",
            get(api_get_recording).delete(api_delete_recording),
        )
        .route("/api/recordings/{id}/frames", get(api_get_recording_frames))
        .route("/api/recordings/{id}/seek", get(api_seek_recording))
        .route("/api/recordings/{id}/audio", get(api_get_recording_audio))
        .route(
            "/api/recordings/{id}/export.webm",
            get(api_export_recording),
        )
        .route(
            "/api/recordings/{id}/export-concise.webm",
            get(api_export_recording_concise),
        )
        .route("/api/recordings/merge", post(api_merge_recordings))
        .route("/api/recordings/{id}/keep", post(api_set_recording_keep))
        .route("/api/favicon", get(api_site_favicon))
        .route(
            "/api/recordings/{id}/favicon",
            get(api_get_recording_favicon),
        )
        .route(
            "/api/recordings/vacuum",
            get(api_vacuum_plan).post(api_vacuum_recordings),
        )
        // Peer-to-Peer Mesh APIs
        .route("/api/mesh/node", get(api_mesh_node))
        .route("/api/mesh/overview", get(api_mesh_overview))
        .route("/api/mesh/placement", post(api_place_browser))
        .route("/api/ephemeral/sessions", post(ephemeral::create))
        .route("/api/ephemeral/nodes", post(ephemeral::create_node))
        .route("/api/ephemeral/{id}", delete(ephemeral::delete_node))
        .route(
            "/api/ephemeral/{id}/sessions",
            post(ephemeral::create_node_session),
        )
        .route(
            "/api/ephemeral/{id}/proxy/{*path}",
            any(ephemeral::ui_proxy),
        )
        .route("/api/ephemeral/{id}/ws/{*path}", get(ephemeral::ui_ws))
        .route("/api/run", post(run_api::api_run))
        .route("/api/ws/overview", get(handle_overview_ws))
        .route("/api/peers", get(api_list_peers).post(api_add_peer))
        .route("/api/peers/{peer}", delete(api_remove_peer))
        // Everything else for a peer is forwarded to it (see `peer_target`).
        .route("/api/peers/{peer}/{*rest}", any(api_peer_forward))
        .merge(oidc.as_ref().map_or_else(Router::new, |o| o.router()))
        .with_state(state.clone())
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            overview::invalidate_after_changes,
        ))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            auth::layer,
        ));

    // An ephemeral node serves its browser and session only: no web UI, no mesh.
    let app = if state.ephemeral_node {
        app.layer(axum::middleware::from_fn(ephemeral_surface::restrict))
    } else {
        app
    };

    tokio::spawn(shutdown_on_signal(state));
    let listener = tokio::net::TcpListener::bind(args.bind).await?;
    // Live views send many small messages (input, acknowledgements): with Nagle's
    // algorithm each waits for the previous one's ACK, ~40 ms per round.
    use axum::serve::ListenerExt;
    let listener = listener.tap_io(|tcp| {
        let _ = tcp.set_nodelay(true);
    });
    axum::serve(listener, app).await?;

    Ok(())
}

async fn health_check(State(state): State<AppState>) -> impl IntoResponse {
    let active_sessions = state.counted_sessions().await;
    let mut supported_engines = vec!["chromium"];
    if state.config.firefox_bin.is_some() {
        supported_engines.push("firefox");
    }
    Json(serde_json::json!({
        "status": "ok",
        "node": state.node_name,
        "active_sessions": active_sessions,
        "max_sessions": state.max_sessions,
        "peers_count": state.peers.read().await.len(),
        "supported_engines": supported_engines,
    }))
}

/// On SIGTERM/SIGINT (a restart or deploy) the browsers keep running for the next
/// daemon to adopt: save every session's record, hand Firefox's single WebDriver
/// session back (it would otherwise stay taken), and let the recordings finish
/// (the next daemon continues them in new ones, as the records say). Then exit:
/// open live-view sockets would stall a graceful server shutdown.
async fn shutdown_on_signal(state: AppState) {
    use tokio::signal::unix::{signal, SignalKind};
    let (Ok(mut term), Ok(mut int)) = (
        signal(SignalKind::terminate()),
        signal(SignalKind::interrupt()),
    ) else {
        return;
    };
    tokio::select! {
        _ = term.recv() => {}
        _ = int.recv() => {}
    }
    info!("Shutting down: sessions stay running");
    state.history.flush().await;
    let sessions: Vec<ManagedSession> = state.sessions.read().await.values().cloned().collect();
    // Records first: they say which sessions were recording.
    for session in &sessions {
        state.persist_session(session).await;
    }
    for session in &sessions {
        if let Some(ref hub) = session.bidi {
            hub.end().await;
        }
    }
    let ids: Vec<Uuid> = {
        let recs = state.active_recordings.read().await;
        for handle in recs.values() {
            handle.stop();
        }
        recs.values().map(|h| h.recording_id).collect()
    };
    let deadline = Instant::now() + Duration::from_secs(8);
    while Instant::now() < deadline && !ids.is_empty() {
        let pending = recorder::list_recordings(&state.recorder_config)
            .await
            .iter()
            .any(|m| m.status == "recording" && ids.contains(&m.id));
        if !pending {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    info!(sessions = sessions.len(), recordings = ids.len(), "Exiting");
    std::process::exit(0);
}

#[cfg(test)]
mod hoist_tests {
    #[test]
    fn subcommands_answer_to_unambiguous_prefixes() {
        let parse = |args: &[&str]| {
            let argv = super::scope_list_args(args.iter().map(Into::into).collect());
            let m = super::cli_command().try_get_matches_from(argv)?;
            <super::Cli as clap::FromArgMatches>::from_arg_matches(&m)
        };
        assert!(matches!(
            parse(&["bd", "no"]).unwrap().command,
            super::Command::Node(_)
        ));
        assert!(matches!(
            parse(&["bd", "p", "ls"]).unwrap().command,
            super::Command::Profile(_)
        ));
        assert!(matches!(
            parse(&["bd", "ta", "--local"]).unwrap().command,
            super::Command::Tabs(_)
        ));
        // `t` is tabs or tui: ambiguous, an error rather than a guess.
        assert!(parse(&["bd", "t"]).is_err());
    }

    #[test]
    fn tab_and_node_flags_are_validated_by_the_selected_action() {
        let parse = |args: &[&str]| {
            super::cli_command().try_get_matches_from(super::scope_list_args(
                args.iter().map(Into::into).collect(),
            ))
        };
        for args in [
            &["bd", "tabs", "new", "--active", "example.org"][..],
            &["bd", "tabs", "--active", "new", "example.org"],
            &["bd", "tabs", "new", "--sessions", "example.org"],
            &["bd", "tabs", "active", "--active"],
            &["bd", "tabs", "close", "--json", "firefox:1"],
            &["bd", "tui", "--json"],
            &["bd", "mcp", "--json"],
            &["bd", "tabs", "text", "--audible", "firefox:1"],
            &["bd", "tabs", "close", "-o", "name", "firefox:1"],
            &["bd", "node", "set", "--local"],
            &["bd", "node", "--local", "remove", "peer"],
        ] {
            assert!(parse(args).is_err(), "{args:?}");
        }
        for args in [
            &["bd", "tabs", "--local", "--active", "--json"][..],
            &["bd", "tabs", "--site", "meet.jit.si", "list"],
            &["bd", "tabs", "--local", "text", "firefox:1", "-"],
            &["bd", "tabs", "new", "--no-activate", "example.org"],
            &["bd", "tabs", "list", "--active"],
            &["bd", "node", "--local", "--json"],
            &["bd", "node", "show", "--local", "firefox"],
        ] {
            assert!(parse(args).is_ok(), "{args:?}");
        }
    }

    use super::hoist_conn_args;

    fn run(args: &[&str]) -> Vec<String> {
        hoist_conn_args(args.iter().map(Into::into).collect())
            .into_iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn client_options_move_after_the_command() {
        assert_eq!(
            run(&["bd", "--url", "http://x", "--json", "session", "list"]),
            ["bd", "session", "--url", "http://x", "--json", "list"]
        );
        assert_eq!(
            run(&["bd", "--secret-file=/s", "tui"]),
            ["bd", "tui", "--secret-file=/s"]
        );
    }

    #[test]
    fn other_arguments_stay() {
        assert_eq!(
            run(&["bd", "session", "--url", "http://x", "list"]),
            ["bd", "session", "--url", "http://x", "list"]
        );
        assert_eq!(run(&["bd", "--help"]), ["bd", "--help"]);
        assert_eq!(run(&["bd"]), ["bd"]);
    }
}
