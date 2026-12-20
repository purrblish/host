use std::{net::SocketAddr, path::PathBuf};

/// Name of the per-host subdirectory that is served to clients.
pub const LIVE_DIR: &str = "live";

#[derive(clap::ValueEnum, Clone, Copy, Debug)]
pub enum LogFormat {
    Text,
    TextColor,
    Json,
}

#[derive(Debug, clap::Parser)]
#[command(version, about)]
pub struct HostSettings {
    /// Dev mode: TURN OFF ALL AUTHENTICATION and use the first path segment as
    /// the host directory instead of the `Host` header. Useful for
    /// `http://localhost:8080/foo.example.com/`.
    #[arg(long, env = "DEV_MODE")]
    pub dev: bool,

    /// Host name that only takes deploys, for any site: the site is the
    /// first path segment, as in `https://deploy.example.net/foo.example.com/`.
    /// Lets a site be deployed before its own name points here.
    #[arg(long, env = "DEPLOY_HOST")]
    pub deploy_host: Option<String>,

    /// Address the server should bind to.
    #[arg(long, env = "LISTEN_ADDR", default_value = "127.0.0.1:8080")]
    pub listen_addr: SocketAddr,

    /// Defines how the log output will be formatted
    #[arg(value_enum, long, env = "LOG_FORMAT", default_value_t = LogFormat::TextColor)]
    pub log_format: LogFormat,

    /// Defines how noisy the server should be: trace, debug, info, warn or error
    #[arg(long, env = "LOG_LEVEL", default_value = "info")]
    pub log_level: tracing::Level,

    /// Maximum accepted upload size for a deploy, in bytes.
    #[arg(long, env = "MAX_UPLOAD_BYTES", default_value_t = 512 * 1024 * 1024)]
    pub max_upload_bytes: u64,

    /// Root directory containing per-host subdirectories.
    #[arg(long, env = "ROOT_DIR")]
    pub root_dir: PathBuf,

    /// Limits the number of threads used - defaults to the number of CPU cores
    #[arg(long, env = "THREADS")]
    pub threads: Option<usize>,
}

/// What every request handler gets to work with.
#[derive(Debug)]
pub struct AppState {
    pub dev: bool,
    pub deploy_host: Option<String>,
    pub max_upload_bytes: u64,
    pub root_dir: PathBuf,
}

impl AppState {
    pub fn from_cli(cli: HostSettings, root_dir: PathBuf) -> Self {
        Self {
            dev: cli.dev,
            deploy_host: cli.deploy_host.as_deref().map(crate::normalize_host),
            max_upload_bytes: cli.max_upload_bytes,
            root_dir,
        }
    }
}
