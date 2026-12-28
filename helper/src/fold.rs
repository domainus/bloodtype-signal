//! Turns stored Signal events into the messages a person sees: edits replace
//! the text they change, and each person has at most one reaction per message.

use std::collections::{BTreeMap, HashMap};

use presage::libsignal_service::content::{Content, ContentBody, DataMessage};
use presage::libsignal_service::proto::body_range::AssociatedValue;
use presage::libsignal_service::proto::sync_message::{Content as SyncContent, Sent};
use presage::libsignal_service::proto::{BodyRange, EditMessage, SyncMessage};
use presage::libsignal_service::protocol::{Aci, ServiceId};
use presage::store::ContentExt;
use uuid::Uuid;

use crate::protocol::ReactionDto;

const VOICE_MESSAGE: u32 = 1;

#[derive(Debug, Clone)]
pub struct Message {
    pub sent_at: u64,
    pub sender: ServiceId,
    pub from_me: bool,
    pub edited: bool,
    /// Every stored event that makes up this message: itself and its edits
    pub rows: Vec<u64>,
    pub data: DataMessage,
    pub reactions: Vec<ReactionDto>,
}

/// The time a stored event was written under, which for an edit differs from
/// the time of the message it changes.
pub fn row_time(content: &Content) -> u64 {
    content.metadata.client_timestamp.timestamp_millis() as u64
}

pub fn is_edit(content: &Content) -> bool {
    match &content.body {
        ContentBody::EditMessage(_) => true,
        ContentBody::SynchronizeMessage(SyncMessage {
            content: Some(SyncContent::Sent(sent)),
            ..
        }) => sent.edit_message.is_some(),
        _ => false,
    }
}

/// The message inside an event, and whether another of our devices sent it.
pub fn data_message(content: &Content) -> Option<(&DataMessage, bool)> {
    match &content.body {
        ContentBody::DataMessage(dm) => Some((dm, false)),
        ContentBody::EditMessage(EditMessage { data_message, .. }) => {
            data_message.as_ref().map(|dm| (dm, false))
        }
        ContentBody::SynchronizeMessage(SyncMessage {
            content:
                Some(SyncContent::Sent(Sent {
                    message,
                    edit_message,
                    ..
                })),
            ..
        }) => message
            .as_ref()
            .or_else(|| edit_message.as_ref()?.data_message.as_ref())
            .map(|dm| (dm, true)),
        _ => None,
    }
}

/// Whether a message has something to show in a chat.
pub fn is_visible(dm: &DataMessage) -> bool {
    dm.reaction.is_none() && dm.delete.is_none() && preview(dm).is_some()
}

/// One line that stands for a message in a list or an alert.
pub fn preview(dm: &DataMessage) -> Option<String> {
    if dm.is_view_once() {
        return Some("View-once media".into());
    }
    if let Some(body) = dm.body.as_deref().filter(|b| !b.trim().is_empty()) {
        return Some(body.to_string());
    }
    if let Some(first) = dm.attachments.first() {
        let kind = first.content_type.as_deref().unwrap_or("");
        let one = match kind.split('/').next().unwrap_or("") {
            "image" if kind == "image/gif" => "GIF",
            "image" => "Photo",
            "video" => "Video",
            "audio" if first.flags() & VOICE_MESSAGE != 0 => "Voice Message",
            "audio" => "Audio",
            _ => "File",
        };
        return Some(match dm.attachments.len() {
            1 if one == "File" => first.file_name.clone().unwrap_or_else(|| one.into()),
            1 => one.into(),
            n if one == "Photo" => format!("{n} Photos"),
            n => format!("{n} Attachments"),
        });
    }
    if let Some(sticker) = &dm.sticker {
        return Some(match sticker.emoji.as_deref() {
            Some(emoji) if !emoji.is_empty() => format!("{emoji} Sticker"),
            _ => "Sticker".into(),
        });
    }
    if !dm.contact.is_empty() {
        return Some("Contact Card".into());
    }
    None
}

