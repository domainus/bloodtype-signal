//! The long-running helper: answers the plugin's requests and keeps read
//! state, receipts and disappearing messages up to date.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use futures::channel::oneshot;
use presage::libsignal_service::configuration::SignalServers;
use presage::libsignal_service::content::{ContentBody, DataMessage, GroupContextV2, Reaction};
use presage::libsignal_service::proto::receipt_message::Type as ReceiptType;
use presage::libsignal_service::proto::sync_message::Read;
use presage::libsignal_service::proto::{ReceiptMessage, SyncMessage};
use presage::libsignal_service::protocol::{Aci, ServiceId};
use presage::store::{ContentsStore, StateStore, Thread};
use presage::Manager;
use presage_store_sqlite::SqliteStore;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::task::{AbortHandle, JoinSet};
use tracing::warn;
use uuid::Uuid;

use crate::chats::{avatar_key, me, parse_thread_id, thread_id, threads, Chats, Missing};
use crate::fold;
use crate::media;
use crate::meta::{Expiry, MessageRef, Meta};
use crate::notify::{Notice, Notifier};
use crate::protocol::{Command, Event, Request, Response, StatusDto};
use crate::{now_millis, qr, receive, Emitter, Mgr};

const TICK: Duration = Duration::from_secs(15);
const AVATARS_EVERY_MS: u64 = 12 * 60 * 60 * 1000;
/// How long a message being sent may hold up shutdown.
const LAST_SENDS: Duration = Duration::from_secs(10);
const QR_WAIT: Duration = Duration::from_secs(12);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Connection {
    Online,
    Offline,
    /// The phone removed this device.
    Unlinked,
}

impl Connection {
    fn name(self) -> &'static str {
        match self {
            Self::Online => "online",
            Self::Offline => "offline",
            Self::Unlinked => "unlinked",
        }
    }
}

pub struct Paths {
    pub data: PathBuf,
    pub db: PathBuf,
}

impl Paths {
    /// Removes the linking codes of earlier attempts. Each one has its own
    /// name so that Blood Type never draws an old picture.
    pub fn clear_codes(&self) {
        let Ok(files) = std::fs::read_dir(&self.data) else {
            return;
        };
        for file in files.flatten() {
            let name = file.file_name().to_string_lossy().into_owned();
            if name.starts_with("link-qr") && name.ends_with(".png") {
                let _ = std::fs::remove_file(file.path());
            }
        }
    }

    pub fn new_code(&self) -> PathBuf {
        self.clear_codes();
        self.data.join(format!("link-qr-{}.png", now_millis()))
    }
}

pub struct Daemon {
    store: SqliteStore,
    paths: Paths,
    pub emitter: Rc<Emitter>,
    pub chats: Chats,
    pub meta: RefCell<Meta>,
    manager: RefCell<Option<Mgr>>,
    connection: Cell<Connection>,
    receiver: RefCell<Option<AbortHandle>>,
    linking: RefCell<Option<AbortHandle>>,
    /// Signal's session keys advance with every message, so sends take turns.
    sending: tokio::sync::Mutex<()>,
    downloading: RefCell<HashSet<PathBuf>>,
    avatars_at: Cell<u64>,
    notifier: Notifier,
}

impl Daemon {
    pub async fn open(store: SqliteStore, paths: Paths, emitter: Rc<Emitter>) -> Result<Rc<Self>> {
        let folder = |name: &str| -> Result<PathBuf> {
            let dir = paths.data.join(name);
            std::fs::create_dir_all(&dir)?;
            Ok(dir)
        };
        let chats = Chats::new(folder("attachments")?, folder("avatars")?);
        let meta = Meta::load(&paths.data.join("sidekick-state.json"));
        let manager = match store.is_registered().await {
            true => Some(Manager::load_registered(store.clone()).await?),
            false => None,
        };
        Ok(Rc::new(Self {
            store,
            paths,
            notifier: Notifier::new(emitter.clone()),
            emitter,
            chats,
            meta: RefCell::new(meta),
            manager: RefCell::new(manager),
            connection: Cell::new(Connection::Offline),
            receiver: RefCell::default(),
            linking: RefCell::default(),
            sending: tokio::sync::Mutex::new(()),
            downloading: RefCell::default(),
            avatars_at: Cell::new(0),
        }))
    }

