use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use anyhow::{anyhow, Context, Result};
use presage::libsignal_service::content::{Content, ContentBody, DataMessage};
use presage::libsignal_service::proto::data_message::Quote;
use presage::libsignal_service::proto::sync_message::{Content as SyncContent, Sent};
use presage::libsignal_service::proto::{AttachmentPointer, EditMessage, SyncMessage};
use presage::libsignal_service::protocol::{Aci, ServiceId};
use presage::libsignal_service::zkgroup::GroupMasterKeyBytes;
use presage::manager::Registered;
use presage::store::{ContentExt, Store, Thread};
use presage::Manager;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::protocol::{AttachmentDto, MessageDto, ReactionDto, SearchHitDto, ThreadDto};

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct LocalMeta {
    /// thread_id -> latest read message timestamp (ms)
    pub last_read: HashMap<String, u64>,
}

impl LocalMeta {
    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(text) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(path, text);
        }
    }

    pub fn mark_read(&mut self, thread_id: &str, ts: u64, path: &Path) {
        let entry = self.last_read.entry(thread_id.to_string()).or_insert(0);
        if ts > *entry {
            *entry = ts;
            self.save(path);
        }
    }
}

pub fn thread_to_id(thread: &Thread) -> String {
    match thread {
        Thread::Contact(id) => format!("contact:{}", id.service_id_string()),
        Thread::Group(key) => format!("group:{}", hex::encode(key)),
    }
}

pub fn parse_thread_id(thread_id: &str) -> Result<Thread> {
    if let Some(rest) = thread_id.strip_prefix("contact:") {
        if let Some(sid) = ServiceId::parse_from_service_id_string(rest) {
            return Ok(Thread::Contact(sid));
        }
        if let Ok(uuid) = Uuid::parse_str(rest) {
            return Ok(Thread::Contact(ServiceId::Aci(Aci::from(uuid))));
        }
        return Err(anyhow!("invalid contact service id: {rest}"));
    }
    if let Some(rest) = thread_id.strip_prefix("group:") {
        let bytes = hex::decode(rest).context("invalid group hex key")?;
        let key: GroupMasterKeyBytes = bytes
            .try_into()
            .map_err(|_| anyhow!("group master key must be 32 bytes"))?;
        return Ok(Thread::Group(key));
    }
    // Fallback: raw UUID or 64-char hex group key
    if let Some(sid) = ServiceId::parse_from_service_id_string(thread_id) {
        return Ok(Thread::Contact(sid));
    }
    if let Ok(uuid) = Uuid::parse_str(thread_id) {
        return Ok(Thread::Contact(ServiceId::Aci(Aci::from(uuid))));
    }
    if thread_id.len() == 64 {
        if let Ok(bytes) = hex::decode(thread_id) {
            if let Ok(key) = GroupMasterKeyBytes::try_from(bytes) {
                return Ok(Thread::Group(key));
            }
        }
    }
    Err(anyhow!(
        "unrecognized thread_id '{thread_id}' (expected contact:<id> or group:<hex>)"
    ))
}

pub async fn display_name_for_service_id<S: Store>(
    manager: &Manager<S, Registered>,
    sid: &ServiceId,
) -> String {
    if let Ok(Some(contact)) = manager.store().contact_by_id(sid).await {
        if !contact.name.trim().is_empty() {
            return contact.name;
        }
        if let Some(phone) = contact.phone_number {
            return phone.to_string();
        }
    }
    if let Ok(Some(profile)) = manager
        .store()
        .profile(sid.raw_uuid(), presage::libsignal_service::prelude::ProfileKey::create([0u8; 32]))
        .await
    {
        if let Some(name) = profile.name {
            let full = match name.family_name {
                Some(f) if !f.is_empty() => format!("{} {}", name.given_name, f),
                _ => name.given_name,
            };
            if !full.trim().is_empty() {
                return full;
            }
        }
    }
    sid.service_id_string()
}

pub async fn thread_name<S: Store>(manager: &Manager<S, Registered>, thread: &Thread) -> String {
    match thread {
        Thread::Contact(sid) => {
            let my_aci = manager.registration_data().service_ids.aci;
            if sid.raw_uuid() == my_aci {
                return "Note to Self".to_string();
            }
            display_name_for_service_id(manager, sid).await
        }
        Thread::Group(key) => match manager.store().group(*key).await {
            Ok(Some(group)) if !group.title.trim().is_empty() => group.title,
            _ => format!("Group {}", &hex::encode(key)[..8]),
        },
    }
}

