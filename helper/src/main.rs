mod protocol;
mod qr;
mod state;

use std::cell::RefCell;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Mutex;
use std::time::UNIX_EPOCH;

use anyhow::{anyhow, Context, Result};
use clap::{Parser, Subcommand};
use directories::BaseDirs;
use futures::{channel::oneshot, future, pin_mut, StreamExt};
use mime_guess::mime::APPLICATION_OCTET_STREAM;
use presage::libsignal_service::configuration::SignalServers;
use presage::libsignal_service::content::{ContentBody, DataMessage, GroupContextV2, Reaction};
use presage::libsignal_service::protocol::ServiceId;
use presage::libsignal_service::sender::AttachmentSpec;
use presage::manager::Registered;
use presage::model::identity::OnNewIdentity;
use presage::model::messages::Received;
use presage::store::{ContentExt, StateStore, Store, Thread};
use presage::Manager;
use presage_store_sqlite::SqliteStore;
use tokio::io::{AsyncBufReadExt, BufReader};
use tracing::{error, info, warn};

use crate::protocol::{Command, Event, Request, Response, StatusDto};
use crate::state::{
    collect_threads, display_name_for_service_id, ensure_attachments_downloaded,
    extract_data_message, get_thread_messages, parse_thread_id, search_messages,
    summarize_data_message, thread_name, thread_to_id, LocalMeta,
};

#[derive(Parser)]
#[command(
    name = "bloodtype-signal-helper",
    about = "Lightweight Rust presage line-JSON helper for Blood Type"
)]
struct Cli {
    /// Directory for presage.db3, attachments, and link-qr.png
    #[arg(long, env = "BLOODTYPE_SIGNAL_DIR")]
    data_dir: Option<PathBuf>,

    /// Optional SQLCipher passphrase (can also be supplied via env)
    #[arg(long, env = "BLOODTYPE_SIGNAL_PASSPHRASE")]
    passphrase: Option<String>,

    #[command(subcommand)]
    cmd: CliCmd,
}

#[derive(Subcommand)]
enum CliCmd {
    /// Print registration and store status as one JSON object
    Status,
    /// Link as a secondary device, writing a PNG QR code and printing JSON events
    Link {
        #[arg(long, default_value = "Blood Type (Bazzite)")]
        device_name: String,
        #[arg(long)]
        qr_png: Option<PathBuf>,
        /// Also print ASCII QR to stderr (useful when run interactively in a terminal)
        #[arg(long)]
        ascii_qr: bool,
    },
    /// Run persistent line-JSON RPC + live Signal message event stream on stdin/stdout
    Daemon,
}

struct Emitter {
    out: Mutex<std::io::Stdout>,
}

impl Emitter {
    fn new() -> Self {
        Self {
            out: Mutex::new(std::io::stdout()),
        }
    }

    fn emit_json(&self, val: &impl serde::Serialize) {
        if let Ok(line) = serde_json::to_string(val) {
            if let Ok(mut guard) = self.out.lock() {
                let _ = writeln!(guard, "{line}");
                let _ = guard.flush();
            }
        }
    }

    fn event(&self, ev: Event) {
        self.emit_json(&ev);
    }

    fn response(&self, resp: Response) {
        self.emit_json(&resp);
    }
}

fn default_data_dir() -> Result<PathBuf> {
    if let Some(base) = BaseDirs::new() {
        return Ok(base.data_local_dir().join("bloodtype-signal"));
    }
    Err(anyhow!("could not resolve XDG local data directory"))
}

fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[tokio::main(flavor = "multi_thread")]
async fn main() -> Result<()> {
    let filter = tracing_subscriber::EnvFilter::builder()
        .with_default_directive(tracing::metadata::LevelFilter::WARN.into())
        .from_env_lossy()
        .add_directive("libsignal=error".parse().unwrap());
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(filter)
        .init();

    let cli = Cli::parse();
    let data_dir = match cli.data_dir {
        Some(d) => d,
        None => default_data_dir()?,
    };
    std::fs::create_dir_all(&data_dir)?;
    let attachments_dir = data_dir.join("attachments");
    std::fs::create_dir_all(&attachments_dir)?;
    let db_path = data_dir.join("presage.db3");
    let meta_path = data_dir.join("sidekick-state.json");
    let default_qr_png = data_dir.join("link-qr.png");

    let store = SqliteStore::open_with_passphrase(
        db_path.to_str().context("non-UTF8 db path")?,
        cli.passphrase.as_deref(),
        OnNewIdentity::Trust,
    )
    .await
    .context("failed to open presage SQLite store")?;

    let emitter = Rc::new(Emitter::new());
    let local = tokio::task::LocalSet::new();

    match cli.cmd {
        CliCmd::Status => {
            local
                .run_until(async move {
                    let meta = LocalMeta::load(&meta_path);
                    let status = build_status(&store, &db_path, &meta).await;
                    emitter.emit_json(&status);
                    Ok(())
                })
                .await
        }
        CliCmd::Link {
            device_name,
            qr_png,
            ascii_qr,
        } => {
            let qr_path = qr_png.unwrap_or(default_qr_png);
            local
                .run_until(async move {
                    run_link(store, device_name, qr_path, ascii_qr, emitter).await?;
                    Ok(())
                })
                .await
        }
        CliCmd::Daemon => {
            local
                .run_until(async move {
                    run_daemon(
                        store,
                        db_path,
                        meta_path,
                        attachments_dir,
                        default_qr_png,
                        emitter,
                    )
                    .await
                })
                .await
        }
    }
}

