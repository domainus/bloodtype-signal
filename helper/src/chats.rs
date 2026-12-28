//! Reads chats out of the message store.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;

use anyhow::{anyhow, Context, Result};
use presage::libsignal_service::content::{Content, DataMessage};
use presage::libsignal_service::prelude::ProfileKey;
use presage::libsignal_service::proto::AttachmentPointer;
use presage::libsignal_service::protocol::{Aci, ServiceId};
use presage::libsignal_service::zkgroup::GroupMasterKeyBytes;
use presage::store::{ContentsStore, MessagesQueryParams, Thread};
use uuid::Uuid;

use crate::fold::{self, Message};
use crate::media;
use crate::meta::Meta;
use crate::protocol::{MessageDto, QuoteDto, SearchHitDto, Summary, ThreadDto};
use crate::Mgr;

const UNKNOWN: &str = "Unknown";

pub fn thread_id(thread: &Thread) -> String {
    match thread {
        Thread::Contact(id) => format!("contact:{}", id.service_id_string()),
        Thread::Group(key) => format!("group:{}", hex::encode(key)),
    }
}

pub fn parse_thread_id(id: &str) -> Result<Thread> {
    if let Some(rest) = id.strip_prefix("contact:") {
        return ServiceId::parse_from_service_id_string(rest)
            .map(Thread::Contact)
            .ok_or_else(|| anyhow!("invalid contact id"));
    }
    let hex_key = id
        .strip_prefix("group:")
        .ok_or_else(|| anyhow!("expected contact:<id> or group:<key>"))?;
    let key: GroupMasterKeyBytes = hex::decode(hex_key)
        .context("invalid group key")?
        .try_into()
        .map_err(|_| anyhow!("a group key is 32 bytes"))?;
    Ok(Thread::Group(key))
}

/// The file name an avatar is saved under.
pub fn avatar_key(thread: &Thread) -> String {
    match thread {
        Thread::Contact(id) => id.raw_uuid().to_string(),
        // The key opens the group, so only part of it goes in a file name.
        Thread::Group(key) => format!("group-{}", hex::encode(&key[..8])),
    }
}

/// A file a message has that is not on disk yet.
pub struct Missing {
    pub pointer: AttachmentPointer,
    pub path: PathBuf,
}

pub struct Chats {
    pub attachments: PathBuf,
    pub avatars: PathBuf,
    names: RefCell<HashMap<Uuid, String>>,
    summaries: RefCell<HashMap<String, Summary>>,
}

impl Chats {
    pub fn new(attachments: PathBuf, avatars: PathBuf) -> Self {
        Self {
            attachments,
            avatars,
            names: RefCell::default(),
            summaries: RefCell::default(),
        }
    }

    pub fn forget(&self, thread_id: &str) {
        self.summaries.borrow_mut().remove(thread_id);
    }

    pub fn forget_all(&self) {
        self.summaries.borrow_mut().clear();
        self.names.borrow_mut().clear();
    }

    /// A person's name: from the address book, then their Signal profile, then
    /// their number.
    pub async fn name(&self, mgr: &Mgr, id: &ServiceId, key: Option<ProfileKey>) -> String {
        let uuid = id.raw_uuid();
        let cached = self.names.borrow().get(&uuid).cloned();
        // A profile key is another chance to learn a name that was missing.
        if let Some(name) = cached.filter(|n| n != UNKNOWN || key.is_none()) {
            return name;
        }
        let contact = mgr.store().contact_by_id(id).await.ok().flatten();
        let saved = contact.as_ref().map(|c| c.name.trim().to_string());
        let mut name = saved.filter(|n| !n.is_empty());
        if name.is_none() {
            name = self.profile_name(mgr, id, key).await;
        }
        let number = || contact.and_then(|c| c.phone_number).map(|p| p.to_string());
        let name = name.or_else(number).unwrap_or_else(|| UNKNOWN.into());
        self.names.borrow_mut().insert(uuid, name.clone());
        name
    }

    async fn profile_name(
        &self,
        mgr: &Mgr,
        id: &ServiceId,
        key: Option<ProfileKey>,
    ) -> Option<String> {
        let key = match mgr.store().profile_key(id).await.ok().flatten() {
            Some(key) => key,
            None => key?,
        };
        let uuid = id.raw_uuid();
        let profile = match mgr.store().profile(uuid, key).await.ok().flatten() {
            Some(profile) => profile,
            None => mgr.clone().retrieve_profile_by_uuid(uuid, key).await.ok()?,
        };
        let name = profile.name?.to_string();
        Some(name.trim().to_string()).filter(|n| !n.is_empty())
    }

    pub async fn title(&self, mgr: &Mgr, thread: &Thread) -> String {
        match thread {
            Thread::Contact(id) if id.raw_uuid() == me(mgr) => "Note to Self".into(),
            Thread::Contact(id) => self.name(mgr, id, None).await,
            Thread::Group(key) => {
                let group = mgr.store().group(*key).await.ok().flatten();
                group
                    .map(|g| g.title.trim().to_string())
                    .filter(|t| !t.is_empty())
                    .unwrap_or_else(|| "Unnamed Group".into())
            }
        }
    }