pub fn extract_data_message(content: &Content) -> Option<(&DataMessage, bool)> {
    match &content.body {
        ContentBody::DataMessage(dm) => Some((dm, false)),
        ContentBody::EditMessage(EditMessage {
            data_message: Some(dm),
            ..
        }) => Some((dm, false)),
        ContentBody::SynchronizeMessage(SyncMessage {
            content:
                Some(SyncContent::Sent(Sent {
                    message: Some(dm), ..
                })),
            ..
        }) => Some((dm, true)),
        ContentBody::SynchronizeMessage(SyncMessage {
            content:
                Some(SyncContent::Sent(Sent {
                    edit_message:
                        Some(EditMessage {
                            data_message: Some(dm),
                            ..
                        }),
                    ..
                })),
            ..
        }) => Some((dm, true)),
        _ => None,
    }
}

pub fn attachment_ext(ptr: &AttachmentPointer) -> String {
    if let Some(ct) = ptr.content_type.as_deref() {
        if let Some(exts) = mime_guess::get_mime_extensions_str(ct) {
            if let Some(first) = exts.first() {
                return (*first).to_string();
            }
        }
    }
    if let Some(name) = ptr.file_name.as_deref() {
        if let Some(ext) = Path::new(name).extension().and_then(|e| e.to_str()) {
            return ext.to_string();
        }
    }
    "bin".to_string()
}

pub fn attachment_local_path(attachments_dir: &Path, ts: u64, idx: usize, ptr: &AttachmentPointer) -> PathBuf {
    let ext = attachment_ext(ptr);
    attachments_dir.join(format!("att-{ts}-{idx}.{ext}"))
}

pub async fn ensure_attachments_downloaded<S: Store>(
    manager: &Manager<S, Registered>,
    attachments_dir: &Path,
    ts: u64,
    pointers: &[AttachmentPointer],
    fetch_missing: bool,
) -> Vec<AttachmentDto> {
    let mut out = Vec::new();
    for (idx, ptr) in pointers.iter().enumerate() {
        let ct = ptr
            .content_type
            .clone()
            .unwrap_or_else(|| "application/octet-stream".to_string());
        let is_image = ct.starts_with("image/");
        let path = attachment_local_path(attachments_dir, ts, idx, ptr);

        if !path.exists() && fetch_missing {
            // Auto-download attachments up to 8 MB so Blood Type can render images inline
            let size_ok = ptr.size.map_or(true, |s| s <= 8 * 1024 * 1024);
            if size_ok {
                if let Ok(bytes) = manager.get_attachment(ptr).await {
                    let _ = std::fs::create_dir_all(attachments_dir);
                    let _ = std::fs::write(&path, &bytes);
                }
            }
        }

        if path.exists() {
            out.push(AttachmentDto {
                path: path.display().to_string(),
                content_type: ct,
                file_name: ptr.file_name.clone(),
                is_image,
            });
        }
    }
    out
}

pub fn summarize_data_message(dm: &DataMessage) -> Option<String> {
    if let Some(body) = dm.body.as_deref() {
        if !body.is_empty() {
            return Some(body.to_string());
        }
    }
    if !dm.attachments.is_empty() {
        let first_ct = dm.attachments[0]
            .content_type
            .as_deref()
            .unwrap_or("file");
        let label = if first_ct.starts_with("image/") {
            "[Photo]"
        } else if first_ct.starts_with("audio/") {
            "[Voice note]"
        } else if first_ct.starts_with("video/") {
            "[Video]"
        } else {
            "[Attachment]"
        };
        return Some(if dm.attachments.len() > 1 {
            format!("{label} ({} files)", dm.attachments.len())
        } else {
            label.to_string()
        });
    }
    if dm.sticker.is_some() {
        return Some("[Sticker]".to_string());
    }
    None
}