async fn build_status(store: &SqliteStore, db_path: &Path, meta: &LocalMeta) -> StatusDto {
    let linked = store.is_registered().await;
    if !linked {
        return StatusDto {
            linked: false,
            aci: None,
            phone: None,
            db_path: db_path.display().to_string(),
            contacts: 0,
            groups: 0,
            total_unread: 0,
        };
    }

    match Manager::load_registered(store.clone()).await {
        Ok(manager) => {
            let aci = Some(manager.registration_data().service_ids.aci.to_string());
            let phone = Some(manager.registration_data().phone_number.to_string());
            let (_, contacts, groups, total_unread) =
                collect_threads(&manager, meta, 200).await.unwrap_or((vec![], 0, 0, 0));
            StatusDto {
                linked: true,
                aci,
                phone,
                db_path: db_path.display().to_string(),
                contacts,
                groups,
                total_unread,
            }
        }
        Err(_) => StatusDto {
            linked: false,
            aci: None,
            phone: None,
            db_path: db_path.display().to_string(),
            contacts: 0,
            groups: 0,
            total_unread: 0,
        },
    }
}

async fn run_link(
    store: SqliteStore,
    device_name: String,
    qr_path: PathBuf,
    ascii_qr: bool,
    emitter: Rc<Emitter>,
) -> Result<Manager<SqliteStore, Registered>> {
    let (tx, rx) = oneshot::channel();
    let emitter_qr = emitter.clone();
    let qr_path_clone = qr_path.clone();

    let (link_res, _) = future::join(
        Manager::link_secondary_device(store, SignalServers::Production, device_name, tx),
        async move {
            match rx.await {
                Ok(url) => {
                    let url_str = url.to_string();
                    if let Err(err) = qr::write_qr_png(&url_str, &qr_path_clone) {
                        error!(%err, "failed to write QR PNG");
                    }
                    if ascii_qr {
                        let _ = qr2term::print_qr(&url_str);
                    }
                    emitter_qr.event(Event::Qr {
                        url: url_str,
                        png_path: qr_path_clone.display().to_string(),
                    });
                }
                Err(err) => {
                    warn!(%err, "provisioning URL channel closed before URL arrived");
                }
            }
        },
    )
    .await;

    let manager = link_res.context("Signal secondary device linking failed")?;
    let aci = manager.registration_data().service_ids.aci.to_string();
    let _ = manager.sync_from_storage_service().await;
    emitter.event(Event::Linked { aci });
    Ok(manager)
}

fn spawn_receiver(
    mut manager: Manager<SqliteStore, Registered>,
    attachments_dir: PathBuf,
    emitter: Rc<Emitter>,
) {
    tokio::task::spawn_local(async move {
        let mut backoff_secs = 2u64;
        loop {
            match manager.receive_messages().await {
                Ok(stream) => {
                    backoff_secs = 2;
                    pin_mut!(stream);
                    while let Some(item) = stream.next().await {
                        match item {
                            Received::QueueEmpty => {
                                emitter.event(Event::SyncComplete);
                            }
                            Received::Content(content) => {
                                emit_incoming(&manager, &attachments_dir, &emitter, &content).await;
                            }
                            Received::DecryptionError(err) => {
                                warn!("decryption error: {err:?}");
                            }
                        }
                    }
                }
                Err(err) => {
                    emitter.event(Event::Error {
                        message: format!("receive stream disconnected: {err}"),
                    });
                }
            }
            tokio::time::sleep(std::time::Duration::from_secs(backoff_secs)).await;
            backoff_secs = (backoff_secs * 2).min(30);
        }
    });
}

