//! The stream of events from Signal: new messages, edits, receipts, and reads
//! made on our other devices.

use std::collections::BTreeSet;
use std::rc::Rc;
use std::time::Duration;

use futures::{pin_mut, StreamExt};
use presage::libsignal_service::content::{Content, ContentBody, DataMessage};
use presage::libsignal_service::prelude::ServiceError;
use presage::libsignal_service::proto::receipt_message::Type as ReceiptType;
use presage::libsignal_service::proto::sync_message::{Content as SyncContent, Read};
use presage::libsignal_service::proto::{ReceiptMessage, SyncMessage};
use presage::libsignal_service::protocol::{Aci, ServiceId};
use presage::model::messages::Received;
use presage::store::{ContentExt, ContentsStore, Thread};
use tracing::warn;
use uuid::Uuid;

use crate::chats::{me, profile_key, thread_id};
use crate::daemon::{Connection, Daemon};
use crate::fold;
use crate::meta::{Expiry, MessageRef};
use crate::protocol::Event;
use crate::{now_millis, Mgr};

const LONGEST_WAIT: u64 = 30;

/// Keeps a connection open until the phone removes this device.
pub async fn run(daemon: Rc<Daemon>, mut mgr: Mgr) {
    let mut wait = 1;
    loop {
        match mgr.receive_messages().await {
            Ok(stream) => {
                daemon.set_connection(Connection::Online);
                let mut backlog = true;
                pin_mut!(stream);
                while let Some(item) = stream.next().await {
                    match item {
                        Received::QueueEmpty => {
                            wait = 1;
                            backlog = false;
                            daemon.caught_up(&mgr);
                        }
                        Received::Content(content) => {
                            incoming(&daemon, &mgr, &content, backlog).await;
                        }
                        Received::DecryptionError(from) => {
                            warn!("could not decrypt a message from {from:?}");
                        }
                    }
                }
            }
            Err(presage::Error::ServiceError(err)) if is_refused(&err) => {
                daemon.set_connection(Connection::Unlinked);
                return;
            }
            Err(err) => warn!(%err, "could not connect"),
        }
        daemon.set_connection(Connection::Offline);
        tokio::time::sleep(Duration::from_secs(wait)).await;
        wait = (wait * 2).min(LONGEST_WAIT);
    }
}

fn is_refused(err: &ServiceError) -> bool {
    match err {
        ServiceError::Unauthorized => true,
        ServiceError::UnhandledResponseCode { status, .. } => {
            matches!(status.as_u16(), 401 | 403)
        }
        ServiceError::WsError(err) => err.to_string().contains("403"),
        _ => false,
    }
}

async fn incoming(daemon: &Rc<Daemon>, mgr: &Mgr, content: &Content, backlog: bool) {
    match &content.body {
        ContentBody::ReceiptMessage(receipt) => {
            receipts(daemon, mgr, &content.metadata.sender, receipt).await;
        }
        ContentBody::SynchronizeMessage(sync) if !sync.read.is_empty() => {
            read_elsewhere(daemon, mgr, &sync.read).await;
        }
        ContentBody::SynchronizeMessage(SyncMessage {
            content: Some(SyncContent::DeleteForMe(_)),
            ..
        }) => {
            daemon.chats.forget_all();
            daemon.emitter.event(Event::SyncComplete);
        }
        _ => {
            let Some((dm, synced)) = fold::data_message(content) else {
                return;
            };
            let Ok(thread) = Thread::try_from(content) else {
                return;
            };
            message(daemon, mgr, content, dm, synced, &thread, backlog).await;
        }
    }
}