pub async fn collect_threads<S: Store>(
    manager: &Manager<S, Registered>,
    meta: &LocalMeta,
    limit: usize,
) -> Result<(Vec<ThreadDto>, usize, usize, usize)> {
    let my_aci = manager.registration_data().service_ids.aci;
    let mut threads_out = Vec::new();
    let mut contacts_count = 0usize;
    let mut groups_count = 0usize;
    let mut total_unread = 0usize;

    // Contacts
    if let Ok(iter) = manager.store().contacts().await {
        for contact in iter.flatten() {
            contacts_count += 1;
            let sid = ServiceId::Aci(Aci::from(contact.uuid));
            let thread = Thread::Contact(sid);
            let tid = thread_to_id(&thread);
            let name = if contact.uuid == my_aci {
                "Note to Self".to_string()
            } else if !contact.name.trim().is_empty() {
                contact.name.clone()
            } else if let Some(ref p) = contact.phone_number {
                p.to_string()
            } else {
                sid.service_id_string()
            };

            let (last_message, last_timestamp, unread) =
                thread_summary(manager, &thread, &tid, meta, my_aci).await;
            total_unread += unread;

            threads_out.push(ThreadDto {
                id: tid,
                name,
                is_group: false,
                phone: contact.phone_number.map(|p| p.to_string()),
                member_count: None,
                last_message,
                last_timestamp,
                unread,
            });
        }
    }

    // Groups
    if let Ok(iter) = manager.store().groups().await {
        for item in iter.flatten() {
            groups_count += 1;
            let (master_key, group) = item;
            let thread = Thread::Group(master_key);
            let tid = thread_to_id(&thread);
            let name = if !group.title.trim().is_empty() {
                group.title.clone()
            } else {
                format!("Group {}", &hex::encode(master_key)[..8])
            };

            let (last_message, last_timestamp, unread) =
                thread_summary(manager, &thread, &tid, meta, my_aci).await;
            total_unread += unread;

            threads_out.push(ThreadDto {
                id: tid,
                name,
                is_group: true,
                phone: None,
                member_count: Some(group.members.len()),
                last_message,
                last_timestamp,
                unread,
            });
        }
    }

    // Sort: unread + most recent timestamp first, then alphabetical
    threads_out.sort_by(|a, b| {
        b.last_timestamp
            .cmp(&a.last_timestamp)
            .then_with(|| b.unread.cmp(&a.unread))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    threads_out.truncate(limit);

    Ok((threads_out, contacts_count, groups_count, total_unread))
}

async fn thread_summary<S: Store>(
    manager: &Manager<S, Registered>,
    thread: &Thread,
    tid: &str,
    meta: &LocalMeta,
    my_aci: Uuid,
) -> (String, u64, usize) {
    let last_read_ts = meta.last_read.get(tid).copied().unwrap_or(0);
    let mut last_msg = String::new();
    let mut last_ts = 0u64;
    let mut unread = 0usize;

    if let Ok(iter) = manager.store().messages(thread, 0..).await {
        for content in iter.flatten() {
            let ts = content.timestamp();
            let Some((dm, is_sync_sent)) = extract_data_message(&content) else {
                continue;
            };
            if dm.reaction.is_some() {
                continue;
            }
            let Some(summary) = summarize_data_message(dm) else {
                continue;
            };
            let from_me = is_sync_sent || content.metadata.sender.raw_uuid() == my_aci;
            if ts >= last_ts {
                last_ts = ts;
                last_msg = summary;
            }
            if !from_me && ts > last_read_ts {
                unread += 1;
            }
        }
    }

    (last_msg, last_ts, unread)
}

pub async fn get_thread_messages<S: Store>(
    manager: &Manager<S, Registered>,
    attachments_dir: &Path,
    thread: &Thread,
    limit: usize,
) -> Result<Vec<MessageDto>> {
    let my_aci = manager.registration_data().service_ids.aci;
    let mut messages = Vec::new();
    let mut reactions_by_ts: HashMap<u64, BTreeMap<String, usize>> = HashMap::new();
    let mut sender_cache: HashMap<String, String> = HashMap::new();

    let iter = manager.store().messages(thread, 0..).await?;
    for content in iter.flatten() {
        let ts = content.timestamp();
        let Some((dm, is_sync_sent)) = extract_data_message(&content) else {
            continue;
        };

        if let Some(ref rxn) = dm.reaction {
            if let (Some(target_ts), Some(emoji)) = (rxn.target_sent_timestamp, rxn.emoji.as_ref()) {
                let map = reactions_by_ts.entry(target_ts).or_default();
                if rxn.remove.unwrap_or(false) {
                    if let Some(c) = map.get_mut(emoji) {
                        *c = c.saturating_sub(1);
                        if *c == 0 {
                            map.remove(emoji);
                        }
                    }
                } else {
                    *map.entry(emoji.clone()).or_insert(0) += 1;
                }
            }
            continue;
        }

        let Some(body) = summarize_data_message(dm) else {
            continue;
        };

        let from_me = is_sync_sent || content.metadata.sender.raw_uuid() == my_aci;
        let sender_id = content.metadata.sender.service_id_string();
        let sender_name = if from_me {
            "You".to_string()
        } else if let Some(cached) = sender_cache.get(&sender_id) {
            cached.clone()
        } else {
            let name = display_name_for_service_id(manager, &content.metadata.sender).await;
            sender_cache.insert(sender_id.clone(), name.clone());
            name
        };

        let quote = dm.quote.as_ref().and_then(|q: &Quote| q.text.clone());
        let attachments =
            ensure_attachments_downloaded(manager, attachments_dir, ts, &dm.attachments, false)
                .await;

        messages.push(MessageDto {
            timestamp: ts,
            sender_id,
            sender_name,
            from_me,
            body,
            quote,
            attachments,
            reactions: Vec::new(),
        });
    }

    // Attach aggregated reactions
    for msg in &mut messages {
        if let Some(rxns) = reactions_by_ts.remove(&msg.timestamp) {
            msg.reactions = rxns
                .into_iter()
                .map(|(emoji, count)| ReactionDto { emoji, count })
                .collect();
        }
    }

    messages.sort_by_key(|m| m.timestamp);
    if messages.len() > limit {
        let start = messages.len() - limit;
        messages.drain(0..start);
    }

    Ok(messages)
}

pub async fn search_messages<S: Store>(
    manager: &Manager<S, Registered>,
    query: &str,
    limit: usize,
) -> Result<Vec<SearchHitDto>> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Ok(Vec::new());
    }

    let my_aci = manager.registration_data().service_ids.aci;
    let mut hits = Vec::new();
    let mut all_threads: Vec<(Thread, String)> = Vec::new();

    if let Ok(iter) = manager.store().contacts().await {
        for c in iter.flatten() {
            let sid = ServiceId::Aci(Aci::from(c.uuid));
            let name = if c.uuid == my_aci {
                "Note to Self".to_string()
            } else if !c.name.trim().is_empty() {
                c.name
            } else {
                sid.service_id_string()
            };
            all_threads.push((Thread::Contact(sid), name));
        }
    }
    if let Ok(iter) = manager.store().groups().await {
        for (key, g) in iter.flatten() {
            let name = if !g.title.trim().is_empty() {
                g.title
            } else {
                format!("Group {}", &hex::encode(key)[..8])
            };
            all_threads.push((Thread::Group(key), name));
        }
    }

    for (thread, tname) in all_threads {
        let tid = thread_to_id(&thread);
        if let Ok(iter) = manager.store().messages(&thread, 0..).await {
            for content in iter.flatten() {
                let Some((dm, is_sync_sent)) = extract_data_message(&content) else {
                    continue;
                };
                if dm.reaction.is_some() {
                    continue;
                }
                let Some(body) = dm.body.as_deref() else {
                    continue;
                };
                if body.to_lowercase().contains(&q) {
                    let from_me = is_sync_sent || content.metadata.sender.raw_uuid() == my_aci;
                    let sender_name = if from_me {
                        "You".to_string()
                    } else {
                        display_name_for_service_id(manager, &content.metadata.sender).await
                    };
                    hits.push(SearchHitDto {
                        thread_id: tid.clone(),
                        thread_name: tname.clone(),
                        sender_name,
                        timestamp: content.timestamp(),
                        body: body.to_string(),
                    });
                }
            }
        }
    }

    hits.sort_by(|a, b| b.timestamp.cmp(&a.timestamp));
    hits.truncate(limit);
    Ok(hits)
}