    pub fn avatar(&self, thread: &Thread) -> Option<String> {
        media::avatar(&self.avatars, &avatar_key(thread))
    }

    /// What a message says, with names in place of mentions.
    async fn words(&self, mgr: &Mgr, dm: &DataMessage) -> String {
        let body = dm.body.clone().unwrap_or_default();
        self.with_mentions(mgr, &body, &dm.body_ranges).await
    }

    async fn with_mentions(
        &self,
        mgr: &Mgr,
        text: &str,
        ranges: &[presage::libsignal_service::proto::BodyRange],
    ) -> String {
        let mut names = Vec::new();
        for (start, length, aci) in fold::mentions(ranges) {
            let name = self.name(mgr, &ServiceId::Aci(aci), None).await;
            names.push((start, length, name));
        }
        fold::with_names(text, &names)
    }

    pub async fn preview(&self, mgr: &Mgr, dm: &DataMessage) -> Option<String> {
        let plain = fold::preview(dm)?;
        if dm.body_ranges.is_empty() || dm.is_view_once() {
            return Some(plain);
        }
        let words = self.words(mgr, dm).await;
        Some(if words.trim().is_empty() {
            plain
        } else {
            words
        })
    }

    /// The newest `limit` messages of a chat, oldest first.
    ///
    /// Everything that changes a message is stored after it, so reading back
    /// from the newest event never misses an edit or a reaction.
    async fn newest(&self, mgr: &Mgr, thread: &Thread, limit: usize) -> Result<Vec<Message>> {
        let mut window = (limit * 3 + 20) as u64;
        loop {
            let params = MessagesQueryParams::default().limit(window);
            let rows: Vec<_> = mgr.store().messages(thread, params).await?.collect();
            let whole = (rows.len() as u64) < window;
            let events = rows.into_iter().flatten().collect();
            let mut messages = fold::fold(events, me(mgr));
            if whole || messages.len() >= limit {
                let extra = messages.len().saturating_sub(limit);
                messages.drain(..extra);
                return Ok(messages);
            }
            window *= 4;
        }
    }

    /// Messages from other people that are newer than `after`.
    pub async fn received_since(
        &self,
        mgr: &Mgr,
        thread: &Thread,
        after: u64,
    ) -> Result<Vec<Message>> {
        let events: Vec<Content> = mgr
            .store()
            .messages(thread, after + 1..)
            .await?
            .flatten()
            .collect();
        let mut messages = fold::fold(events, me(mgr));
        messages.retain(|m| !m.from_me && m.sent_at > after);
        Ok(messages)
    }

    pub async fn summary(&self, mgr: &Mgr, meta: &RefCell<Meta>, thread: &Thread) -> Summary {
        let id = thread_id(thread);
        if let Some(summary) = self.summaries.borrow().get(&id) {
            return summary.clone();
        }
        let (after, late) = {
            let meta = meta.borrow();
            (
                meta.read_until(&id),
                meta.late.get(&id).map_or(0, |l| l.len()),
            )
        };
        let newer = self.received_since(mgr, thread, after).await;
        let unread = late + newer.map_or(0, |m| m.len());
        let last = self.newest(mgr, thread, 1).await.unwrap_or_default().pop();
        let mut summary = Summary {
            unread,
            ..Default::default()
        };
        if let Some(last) = last {
            summary.last_message = self.preview(mgr, &last.data).await.unwrap_or_default();
            summary.last_from_me = last.from_me;
            summary.last_timestamp = last.sent_at;
            if matches!(thread, Thread::Group(_)) && !last.from_me {
                let name = self.name(mgr, &last.sender, None).await;
                summary.last_sender = first_name(&name);
            }
        }
        self.summaries.borrow_mut().insert(id, summary.clone());
        summary
    }

    /// Every chat with how many contacts and groups there are, newest first.
    pub async fn list(
        &self,
        mgr: &Mgr,
        meta: &RefCell<Meta>,
    ) -> Result<(Vec<ThreadDto>, usize, usize)> {
        let mut out = Vec::new();
        for contact in mgr.store().contacts().await?.flatten() {
            let thread = Thread::Contact(ServiceId::Aci(Aci::from(contact.uuid)));
            let summary = self.summary(mgr, meta, &thread).await;
            let name = self.title(mgr, &thread).await;
            if name == UNKNOWN && summary.last_timestamp == 0 {
                continue;
            }
            out.push(ThreadDto {
                id: thread_id(&thread),
                name,
                is_group: false,
                phone: contact.phone_number.map(|p| p.to_string()),
                member_count: None,
                avatar: self.avatar(&thread),
                summary,
            });
        }
        let contacts = out.len();
        for (key, group) in mgr.store().groups().await?.flatten() {
            let thread = Thread::Group(key);
            out.push(ThreadDto {
                id: thread_id(&thread),
                name: self.title(mgr, &thread).await,
                is_group: true,
                phone: None,
                member_count: Some(group.members.len()),
                avatar: self.avatar(&thread),
                summary: self.summary(mgr, meta, &thread).await,
            });
        }
        let groups = out.len() - contacts;
        out.sort_by_cached_key(|t| {
            (
                std::cmp::Reverse(t.summary.last_timestamp),
                t.name.to_lowercase(),
            )
        });
        Ok((out, contacts, groups))
    }