/// Folds events, in any order, into messages ordered by sent time.
pub fn fold(mut events: Vec<Content>, me: Uuid) -> Vec<Message> {
    events.sort_by_key(row_time);
    let mut messages: Vec<Message> = Vec::new();
    // An edit of an edit may name either version, so every version points at
    // the message it belongs to.
    let mut versions: HashMap<(Uuid, u64), usize> = HashMap::new();
    let mut reactions: Vec<(Uuid, u64, Uuid, Option<String>)> = Vec::new();

    for event in &events {
        let Some((dm, synced)) = data_message(event) else {
            continue;
        };
        let sender = event.metadata.sender;
        let author = sender.raw_uuid();
        if let Some(reaction) = &dm.reaction {
            if let (Some(target), Some(at)) = (
                reaction.parse_target_author_aci(),
                reaction.target_sent_timestamp,
            ) {
                let emoji = reaction.emoji.clone().filter(|_| !reaction.remove());
                reactions.push((Uuid::from(target), at, author, emoji));
            }
            continue;
        }
        if !is_visible(dm) {
            continue;
        }
        let edit = is_edit(event);
        let sent_at = event.timestamp();
        let known = versions.get(&(author, sent_at)).copied().filter(|_| edit);
        let index = known.unwrap_or(messages.len());
        match known {
            Some(i) => {
                messages[i].data = dm.clone();
                messages[i].edited = true;
                messages[i].rows.push(row_time(event));
            }
            None => messages.push(Message {
                sent_at,
                sender,
                from_me: synced || author == me,
                edited: edit,
                rows: vec![row_time(event)],
                data: dm.clone(),
                reactions: Vec::new(),
            }),
        }
        versions.insert((author, sent_at), index);
        versions.insert((author, row_time(event)), index);
    }

    let mut by_message: HashMap<usize, BTreeMap<Uuid, Option<String>>> = HashMap::new();
    for (author, at, reactor, emoji) in reactions {
        if let Some(&index) = versions.get(&(author, at)) {
            by_message.entry(index).or_default().insert(reactor, emoji);
        }
    }
    for (index, given) in by_message {
        messages[index].reactions = tally(given, me);
    }
    messages.sort_by_key(|m| m.sent_at);
    messages
}

fn tally(given: BTreeMap<Uuid, Option<String>>, me: Uuid) -> Vec<ReactionDto> {
    let mut counts: BTreeMap<String, ReactionDto> = BTreeMap::new();
    for (reactor, emoji) in given {
        let Some(emoji) = emoji else { continue };
        let entry = counts.entry(emoji.clone()).or_insert(ReactionDto {
            emoji,
            count: 0,
            mine: false,
        });
        entry.count += 1;
        entry.mine |= reactor == me;
    }
    let mut out: Vec<_> = counts.into_values().collect();
    out.sort_by(|a, b| b.count.cmp(&a.count));
    out
}

/// The people a message mentions. Signal writes each as one placeholder
/// character in the text.
pub fn mentions(ranges: &[BodyRange]) -> Vec<(usize, usize, Aci)> {
    let mut out: Vec<_> = ranges
        .iter()
        .filter_map(|range| {
            let uuid = match range.associated_value.as_ref()? {
                AssociatedValue::MentionAci(text) => Uuid::parse_str(text).ok()?,
                AssociatedValue::MentionAciBinary(bytes) => Uuid::from_slice(bytes).ok()?,
                AssociatedValue::Style(_) => return None,
            };
            Some((
                range.start() as usize,
                range.length() as usize,
                Aci::from(uuid),
            ))
        })
        .collect();
    out.sort_by_key(|m| m.0);
    out
}