    pub async fn run(self: Rc<Self>) -> Result<()> {
        let manager = self.manager.borrow().clone();
        self.emitter.event(Event::Ready {
            linked: manager.is_some(),
            aci: manager.as_ref().map(|m| me(m).to_string()),
            db_path: self.paths.db.display().to_string(),
        });
        if let Some(mgr) = manager {
            if let Err(err) = self.scan_once(&mgr).await {
                warn!(%err, "could not read earlier messages");
            }
            self.start_receiver(mgr);
        }
        tokio::task::spawn_local(self.clone().keep_up());

        let mut lines = BufReader::new(tokio::io::stdin()).lines();
        let mut requests = JoinSet::new();
        while let Some(line) = lines.next_line().await? {
            while requests.try_join_next().is_some() {}
            if line.trim().is_empty() {
                continue;
            }
            match serde_json::from_str::<Request>(&line) {
                Ok(request) => {
                    requests.spawn_local(self.clone().answer(request));
                }
                Err(err) => self.emitter.event(Event::Error {
                    message: format!("invalid request: {err}"),
                }),
            }
        }
        let finish = async { while requests.join_next().await.is_some() {} };
        let _ = tokio::time::timeout(LAST_SENDS, finish).await;
        Ok(())
    }

    fn start_receiver(self: &Rc<Self>, mgr: Mgr) {
        let task = tokio::task::spawn_local(receive::run(self.clone(), mgr));
        if let Some(old) = self.receiver.replace(Some(task.abort_handle())) {
            old.abort();
        }
    }

    pub fn set_connection(&self, connection: Connection) {
        if self.connection.replace(connection) != connection {
            let state = connection.name();
            self.emitter.event(Event::Connection { state });
        }
    }

    /// Every message that waited on the server has arrived.
    pub fn caught_up(self: &Rc<Self>, mgr: &Mgr) {
        self.chats.forget_all();
        self.emitter.event(Event::SyncComplete);
        self.tell_others(mgr);
        self.refresh_avatars(mgr);
    }

    /* ---------- requests ---------- */

    async fn answer(self: Rc<Self>, request: Request) {
        let id = request.id;
        let response = match self.perform(request.cmd).await {
            Ok(value) => Response::ok(id, value),
            Err(err) => Response::err(id, format!("{err:#}")),
        };
        self.emitter.response(response);
    }

    fn linked(&self) -> Result<Mgr> {
        self.manager
            .borrow()
            .clone()
            .ok_or_else(|| anyhow!("Signal is not linked yet"))
    }

    async fn perform(self: &Rc<Self>, command: Command) -> Result<Value> {
        match command {
            Command::Status => Ok(serde_json::to_value(self.status().await)?),
            Command::Link { device_name } => self.link(device_name).await,
            Command::Unlink => self.unlink().await,
            Command::ListThreads { limit } => {
                let (mut list, contacts, groups) =
                    self.chats.list(&self.linked()?, &self.meta).await?;
                let unread: usize = list.iter().map(|t| t.summary.unread).sum();
                list.truncate(limit);
                Ok(json!({
                    "threads": list, "contacts": contacts,
                    "groups": groups, "total_unread": unread,
                }))
            }
            Command::GetMessages { thread_id, limit } => {
                let mgr = self.linked()?;
                let thread = parse_thread_id(&thread_id)?;
                let (messages, missing) = self
                    .chats
                    .messages(&mgr, &self.meta, &thread, limit)
                    .await?;
                self.download(&mgr, &thread_id, missing);
                Ok(json!({
                    "thread_id": thread_id,
                    "thread_name": self.chats.title(&mgr, &thread).await,
                    "messages": messages,
                }))
            }
            Command::Send {
                thread_id,
                body,
                attachments,
            } => {
                let sent_at = self
                    .send(&parse_thread_id(&thread_id)?, body, &attachments)
                    .await?;
                Ok(json!({ "sent": true, "timestamp": sent_at }))
            }
            Command::React {
                thread_id,
                target_author,
                target_timestamp,
                emoji,
                remove,
            } => {
                let author = ServiceId::parse_from_service_id_string(&target_author)
                    .ok_or_else(|| anyhow!("invalid author"))?;
                let reaction = Reaction {
                    emoji: Some(emoji),
                    remove: Some(remove),
                    target_author_aci: Some(author.service_id_string()),
                    target_author_aci_binary: Some(author.raw_uuid().into_bytes().to_vec()),
                    target_sent_timestamp: Some(target_timestamp),
                };
                let dm = DataMessage {
                    reaction: Some(reaction),
                    ..Default::default()
                };
                let _turn = self.sending.lock().await;
                self.deliver(&mut self.linked()?, &parse_thread_id(&thread_id)?, dm)
                    .await?;
                Ok(json!({ "reacted": true }))
            }
            Command::MarkRead { thread_id, up_to } => {
                let mgr = self.linked()?;
                let read = self
                    .mark_read(&mgr, &parse_thread_id(&thread_id)?, up_to)
                    .await?;
                Ok(json!({ "read": read }))
            }
            Command::Notify {
                thread_id,
                title,
                body,
                image,
                silent,
            } => {
                let notice = Notice {
                    thread_id,
                    title,
                    body,
                    image,
                    silent,
                };
                self.notifier.show(notice).await?;
                Ok(json!({ "shown": true }))
            }
            Command::Search { query, limit } => {
                let hits = self.chats.search(&self.linked()?, &query, limit).await?;
                Ok(json!({ "hits": hits }))
            }
            Command::Sync => {
                let mgr = self.linked()?;
                mgr.sync_from_storage_service().await?;
                self.chats.forget_all();
                self.tell_others(&mgr);
                Ok(json!({ "synced": true }))
            }
        }
    }