async fn receipts(daemon: &Daemon, mgr: &Mgr, from: &ServiceId, receipt: &ReceiptMessage) {
    let mine = me(mgr);
    if from.raw_uuid() == mine {
        return;
    }
    let read = receipt.r#type() != ReceiptType::Delivery;
    let mut changed = BTreeSet::new();
    for &sent_at in &receipt.timestamp {
        daemon
            .meta
            .borrow_mut()
            .record_receipt(from.raw_uuid(), sent_at, read);
        let me = ServiceId::Aci(Aci::from(mine));
        let thread = mgr
            .store()
            .thread_for_sender_and_timestamp(&me, sent_at)
            .await;
        if let Ok(Some(thread)) = thread {
            changed.insert(thread_id(&thread));
        }
    }
    daemon.meta.borrow().save();
    for thread_id in changed {
        daemon.emitter.event(Event::Changed { thread_id });
    }
}

async fn read_elsewhere(daemon: &Rc<Daemon>, mgr: &Mgr, reads: &[Read]) {
    let mut changed: Vec<(Thread, u64)> = Vec::new();
    for read in reads {
        let (Some(author), Some(sent_at)) = (read.parse_sender_aci(), read.timestamp) else {
            continue;
        };
        let message = MessageRef {
            author: Uuid::from(author),
            sent_at,
        };
        let sender = ServiceId::Aci(author);
        let found = mgr
            .store()
            .thread_for_sender_and_timestamp(&sender, sent_at)
            .await;
        let mut meta = daemon.meta.borrow_mut();
        let Ok(Some(thread)) = found else {
            meta.early_reads.insert(message);
            continue;
        };
        let id = thread_id(&thread);
        let before = meta.read_until(&id);
        if meta.read_elsewhere(&id, message) && !changed.iter().any(|(t, _)| *t == thread) {
            changed.push((thread, before));
        }
    }
    for (thread, before) in changed {
        daemon.start_timers(mgr, &thread, before).await;
        daemon.announce_read(mgr, &thread).await;
    }
    daemon.meta.borrow().save();
}

#[allow(clippy::too_many_arguments)]
async fn message(
    daemon: &Rc<Daemon>,
    mgr: &Mgr,
    content: &Content,
    dm: &DataMessage,
    synced: bool,
    thread: &Thread,
    backlog: bool,
) {
    let sender = content.metadata.sender;
    let from_me = synced || sender.raw_uuid() == me(mgr);
    let id = thread_id(thread);

    if dm.delete.is_some() || fold::is_edit(content) {
        daemon.chats.forget(&id);
        daemon.emitter.event(Event::Changed { thread_id: id });
        return;
    }
    let sender_name = match from_me {
        true => "You".into(),
        false => daemon.chats.name(mgr, &sender, profile_key(dm)).await,
    };
    let is_group = matches!(thread, Thread::Group(_));
    if let Some(reaction) = &dm.reaction {
        daemon.emitter.event(Event::Changed {
            thread_id: id.clone(),
        });
        if from_me || reaction.remove() {
            return;
        }
        let to_me = reaction.parse_target_author_aci().map(Uuid::from) == Some(me(mgr));
        daemon.emitter.event(Event::Reaction {
            thread_name: daemon.chats.title(mgr, thread).await,
            thread_id: id,
            is_group,
            sender_name,
            emoji: reaction.emoji().to_string(),
            to_me,
            backlog,
            avatar: daemon.chats.avatar(thread),
        });
        return;
    }
    let Some(body) = daemon.chats.preview(mgr, dm).await else {
        return;
    };

    let sent_at = content.timestamp();
    let read = from_me || {
        let message = MessageRef {
            author: sender.raw_uuid(),
            sent_at,
        };
        daemon.meta.borrow_mut().arrived(&id, message)
    };
    let timer = u64::from(dm.expire_timer()) * 1000;
    if read && timer > 0 {
        let at = now_millis() + timer;
        daemon.meta.borrow_mut().expire(Expiry {
            thread_id: id.clone(),
            row: sent_at,
            at,
        });
    }
    daemon.meta.borrow().save();
    daemon.chats.forget(&id);
    daemon.emitter.event(Event::Message {
        thread_name: daemon.chats.title(mgr, thread).await,
        thread_id: id,
        is_group,
        sender_name,
        from_me,
        timestamp: sent_at,
        body,
        avatar: daemon.chats.avatar(thread),
        read,
        backlog,
    });
}