/// Puts names where a message has mention placeholders. Positions count
/// UTF-16 units, as Signal does.
pub fn with_names(body: &str, names: &[(usize, usize, String)]) -> String {
    let units: Vec<u16> = body.encode_utf16().collect();
    let mut out: Vec<u16> = Vec::with_capacity(units.len());
    let mut at = 0;
    for (start, length, name) in names {
        if *start < at || start + length > units.len() {
            continue;
        }
        out.extend_from_slice(&units[at..*start]);
        out.push(u16::from(b'@'));
        out.extend(name.encode_utf16());
        at = start + length;
    }
    out.extend_from_slice(&units[at..]);
    String::from_utf16_lossy(&out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use presage::libsignal_service::content::{Metadata, Reaction};
    use presage::libsignal_service::proto::AttachmentPointer;
    use presage::libsignal_service::protocol::DeviceId;

    const ME: u128 = 1;
    const ANA: u128 = 2;

    fn event(from: u128, at: u64, body: ContentBody) -> Content {
        let sender = ServiceId::Aci(Aci::from(Uuid::from_u128(from)));
        let time = chrono::DateTime::from_timestamp_millis(at as i64).unwrap();
        Content {
            metadata: Metadata {
                sender,
                destination: sender,
                sender_device: DeviceId::new(1).unwrap(),
                pni_verified: None,
                client_timestamp: time,
                server_timestamp: time,
                needs_receipt: false,
                unidentified_sender: false,
                was_plaintext: false,
                server_guid: None,
            },
            body,
        }
    }

    fn text(body: &str) -> DataMessage {
        DataMessage {
            body: Some(body.into()),
            ..Default::default()
        }
    }

    fn react(from: u128, at: u64, emoji: &str, remove: bool) -> Content {
        let reaction = Reaction {
            emoji: Some(emoji.into()),
            remove: Some(remove),
            target_author_aci: Some(Uuid::from_u128(ANA).to_string()),
            target_sent_timestamp: Some(10),
            ..Default::default()
        };
        let dm = DataMessage {
            reaction: Some(reaction),
            ..Default::default()
        };
        event(from, at, ContentBody::DataMessage(dm))
    }

    fn edit(at: u64, target: u64, body: &str) -> Content {
        let message = EditMessage {
            target_sent_timestamp: Some(target),
            data_message: Some(text(body)),
        };
        event(ANA, at, ContentBody::EditMessage(message))
    }

    #[test]
    fn a_new_reaction_replaces_the_old_one_from_the_same_person() {
        let out = fold(
            vec![
                react(ME, 13, "🔥", false),
                event(ANA, 10, ContentBody::DataMessage(text("hi"))),
                react(ME, 12, "👍", false),
                react(ANA, 14, "🔥", false),
            ],
            Uuid::from_u128(ME),
        );
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].reactions.len(), 1);
        assert_eq!(out[0].reactions[0].count, 2);
        assert!(out[0].reactions[0].mine);
    }

    #[test]
    fn a_removed_reaction_is_gone() {
        let out = fold(
            vec![
                event(ANA, 10, ContentBody::DataMessage(text("hi"))),
                react(ME, 12, "👍", false),
                react(ME, 13, "👍", true),
            ],
            Uuid::from_u128(ME),
        );
        assert!(out[0].reactions.is_empty());
    }

    #[test]
    fn edits_change_the_message_in_place() {
        let out = fold(
            vec![
                event(ANA, 10, ContentBody::DataMessage(text("one"))),
                event(ME, 11, ContentBody::DataMessage(text("mine"))),
                edit(20, 10, "two"),
                edit(30, 20, "three"),
            ],
            Uuid::from_u128(ME),
        );
        let bodies: Vec<_> = out.iter().map(|m| m.data.body.clone().unwrap()).collect();
        assert_eq!(bodies, ["three", "mine"]);
        assert_eq!(out[0].rows, [10, 20, 30]);
        assert!(out[0].edited && !out[1].edited);
        assert!(out[1].from_me && !out[0].from_me);
    }

    #[test]
    fn names_replace_placeholders_after_emoji() {
        let body = "👋 \u{fffc}, hello";
        assert_eq!(with_names(body, &[(3, 1, "Ana".into())]), "👋 @Ana, hello");
        assert_eq!(with_names("hi", &[(9, 1, "Ana".into())]), "hi");
    }

    #[test]
    fn previews_name_what_was_sent() {
        let photo = AttachmentPointer {
            content_type: Some("image/jpeg".into()),
            ..Default::default()
        };
        let mut dm = DataMessage {
            attachments: vec![photo.clone()],
            ..Default::default()
        };
        assert_eq!(preview(&dm).unwrap(), "Photo");
        dm.attachments.push(photo);
        assert_eq!(preview(&dm).unwrap(), "2 Photos");
        assert_eq!(preview(&DataMessage::default()), None);
    }
}