    pub async fn status(&self) -> StatusDto {
        let mgr = self.manager.borrow().clone();
        let gone = self.connection.get() == Connection::Unlinked;
        let mut status = StatusDto {
            linked: mgr.is_some() && !gone,
            aci: None,
            phone: None,
            db_path: self.paths.db.display().to_string(),
            contacts: 0,
            groups: 0,
            total_unread: 0,
            connection: self.connection.get().name(),
        };
        if let Some(mgr) = mgr.filter(|_| !gone) {
            status.aci = Some(me(&mgr).to_string());
            status.phone = Some(mgr.registration_data().phone_number.to_string());
            if let Ok((list, contacts, groups)) = self.chats.list(&mgr, &self.meta).await {
                status.contacts = contacts;
                status.groups = groups;
                status.total_unread = list.iter().map(|t| t.summary.unread).sum();
            }
        }
        status
    }

    /* ---------- linking ---------- */

    async fn link(self: &Rc<Self>, device_name: String) -> Result<Value> {
        let gone = self.connection.get() == Connection::Unlinked;
        if self.manager.borrow().is_some() && !gone {
            bail!("This computer is already linked");
        }
        if let Some(earlier) = self.linking.take() {
            earlier.abort();
        }
        let (tx, rx) = oneshot::channel();
        let this = self.clone();
        let task = tokio::task::spawn_local(async move {
            let linked = Manager::link_secondary_device(
                this.store.clone(),
                SignalServers::Production,
                device_name,
                tx,
            )
            .await;
            this.paths.clear_codes();
            match linked {
                Ok(mgr) => {
                    let _ = mgr.sync_from_storage_service().await;
                    this.chats.forget_all();
                    this.manager.replace(Some(mgr.clone()));
                    this.connection.set(Connection::Offline);
                    this.emitter.event(Event::Linked {
                        aci: me(&mgr).to_string(),
                    });
                    this.start_receiver(mgr);
                }
                Err(err) => this.emitter.event(Event::LinkFailed {
                    message: err.to_string(),
                }),
            }
        });
        self.linking.replace(Some(task.abort_handle()));

        // Answer as soon as there is a code to scan. The scan itself is
        // reported by an event.
        let url = tokio::time::timeout(QR_WAIT, rx)
            .await
            .context("Signal did not answer in time")?
            .context("Signal closed the connection before sending a code")?
            .to_string();
        let path = self.paths.new_code();
        qr::write_qr_png(&url, &path)?;
        Ok(json!({ "url": url, "png_path": path.display().to_string() }))
    }

    async fn unlink(&self) -> Result<Value> {
        let mgr = self.linked()?;
        if self.connection.get() != Connection::Unlinked {
            mgr.unlink_self().await?;
        }
        if let Some(receiver) = self.receiver.take() {
            receiver.abort();
        }
        self.manager.replace(None);
        self.connection.set(Connection::Offline);
        self.chats.forget_all();
        self.store.clone().clear_registration().await?;
        Ok(json!({ "unlinked": true }))
    }