    pub async fn messages(
        &self,
        mgr: &Mgr,
        meta: &RefCell<Meta>,
        thread: &Thread,
        limit: usize,
    ) -> Result<(Vec<MessageDto>, Vec<Missing>)> {
        let mut out = Vec::new();
        let mut missing = Vec::new();
        for message in self.newest(mgr, thread, limit).await? {
            let dm = &message.data;
            let hidden = dm.is_view_once();
            let mut attachments = Vec::new();
            for (i, ptr) in dm.attachments.iter().enumerate().filter(|_| !hidden) {
                let path = media::local_path(&self.attachments, message.sent_at, i, ptr);
                let file = media::describe(&path, ptr);
                if file.path.is_none() && media::worth_downloading(ptr) {
                    missing.push(Missing {
                        pointer: ptr.clone(),
                        path,
                    });
                }
                attachments.push(file);
            }
            let preview = self.preview(mgr, dm).await.unwrap_or_default();
            let words = self.words(mgr, dm).await;
            let sender_name = match message.from_me {
                true => "You".into(),
                false => self.name(mgr, &message.sender, profile_key(dm)).await,
            };
            let status = message
                .from_me
                .then(|| meta.borrow().status_of(message.sent_at));
            out.push(MessageDto {
                timestamp: message.sent_at,
                sender_id: message.sender.service_id_string(),
                sender_name,
                from_me: message.from_me,
                // A sticker or a contact card has no words and no file.
                body: match words.trim().is_empty() && attachments.is_empty() {
                    true => preview.clone(),
                    false => words,
                },
                preview,
                edited: message.edited,
                status,
                quote: self.quote(mgr, dm).await,
                attachments,
                reactions: message.reactions,
            });
        }
        Ok((out, missing))
    }

    async fn quote(&self, mgr: &Mgr, dm: &DataMessage) -> Option<QuoteDto> {
        let quote = dm.quote.as_ref()?;
        let sender_name = match quote.parse_author_aci() {
            Some(aci) if Uuid::from(aci) == me(mgr) => "You".into(),
            Some(aci) => self.name(mgr, &ServiceId::Aci(aci), None).await,
            None => UNKNOWN.into(),
        };
        let text = quote.text.clone().unwrap_or_default();
        let text = match text.trim().is_empty() {
            true => "Attachment".into(),
            false => self.with_mentions(mgr, &text, &quote.body_ranges).await,
        };
        Some(QuoteDto { sender_name, text })
    }

    pub async fn search(&self, mgr: &Mgr, query: &str, limit: usize) -> Result<Vec<SearchHitDto>> {
        let wanted = query.trim().to_lowercase();
        let mut hits = Vec::new();
        if wanted.is_empty() {
            return Ok(hits);
        }
        for thread in threads(mgr).await? {
            let events = mgr.store().messages(&thread, ..).await?.flatten().collect();
            let found = fold::fold(events, me(mgr))
                .into_iter()
                .filter(|m| m.data.body().to_lowercase().contains(&wanted));
            let thread_name = self.title(mgr, &thread).await;
            for message in found {
                hits.push(SearchHitDto {
                    thread_id: thread_id(&thread),
                    thread_name: thread_name.clone(),
                    sender_name: match message.from_me {
                        true => "You".into(),
                        false => self.name(mgr, &message.sender, None).await,
                    },
                    timestamp: message.sent_at,
                    body: self.words(mgr, &message.data).await,
                });
            }
        }
        hits.sort_by_key(|hit| std::cmp::Reverse(hit.timestamp));
        hits.truncate(limit);
        Ok(hits)
    }
}

pub fn me(mgr: &Mgr) -> Uuid {
    mgr.registration_data().service_ids.aci
}

pub async fn threads(mgr: &Mgr) -> Result<Vec<Thread>> {
    let contacts = mgr.store().contacts().await?.flatten();
    let groups = mgr.store().groups().await?.flatten();
    Ok(contacts
        .map(|c| Thread::Contact(ServiceId::Aci(Aci::from(c.uuid))))
        .chain(groups.map(|(key, _)| Thread::Group(key)))
        .collect())
}

pub fn profile_key(dm: &DataMessage) -> Option<ProfileKey> {
    let bytes: [u8; 32] = dm.profile_key.clone()?.try_into().ok()?;
    Some(ProfileKey::create(bytes))
}

pub fn first_name(name: &str) -> String {
    name.split_whitespace().next().unwrap_or(name).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thread_ids_round_trip() {
        let uuid = "3b0a1d3c-6c1f-4f43-9d2e-0a1b2c3d4e5f";
        let contact = format!("contact:{uuid}");
        let group = format!("group:{}", "ab".repeat(32));
        for id in [&contact, &group] {
            assert_eq!(&thread_id(&parse_thread_id(id).unwrap()), id);
        }
        assert!(parse_thread_id("group:abcd").is_err());
        assert!(parse_thread_id(uuid).is_err());
    }
}
