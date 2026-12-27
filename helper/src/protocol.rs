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
        body: String,
        #[serde(default)]
        attachment: Option<String>,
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
    "Blood Type (Bazzite)".to_string()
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
    SyncComplete,
    Message {
        thread_id: String,
        thread_name: String,
        is_group: bool,
        sender_id: String,
        sender_name: String,
        from_me: bool,
        timestamp: u64,
        body: String,
        attachments: Vec<AttachmentDto>,
    },
    Reaction {
        thread_id: String,
        thread_name: String,
        sender_name: String,
        emoji: String,
        target_timestamp: u64,
        remove: bool,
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
    pub last_message: String,
    pub last_timestamp: u64,
    pub unread: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct AttachmentDto {
    pub path: String,
    pub content_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_name: Option<String>,
    pub is_image: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ReactionDto {
    pub emoji: String,
    pub count: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct MessageDto {
    pub timestamp: u64,
    pub sender_id: String,
    pub sender_name: String,
    pub from_me: bool,
    pub body: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quote: Option<String>,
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