    /* ---------- sending ---------- */

    async fn deliver(
        &self,
        mgr: &mut Mgr,
        thread: &Thread,
        mut dm: DataMessage,
    ) -> Result<presage::libsignal_service::content::Content> {
        let sent_at = now_millis();
        dm.timestamp = Some(sent_at);
        Ok(match thread {
            Thread::Contact(id) => {
                mgr.send_message(*id, ContentBody::DataMessage(dm), sent_at)
                    .await?
            }
            Thread::Group(key) => {
                let group = mgr.store().group(*key).await.ok().flatten();
                dm.group_v2 = Some(GroupContextV2 {
                    master_key: Some(key.to_vec()),
                    revision: Some(group.map_or(0, |g| g.revision)),
                    ..Default::default()
                });
                mgr.send_message_to_group(key, ContentBody::DataMessage(dm), sent_at)
                    .await?
            }
        })
    }

    async fn send(self: &Rc<Self>, thread: &Thread, body: String, files: &[String]) -> Result<u64> {
        let mut mgr = self.linked()?;
        if body.trim().is_empty() && files.is_empty() {
            bail!("There is nothing to send");
        }
        let _turn = self.sending.lock().await;
        let dm = DataMessage {
            body: Some(body).filter(|b| !b.trim().is_empty()),
            attachments: media::upload(&mgr, files).await?,
            ..Default::default()
        };
        let sent = self.deliver(&mut mgr, thread, dm).await?;
        let sent_at = fold::row_time(&sent);
        if let Some((dm, _)) = fold::data_message(&sent) {
            for (i, (ptr, file)) in dm.attachments.iter().zip(files).enumerate() {
                let path = media::local_path(&self.chats.attachments, sent_at, i, ptr);
                let _ = tokio::fs::copy(file.trim(), path).await;
            }
            self.start_timer(&thread_id(thread), sent_at, dm.expire_timer());
        }
        self.meta.borrow().save();
        self.chats.forget(&thread_id(thread));
        // Answering a chat means having read it.
        if let Err(err) = self.mark_read(&mgr, thread, None).await {
            warn!(%err, "could not mark the chat read");
        }
        Ok(sent_at)
    }

    /* ---------- reading ---------- */

    async fn mark_read(
        self: &Rc<Self>,
        mgr: &Mgr,
        thread: &Thread,
        up_to: Option<u64>,
    ) -> Result<usize> {
        let id = thread_id(thread);
        let before = self.meta.borrow().read_until(&id);
        let mut unread = self.chats.received_since(mgr, thread, before).await?;
        unread.retain(|m| up_to.is_none_or(|limit| m.sent_at <= limit));

        let count = {
            let mut meta = self.meta.borrow_mut();
            let mut read = meta.late.remove(&id).unwrap_or_default();
            read.extend(unread.iter().map(|m| MessageRef {
                author: m.sender.raw_uuid(),
                sent_at: m.sent_at,
            }));
            if read.is_empty() {
                return Ok(0);
            }
            if let Some(newest) = unread.last() {
                meta.advance(&id, newest.sent_at);
            }
            meta.unsynced_reads.extend(&read);
            if mgr.settings().read_receipts {
                meta.unsent_receipts.extend(&read);
            }
            read.len()
        };
        self.start_timers(mgr, thread, before).await;
        self.meta.borrow().save();
        self.announce_read(mgr, thread).await;
        self.tell_others(mgr);
        Ok(count)
    }

    /// Reports a chat's new unread count and clears its notification.
    pub async fn announce_read(&self, mgr: &Mgr, thread: &Thread) {
        let thread_id = thread_id(thread);
        self.chats.forget(&thread_id);
        let unread = self.chats.summary(mgr, &self.meta, thread).await.unread;
        if unread == 0 {
            self.notifier.withdraw(&thread_id).await;
        }
        self.emitter.event(Event::Read { thread_id, unread });
    }

    /// Tells our other devices what was read here, and authors that their
    /// messages were read. Whatever fails stays queued for the next attempt.
    fn tell_others(self: &Rc<Self>, mgr: &Mgr) {
        let (this, mut mgr) = (self.clone(), mgr.clone());
        tokio::task::spawn_local(async move {
            let _turn = this.sending.lock().await;
            let result = this.send_reads(&mut mgr).await;
            this.meta.borrow().save();
            if let Err(err) = result {
                warn!(%err, "reads will be sent later");
            }
        });
    }

