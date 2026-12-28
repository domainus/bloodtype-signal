use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize)]
pub struct Request {
    pub id: u64,
    #[serde(flatten)]
    pub cmd: Command,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Command {
    Status,
    ListThreads {
        #[serde(default = "default_thread_limit")]
        limit: usize,
    },
    GetMessages {
        thread_id: String,
        #[serde(default = "default_msg_limit")]
        limit: usize,
    },
    Send {
        thread_id: String,
        #[serde(default)]
        body: String,
        /// Paths of files to send with the message
        #[serde(default)]
        attachments: Vec<String>,
    },
    React {
        thread_id: String,
        target_author: String,
        target_timestamp: u64,
        emoji: String,
        #[serde(default)]
        remove: bool,
    },
    MarkRead {
        thread_id: String,
        /// Read up to this message. Everything received so far when omitted.
        #[serde(default)]
        up_to: Option<u64>,
    },
    /// Show or replace a chat's desktop notification
    Notify {
        thread_id: String,
        title: String,
        body: String,
        #[serde(default)]
        image: Option<String>,
        #[serde(default)]
        silent: bool,
    },
    Search {
        query: String,
        #[serde(default = "default_search_limit")]
        limit: usize,
    },
    Sync,
    Link {
        #[serde(default = "default_device_name")]
        device_name: String,
    },
    Unlink,
}

fn default_thread_limit() -> usize {
    60
}

fn default_msg_limit() -> usize {
    40
}

fn default_search_limit() -> usize {
    25
}

fn default_device_name() -> String {
    "Blood Type".to_string()
}

#[derive(Debug, Serialize)]
pub struct Response {
    pub id: u64,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Response {
    pub fn ok(id: u64, result: impl Serialize) -> Self {
        Self {
            id,
            ok: true,
            result: serde_json::to_value(result).ok(),
            error: None,
        }
    }

    pub fn err(id: u64, message: impl Into<String>) -> Self {
        Self {
            id,
            ok: false,
            result: None,
            error: Some(message.into()),
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    Ready {
        linked: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        aci: Option<String>,
        db_path: String,
    },
    Qr {
        url: String,
        png_path: String,
    },
    Linked {
        aci: String,
    },
    /// The messages that waited on the server have all arrived.
    SyncComplete,
    /// The connection to Signal: "online", "offline", or "unlinked" when the
    /// phone has removed this device.
    Connection {
        state: &'static str,
    },
    Message {
        thread_id: String,
        thread_name: String,
        is_group: bool,
        sender_name: String,
        from_me: bool,
        timestamp: u64,
        body: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        avatar: Option<String>,
        /// Already read on another device
        read: bool,
        /// Arrived while catching up, not just now
        backlog: bool,
    },
    Reaction {
        thread_id: String,
        thread_name: String,
        is_group: bool,
        sender_name: String,
        emoji: String,
        /// The message reacted to is ours
        to_me: bool,
        backlog: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        avatar: Option<String>,
    },
    /// Something already shown in this chat changed: an edit, a deletion, a
    /// receipt, or a finished download.
    Changed {
        thread_id: String,
    },
    /// A chat was read, here or on another device.
    Read {
        thread_id: String,
        unread: usize,
    },
    NotificationAction {
        thread_id: String,
        action: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        text: Option<String>,
    },
    LinkFailed {
        message: String,
    },
    Error {
        message: String,
    },
}

#[derive(Debug, Clone, Serialize)]
pub struct StatusDto {
    pub linked: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aci: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phone: Option<String>,
    pub db_path: String,
    pub contacts: usize,
    pub groups: usize,
    pub total_unread: usize,
    pub connection: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct ThreadDto {
    pub id: String,
    pub name: String,
    pub is_group: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phone: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub member_count: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avatar: Option<String>,
    #[serde(flatten)]
    pub summary: Summary,
}

/// The newest message of a chat and how many are unread.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Summary {
    pub last_message: String,
    /// First name of who sent it, in a group. Empty otherwise.
    pub last_sender: String,
    pub last_from_me: bool,
    pub last_timestamp: u64,
    pub unread: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct AttachmentDto {
    /// Missing until the file has been downloaded
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub content_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_name: Option<String>,
    pub is_image: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<u32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ReactionDto {
    pub emoji: String,
    pub count: usize,
    pub mine: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct QuoteDto {
    pub sender_name: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct MessageDto {
    pub timestamp: u64,
    pub sender_id: String,
    pub sender_name: String,
    pub from_me: bool,
    /// What the person wrote. Empty for a photo without a caption.
    pub body: String,
    /// One line that stands for the message, never empty
    pub preview: String,
    pub edited: bool,
    /// "sent", "delivered" or "read", for our own messages
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quote: Option<QuoteDto>,
    pub attachments: Vec<AttachmentDto>,
    pub reactions: Vec<ReactionDto>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SearchHitDto {
    pub thread_id: String,
    pub thread_name: String,
    pub sender_name: String,
    pub timestamp: u64,
    pub body: String,
}
