mod chats;
mod daemon;
mod fold;
mod media;
mod meta;
mod notify;
mod protocol;
mod qr;
mod receive;

use std::io::Write;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::UNIX_EPOCH;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use directories::BaseDirs;
use futures::{channel::oneshot, future};
use presage::libsignal_service::configuration::SignalServers;
use presage::manager::Registered;
use presage::model::identity::OnNewIdentity;
use presage::Manager;
use presage_store_sqlite::SqliteStore;

use crate::daemon::{Daemon, Paths};
use crate::protocol::{Event, Response};

pub type Mgr = Manager<SqliteStore, Registered>;

#[derive(Parser)]
#[command(
    name = "bloodtype-signal-helper",
    about = "Signal companion process for Blood Type"
)]
struct Cli {
    /// Directory for messages, attachments and avatars
    #[arg(long, env = "BLOODTYPE_SIGNAL_DIR")]
    data_dir: Option<PathBuf>,

    /// Optional SQLCipher passphrase
    #[arg(long, env = "BLOODTYPE_SIGNAL_PASSPHRASE", hide_env_values = true)]
    passphrase: Option<String>,

    #[command(subcommand)]
    cmd: CliCmd,
}

#[derive(Subcommand)]
enum CliCmd {
    /// Print registration and store status as one JSON object
    Status,
    /// Link as a secondary device, printing JSON events
    Link {
        #[arg(long, default_value = "Blood Type")]
        device_name: String,
        #[arg(long)]
        qr_png: Option<PathBuf>,
        /// Also print the code to stderr, to scan from a terminal
        #[arg(long)]
        ascii_qr: bool,
    },
    /// Answer line-JSON requests on stdin and report Signal events on stdout
    Daemon,
}

pub struct Emitter;

impl Emitter {
    fn line(&self, value: &impl serde::Serialize) {
        if let Ok(line) = serde_json::to_string(value) {
            let mut out = std::io::stdout().lock();
            let _ = writeln!(out, "{line}").and_then(|()| out.flush());
        }
    }

    pub fn event(&self, event: Event) {
        self.line(&event);
    }

    pub fn response(&self, response: Response) {
        self.line(&response);
    }
}

pub fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// Everything this process writes is private to its user.
#[cfg(unix)]
fn keep_private(dir: &std::path::Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    Ok(())
}

#[cfg(not(unix))]
fn keep_private(_: &std::path::Path) -> Result<()> {
    Ok(())
}

#[tokio::main(flavor = "multi_thread")]
async fn main() -> Result<()> {
    let filter = tracing_subscriber::EnvFilter::builder()
        .with_default_directive(tracing::metadata::LevelFilter::WARN.into())
        .from_env_lossy()
        .add_directive("libsignal=error".parse()?);
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(filter)
        .init();

    let cli = Cli::parse();
    let data = match cli.data_dir {
        Some(dir) => dir,
        None => BaseDirs::new()
            .context("could not find the local data directory")?
            .data_local_dir()
            .join("bloodtype-signal"),
    };
    std::fs::create_dir_all(&data)?;
    keep_private(&data)?;
    let db = data.join("presage.db3");
    let store = SqliteStore::open_with_passphrase(
        db.to_str().context("the data directory is not UTF-8")?,
        cli.passphrase.as_deref(),
        OnNewIdentity::Trust,
    )
    .await
    .context("could not open the message store")?;
    let paths = Paths { data, db };

    let work = async move {
        match cli.cmd {
            CliCmd::Status => {
                let daemon = Daemon::open(store, paths, Rc::new(Emitter)).await?;
                Emitter.line(&daemon.status().await);
                Ok(())
            }
            CliCmd::Link {
                device_name,
                qr_png,
                ascii_qr,
            } => {
                let code = qr_png.unwrap_or_else(|| paths.new_code());
                link(store, device_name, code, ascii_qr).await
            }
            CliCmd::Daemon => {
                Daemon::open(store, paths, Rc::new(Emitter))
                    .await?
                    .run()
                    .await
            }
        }
    };
    tokio::task::LocalSet::new().run_until(work).await
}

async fn link(store: SqliteStore, name: String, code: PathBuf, ascii: bool) -> Result<()> {
    let (tx, rx) = oneshot::channel();
    let linking = Manager::link_secondary_device(store, SignalServers::Production, name, tx);
    let show = async {
        let Ok(url) = rx.await else { return };
        let url = url.to_string();
        if let Err(err) = qr::write_qr_png(&url, &code) {
            tracing::error!(%err, "could not write the code");
        }
        if ascii {
            let _ = qr2term::print_qr(&url);
        }
        let png_path = code.display().to_string();
        Emitter.event(Event::Qr { url, png_path });
    };
    let (linked, ()) = future::join(linking, show).await;
    let mgr = linked.context("linking failed")?;
    let _ = mgr.sync_from_storage_service().await;
    Emitter.event(Event::Linked {
        aci: chats::me(&mgr).to_string(),
    });
    Ok(())
}