    async fn send_reads(&self, mgr: &mut Mgr) -> Result<()> {
        let reads: Vec<_> = self.meta.borrow().unsynced_reads.iter().copied().collect();
        if !reads.is_empty() {
            let sync = SyncMessage {
                read: reads.iter().map(read_entry).collect(),
                ..Default::default()
            };
            let myself = ServiceId::Aci(Aci::from(me(mgr)));
            mgr.send_message(myself, ContentBody::SynchronizeMessage(sync), now_millis())
                .await?;
            self.meta
                .borrow_mut()
                .unsynced_reads
                .retain(|r| !reads.contains(r));
        }

        let mut by_author: BTreeMap<Uuid, Vec<u64>> = BTreeMap::new();
        for read in &self.meta.borrow().unsent_receipts {
            by_author.entry(read.author).or_default().push(read.sent_at);
        }
        let mut failed = Ok(());
        for (author, timestamp) in by_author {
            let receipt = ReceiptMessage {
                r#type: Some(ReceiptType::Read as i32),
                timestamp: timestamp.clone(),
            };
            let to = ServiceId::Aci(Aci::from(author));
            let body = ContentBody::ReceiptMessage(receipt);
            match mgr.send_message(to, body, now_millis()).await {
                Ok(_) => self
                    .meta
                    .borrow_mut()
                    .unsent_receipts
                    .retain(|r| r.author != author || !timestamp.contains(&r.sent_at)),
                // One author who cannot be reached must not block the others.
                Err(err) => failed = Err(err.into()),
            }
        }
        failed
    }

    /* ---------- disappearing messages ---------- */

    fn start_timer(&self, thread_id: &str, row: u64, seconds: u32) {
        if seconds > 0 {
            let at = now_millis() + u64::from(seconds) * 1000;
            let thread_id = thread_id.to_string();
            self.meta.borrow_mut().expire(Expiry { thread_id, row, at });
        }
    }

    /// Starts the timers of messages that have just been read.
    pub async fn start_timers(&self, mgr: &Mgr, thread: &Thread, before: u64) {
        let id = thread_id(thread);
        let until = self.meta.borrow().read_until(&id);
        let read = self.chats.received_since(mgr, thread, before).await;
        for message in read
            .unwrap_or_default()
            .iter()
            .filter(|m| m.sent_at <= until)
        {
            self.start_timer(&id, message.sent_at, message.data.expire_timer());
        }
    }

    async fn delete_expired(&self, mgr: &Mgr) -> Result<()> {
        let due = self.meta.borrow_mut().take_expired(now_millis());
        if due.is_empty() {
            return Ok(());
        }
        for expiry in due {
            let thread = parse_thread_id(&expiry.thread_id)?;
            let events = mgr
                .store()
                .messages(&thread, expiry.row..)
                .await?
                .flatten()
                .collect();
            let messages = fold::fold(events, me(mgr));
            let Some(message) = messages.iter().find(|m| m.sent_at == expiry.row) else {
                continue;
            };
            for (i, ptr) in message.data.attachments.iter().enumerate() {
                let path = media::local_path(&self.chats.attachments, message.sent_at, i, ptr);
                let _ = tokio::fs::remove_file(path).await;
            }
            for row in &message.rows {
                mgr.store().clone().delete_message(&thread, *row).await?;
            }
            self.chats.forget(&expiry.thread_id);
            self.emitter.event(Event::Changed {
                thread_id: expiry.thread_id,
            });
        }
        self.meta.borrow().save();
        Ok(())
    }