async fn emit_incoming<S: Store>(
    manager: &Manager<S, Registered>,
    attachments_dir: &Path,
    emitter: &Emitter,
    content: &presage::libsignal_service::content::Content,
) {
    let Ok(thread) = Thread::try_from(content) else {
        return;
    };
    let Some((dm, is_sync_sent)) = extract_data_message(content) else {
        return;
    };

    let my_aci = manager.registration_data().service_ids.aci;
    let from_me = is_sync_sent || content.metadata.sender.raw_uuid() == my_aci;
    let tid = thread_to_id(&thread);
    let tname = thread_name(manager, &thread).await;
    let sender_id = content.metadata.sender.service_id_string();
    let sender_name = if from_me {
        "You".to_string()
    } else {
        display_name_for_service_id(manager, &content.metadata.sender).await
    };

    if let Some(ref rxn) = dm.reaction {
        if let (Some(emoji), Some(target_ts)) = (rxn.emoji.clone(), rxn.target_sent_timestamp) {
            emitter.event(Event::Reaction {
                thread_id: tid,
                thread_name: tname,
                sender_name,
                emoji,
                target_timestamp: target_ts,
                remove: rxn.remove.unwrap_or(false),
            });
        }
        return;
    }

    let Some(body) = summarize_data_message(dm) else {
        return;
    };
    let ts = content.timestamp();
    let attachments =
        ensure_attachments_downloaded(manager, attachments_dir, ts, &dm.attachments, true).await;

    emitter.event(Event::Message {
        thread_id: tid,
        thread_name: tname,
        is_group: matches!(thread, Thread::Group(_)),
        sender_id,
        sender_name,
        from_me,
        timestamp: ts,
        body,
        attachments,
    });
}