    /// Reads messages stored by releases that did not track receipts or
    /// disappearing messages.
    async fn scan_once(&self, mgr: &Mgr) -> Result<()> {
        if self.meta.borrow().scanned {
            return Ok(());
        }
        for thread in threads(mgr).await? {
            let id = thread_id(&thread);
            let events: Vec<_> = mgr.store().messages(&thread, ..).await?.flatten().collect();
            let mut meta = self.meta.borrow_mut();
            for event in &events {
                let from = event.metadata.sender.raw_uuid();
                if let ContentBody::ReceiptMessage(receipt) = &event.body {
                    let read = receipt.r#type() != ReceiptType::Delivery;
                    for &sent_at in receipt.timestamp.iter().filter(|_| from != me(mgr)) {
                        meta.record_receipt(from, sent_at, read);
                    }
                }
            }
            for message in fold::fold(events, me(mgr)) {
                let timer = u64::from(message.data.expire_timer()) * 1000;
                let read = message.from_me || message.sent_at <= meta.read_until(&id);
                if timer > 0 && read {
                    let (row, at) = (message.sent_at, message.sent_at + timer);
                    meta.expire(Expiry {
                        thread_id: id.clone(),
                        row,
                        at,
                    });
                }
            }
        }
        let mut meta = self.meta.borrow_mut();
        meta.scanned = true;
        meta.prune(now_millis());
        meta.save();
        Ok(())
    }

    /* ---------- background ---------- */

    async fn keep_up(self: Rc<Self>) {
        let mut ticks = tokio::time::interval(TICK);
        for tick in 0u64.. {
            ticks.tick().await;
            let Some(mgr) = self.manager.borrow().clone() else {
                continue;
            };
            if let Err(err) = self.delete_expired(&mgr).await {
                warn!(%err, "could not remove expired messages");
            }
            if self.connection.get() != Connection::Online || tick % 4 != 0 {
                continue;
            }
            self.meta.borrow_mut().prune(now_millis());
            let waiting = {
                let meta = self.meta.borrow();
                !meta.unsynced_reads.is_empty() || !meta.unsent_receipts.is_empty()
            };
            if waiting {
                self.tell_others(&mgr);
            }
            self.refresh_avatars(&mgr);
        }
    }

    /// Fetches files a chat needs, then has the chat drawn again.
    fn download(self: &Rc<Self>, mgr: &Mgr, thread_id: &str, missing: Vec<Missing>) {
        let mut wanted = missing;
        wanted.retain(|file| self.downloading.borrow_mut().insert(file.path.clone()));
        if wanted.is_empty() {
            return;
        }
        let (this, mgr, thread_id) = (self.clone(), mgr.clone(), thread_id.to_string());
        tokio::task::spawn_local(async move {
            let fetch = |file: Missing| {
                let mgr = &mgr;
                async move { media::download(mgr, &file.pointer, &file.path).await }
            };
            let results = futures::future::join_all(wanted.into_iter().map(fetch)).await;
            // A file that failed stays in `downloading`, so a chat that is
            // drawn often does not ask for it again and again.
            if results.iter().any(Result::is_ok) {
                this.emitter.event(Event::Changed { thread_id });
            }
        });
    }

    fn refresh_avatars(self: &Rc<Self>, mgr: &Mgr) {
        let now = now_millis();
        if now < self.avatars_at.get() + AVATARS_EVERY_MS {
            return;
        }
        self.avatars_at.set(now);
        let (this, mut mgr) = (self.clone(), mgr.clone());
        tokio::task::spawn_local(async move {
            let mut changed = false;
            for thread in threads(&mgr).await.unwrap_or_default() {
                match fetch_avatar(&mut mgr, &this.chats.avatars, &thread).await {
                    Ok(new) => changed |= new,
                    Err(err) => warn!(%err, "could not refresh an avatar"),
                }
            }
            this.chats.forget_all();
            if changed {
                this.emitter.event(Event::SyncComplete);
            }
        });
    }
}

async fn fetch_avatar(mgr: &mut Mgr, dir: &Path, thread: &Thread) -> Result<bool> {
    let picture = match thread {
        Thread::Contact(id) => {
            let Some(key) = mgr.store().profile_key(id).await? else {
                return Ok(false);
            };
            mgr.retrieve_profile_avatar_by_uuid(id.raw_uuid(), key)
                .await?
        }
        Thread::Group(key) => {
            let group = mgr.store().group(*key).await?;
            let context = GroupContextV2 {
                master_key: Some(key.to_vec()),
                revision: Some(group.map_or(0, |g| g.revision)),
                ..Default::default()
            };
            mgr.retrieve_group_avatar(context).await?
        }
    };
    media::save_avatar(dir, &avatar_key(thread), picture.as_deref()).await
}

fn read_entry(read: &MessageRef) -> Read {
    Read {
        sender_aci: Some(read.author.to_string()),
        sender_aci_binary: Some(read.author.into_bytes().to_vec()),
        timestamp: Some(read.sent_at),
    }
}