async fn run_daemon(
    store: SqliteStore,
    db_path: PathBuf,
    meta_path: PathBuf,
    attachments_dir: PathBuf,
    qr_path: PathBuf,
    emitter: Rc<Emitter>,
) -> Result<()> {
    let meta = Rc::new(RefCell::new(LocalMeta::load(&meta_path)));
    let manager_slot: Rc<RefCell<Option<Manager<SqliteStore, Registered>>>> =
        Rc::new(RefCell::new(None));
    let link_task: Rc<RefCell<Option<tokio::task::JoinHandle<()>>>> = Rc::new(RefCell::new(None));

    if store.is_registered().await {
        match Manager::load_registered(store.clone()).await {
            Ok(mgr) => {
                let aci = mgr.registration_data().service_ids.aci.to_string();
                spawn_receiver(mgr.clone(), attachments_dir.clone(), emitter.clone());
                *manager_slot.borrow_mut() = Some(mgr);
                emitter.event(Event::Ready {
                    linked: true,
                    aci: Some(aci),
                    db_path: db_path.display().to_string(),
                });
            }
            Err(err) => {
                emitter.event(Event::Error {
                    message: format!("failed to load registered session: {err}"),
                });
                emitter.event(Event::Ready {
                    linked: false,
                    aci: None,
                    db_path: db_path.display().to_string(),
                });
            }
        }
    } else {
        emitter.event(Event::Ready {
            linked: false,
            aci: None,
            db_path: db_path.display().to_string(),
        });
    }

    let stdin = tokio::io::stdin();
    let mut lines = BufReader::new(stdin).lines();

    while let Some(line) = lines.next_line().await? {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: Request = match serde_json::from_str(trimmed) {
            Ok(r) => r,
            Err(err) => {
                emitter.event(Event::Error {
                    message: format!("invalid JSON request: {err}"),
                });
                continue;
            }
        };

        let resp = handle_request(
            req,
            &store,
            &db_path,
            &meta_path,
            &attachments_dir,
            &qr_path,
            &meta,
            &manager_slot,
            &link_task,
            &emitter,
        )
        .await;
        emitter.response(resp);
    }

    info!("stdin closed, shutting down daemon");
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn handle_request(
    req: Request,
    store: &SqliteStore,
    db_path: &Path,
    meta_path: &Path,
    attachments_dir: &Path,
    qr_path: &Path,
    meta: &Rc<RefCell<LocalMeta>>,
    manager_slot: &Rc<RefCell<Option<Manager<SqliteStore, Registered>>>>,
    link_task: &Rc<RefCell<Option<tokio::task::JoinHandle<()>>>>,
    emitter: &Rc<Emitter>,
) -> Response {
    let id = req.id;

    match req.cmd {
        Command::Status => {
            let status = build_status(store, db_path, &meta.borrow()).await;
            Response::ok(id, status)
        }
        Command::Link { device_name } => {
            if manager_slot.borrow().is_some() {
                return Response::err(id, "already linked; unlink first to re-link");
            }
            // Cancel any previous unfinished link attempt before starting a fresh QR handshake.
            if let Some(prev) = link_task.borrow_mut().take() {
                prev.abort();
            }

            let qr_dir = qr_path.parent().unwrap_or_else(|| Path::new("."));
            let unique_qr_path = qr_dir.join(format!("link-qr-{}.png", now_millis()));
            let (tx, rx) = oneshot::channel();

            let store_bg = store.clone();
            let attachments_bg = attachments_dir.to_path_buf();
            let manager_slot_bg = manager_slot.clone();
            let emitter_bg = emitter.clone();

            let handle = tokio::task::spawn_local(async move {
                match Manager::link_secondary_device(
                    store_bg,
                    SignalServers::Production,
                    device_name,
                    tx,
                )
                .await
                {
                    Ok(mgr) => {
                        let aci = mgr.registration_data().service_ids.aci.to_string();
                        let _ = mgr.sync_from_storage_service().await;
                        spawn_receiver(mgr.clone(), attachments_bg, emitter_bg.clone());
                        *manager_slot_bg.borrow_mut() = Some(mgr);
                        emitter_bg.event(Event::Linked { aci });
                    }
                    Err(err) => {
                        emitter_bg.event(Event::Error {
                            message: format!("Signal linking failed: {err}"),
                        });
                    }
                }
            });
            *link_task.borrow_mut() = Some(handle);

            // Wait only for the provisioning URL (typically <1s), write the QR PNG, and
            // immediately return so stdin stays responsive while the user scans the QR code.
            match tokio::time::timeout(std::time::Duration::from_secs(12), rx).await {
                Ok(Ok(url)) => {
                    let url_str = url.to_string();
                    if let Err(err) = qr::write_qr_png(&url_str, &unique_qr_path) {
                        return Response::err(id, format!("failed to write QR PNG: {err}"));
                    }
                    let png_str = unique_qr_path.display().to_string();
                    emitter.event(Event::Qr {
                        url: url_str.clone(),
                        png_path: png_str.clone(),
                    });
                    Response::ok(
                        id,
                        serde_json::json!({
                            "status": "qr",
                            "url": url_str,
                            "png_path": png_str,
                        }),
                    )
                }
                Ok(Err(_)) => Response::err(id, "Signal server closed linking session before issuing QR"),
                Err(_) => Response::err(id, "timed out waiting for Signal linking QR URL"),
            }
        }
        cmd => {
            let Some(mut mgr) = manager_slot.borrow().clone() else {
                return Response::err(id, "not linked yet; run Link Signal Device first");
            };

            match cmd {
                Command::ListThreads { limit } => {
                    match collect_threads(&mgr, &meta.borrow(), limit).await {
                        Ok((threads, contacts, groups, total_unread)) => Response::ok(
                            id,
                            serde_json::json!({
                                "threads": threads,
                                "contacts": contacts,
                                "groups": groups,
                                "total_unread": total_unread,
                            }),
                        ),
                        Err(err) => Response::err(id, err.to_string()),
                    }
                }
                Command::GetMessages { thread_id, limit } => {
                    let thread = match parse_thread_id(&thread_id) {
                        Ok(t) => t,
                        Err(err) => return Response::err(id, err.to_string()),
                    };
                    match get_thread_messages(&mgr, attachments_dir, &thread, limit).await {
                        Ok(messages) => Response::ok(
                            id,
                            serde_json::json!({
                                "thread_id": thread_id,
                                "thread_name": thread_name(&mgr, &thread).await,
                                "messages": messages,
                            }),
                        ),
                        Err(err) => Response::err(id, err.to_string()),
                    }
                }
                Command::Send {
                    thread_id,
                    body,
                    attachment,
                } => {
                    let thread = match parse_thread_id(&thread_id) {
                        Ok(t) => t,
                        Err(err) => return Response::err(id, err.to_string()),
                    };
                    let ts = now_millis();
                    let attachments = match attachment {
                        Some(path_str) if !path_str.trim().is_empty() => {
                            match upload_one_attachment(&mgr, Path::new(path_str.trim())).await {
                                Ok(ptr) => vec![ptr],
                                Err(err) => return Response::err(id, err.to_string()),
                            }
                        }
                        _ => vec![],
                    };

                    let body_opt = if body.trim().is_empty() {
                        None
                    } else {
                        Some(body)
                    };

                    let send_res = match thread {
                        Thread::Contact(sid) => {
                            let dm = DataMessage {
                                body: body_opt,
                                attachments,
                                timestamp: Some(ts),
                                ..Default::default()
                            };
                            mgr.send_message(sid, ContentBody::DataMessage(dm), ts)
                                .await
                        }
                        Thread::Group(master_key) => {
                            let dm = DataMessage {
                                body: body_opt,
                                attachments,
                                timestamp: Some(ts),
                                group_v2: Some(GroupContextV2 {
                                    master_key: Some(master_key.to_vec()),
                                    revision: Some(0),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            };
                            mgr.send_message_to_group(&master_key, ContentBody::DataMessage(dm), ts)
                                .await
                        }
                    };

                    match send_res {
                        Ok(_) => {
                            meta.borrow_mut().mark_read(&thread_id, ts, meta_path);
                            Response::ok(id, serde_json::json!({ "sent": true, "timestamp": ts }))
                        }
                        Err(err) => Response::err(id, format!("send failed: {err}")),
                    }
                }
                Command::React {
                    thread_id,
                    target_author,
                    target_timestamp,
                    emoji,
                    remove,
                } => {
                    let thread = match parse_thread_id(&thread_id) {
                        Ok(t) => t,
                        Err(err) => return Response::err(id, err.to_string()),
                    };
                    let target_sid = match ServiceId::parse_from_service_id_string(&target_author) {
                        Some(s) => s,
                        None => return Response::err(id, format!("invalid target_author: {target_author}")),
                    };
                    let ts = now_millis();
                    let reaction = Reaction {
                        emoji: Some(emoji),
                        remove: Some(remove),
                        target_author_aci: Some(target_sid.service_id_string()),
                        target_sent_timestamp: Some(target_timestamp),
                        ..Default::default()
                    };

                    let send_res = match thread {
                        Thread::Contact(sid) => {
                            let dm = DataMessage {
                                reaction: Some(reaction),
                                timestamp: Some(ts),
                                ..Default::default()
                            };
                            mgr.send_message(sid, ContentBody::DataMessage(dm), ts)
                                .await
                        }
                        Thread::Group(master_key) => {
                            let dm = DataMessage {
                                reaction: Some(reaction),
                                timestamp: Some(ts),
                                group_v2: Some(GroupContextV2 {
                                    master_key: Some(master_key.to_vec()),
                                    revision: Some(0),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            };
                            mgr.send_message_to_group(&master_key, ContentBody::DataMessage(dm), ts)
                                .await
                        }
                    };

                    match send_res {
                        Ok(_) => Response::ok(id, serde_json::json!({ "reacted": true })),
                        Err(err) => Response::err(id, format!("reaction failed: {err}")),
                    }
                }
                Command::MarkRead { thread_id } => {
                    let ts = now_millis();
                    meta.borrow_mut().mark_read(&thread_id, ts, meta_path);
                    Response::ok(id, serde_json::json!({ "marked_read": true, "timestamp": ts }))
                }
                Command::Search { query, limit } => match search_messages(&mgr, &query, limit).await
                {
                    Ok(hits) => Response::ok(id, serde_json::json!({ "hits": hits })),
                    Err(err) => Response::err(id, err.to_string()),
                },
                Command::Sync => match mgr.sync_from_storage_service().await {
                    Ok(()) => Response::ok(id, serde_json::json!({ "synced": true })),
                    Err(err) => Response::err(id, format!("sync failed: {err}")),
                },
                Command::Unlink => match mgr.unlink_self().await {
                    Ok(()) => {
                        *manager_slot.borrow_mut() = None;
                        Response::ok(id, serde_json::json!({ "unlinked": true }))
                    }
                    Err(err) => Response::err(id, format!("unlink failed: {err}")),
                },
                Command::Status | Command::Link { .. } => unreachable!(),
            }
        }
    }
}

async fn upload_one_attachment<S: Store>(
    manager: &Manager<S, Registered>,
    path: &Path,
) -> Result<presage::proto::AttachmentPointer> {
    let data = tokio::fs::read(path)
        .await
        .with_context(|| format!("failed to read attachment {}", path.display()))?;
    let spec = AttachmentSpec {
        content_type: mime_guess::from_path(path)
            .first()
            .unwrap_or(APPLICATION_OCTET_STREAM)
            .to_string(),
        length: data.len(),
        file_name: path.file_name().map(|s| s.to_string_lossy().to_string()),
        preview: None,
        voice_note: None,
        borderless: None,
        width: None,
        height: None,
        caption: None,
        blur_hash: None,
    };
    let mut results = manager.upload_attachments(vec![(spec, data)]).await?;
    let first = results
        .pop()
        .ok_or_else(|| anyhow!("no attachment pointer returned"))??;
    Ok(first)
}
