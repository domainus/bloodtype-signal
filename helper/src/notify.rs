//! Desktop notifications over D-Bus, one per chat, with inline reply where the
//! desktop offers it (KDE Plasma does).

use std::cell::{OnceCell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use anyhow::{Context, Result};
use futures::StreamExt;
use zbus::zvariant::Value;

use crate::protocol::Event;
use crate::Emitter;

const REPLY: &str = "inline-reply";
const MARK_READ: &str = "mark-read";
const OPEN: &str = "default";

#[zbus::proxy(
    interface = "org.freedesktop.Notifications",
    default_service = "org.freedesktop.Notifications",
    default_path = "/org/freedesktop/Notifications"
)]
trait Notifications {
    #[allow(clippy::too_many_arguments)]
    fn notify(
        &self,
        app_name: &str,
        replaces_id: u32,
        app_icon: &str,
        summary: &str,
        body: &str,
        actions: &[&str],
        hints: HashMap<&str, Value<'_>>,
        expire_timeout: i32,
    ) -> zbus::Result<u32>;

    fn close_notification(&self, id: u32) -> zbus::Result<()>;
    fn get_capabilities(&self) -> zbus::Result<Vec<String>>;

    #[zbus(signal)]
    fn action_invoked(&self, id: u32, action_key: String) -> zbus::Result<()>;
    #[zbus(signal)]
    fn notification_replied(&self, id: u32, text: String) -> zbus::Result<()>;
    #[zbus(signal)]
    fn notification_closed(&self, id: u32, reason: u32) -> zbus::Result<()>;
}

struct Session {
    proxy: NotificationsProxy<'static>,
    capabilities: Vec<String>,
}

pub struct Notice {
    pub thread_id: String,
    pub title: String,
    pub body: String,
    pub image: Option<String>,
    pub silent: bool,
}

#[derive(Clone)]
pub struct Notifier {
    session: Rc<OnceCell<Session>>,
    shown: Rc<RefCell<HashMap<String, u32>>>,
    emitter: Rc<Emitter>,
}

impl Notifier {
    pub fn new(emitter: Rc<Emitter>) -> Self {
        Self {
            session: Rc::default(),
            shown: Rc::default(),
            emitter,
        }
    }

    async fn session(&self) -> Result<&Session> {
        if let Some(session) = self.session.get() {
            return Ok(session);
        }
        let bus = zbus::Connection::session()
            .await
            .context("no desktop session bus")?;
        let proxy = NotificationsProxy::new(&bus).await?;
        let capabilities = proxy.get_capabilities().await?;
        self.listen(&proxy).await?;
        Ok(self.session.get_or_init(|| Session {
            proxy,
            capabilities,
        }))
    }

    pub async fn show(&self, notice: Notice) -> Result<()> {
        let session = self.session().await?;
        let can = |name: &str| session.capabilities.iter().any(|c| c == name);

        let mut actions = vec![OPEN, "Open"];
        if can(REPLY) {
            actions.extend([REPLY, "Reply"]);
        }
        actions.extend([MARK_READ, "Mark as Read"]);

        let mut hints: HashMap<&str, Value<'_>> = HashMap::from([
            ("category", Value::from("im.received")),
            ("x-kde-reply-placeholder-text", Value::from("Message")),
            ("x-kde-reply-submit-button-text", Value::from("Send")),
        ]);
        if let Some(image) = &notice.image {
            hints.insert("image-path", Value::from(image.as_str()));
        }
        if notice.silent {
            hints.insert("suppress-sound", Value::from(true));
        } else {
            hints.insert("sound-name", Value::from("message-new-instant"));
        }

        let body = if can("body-markup") {
            escape(&notice.body)
        } else {
            notice.body
        };
        let previous = self.shown.borrow().get(&notice.thread_id).copied();
        let id = session
            .proxy
            .notify(
                "Signal",
                previous.unwrap_or(0),
                "dialog-messages",
                &notice.title,
                &body,
                &actions,
                hints,
                -1,
            )
            .await?;
        self.shown.borrow_mut().insert(notice.thread_id, id);
        Ok(())
    }

    /// Takes a chat's notification away, once it has been read somewhere.
    pub async fn withdraw(&self, thread_id: &str) {
        let id = self.shown.borrow_mut().remove(thread_id);
        if let (Some(id), Some(session)) = (id, self.session.get()) {
            let _ = session.proxy.close_notification(id).await;
        }
    }

    fn chat_of(&self, id: u32) -> Option<String> {
        let shown = self.shown.borrow();
        shown
            .iter()
            .find(|(_, v)| **v == id)
            .map(|(k, _)| k.clone())
    }

    fn report(&self, id: u32, action: &str, text: Option<String>) {
        if let Some(thread_id) = self.chat_of(id) {
            let action = action.to_string();
            self.emitter.event(Event::NotificationAction {
                thread_id,
                action,
                text,
            });
        }
    }

    async fn listen(&self, proxy: &NotificationsProxy<'static>) -> Result<()> {
        let mut invoked = proxy.receive_action_invoked().await?;
        let mut replied = proxy.receive_notification_replied().await?;
        let mut closed = proxy.receive_notification_closed().await?;
        let this = self.clone();
        tokio::task::spawn_local(async move {
            loop {
                tokio::select! {
                    Some(signal) = invoked.next() => {
                        let Ok(args) = signal.args() else { continue };
                        let action = match args.action_key.as_str() {
                            MARK_READ => "read",
                            OPEN => "open",
                            _ => continue,
                        };
                        this.report(args.id, action, None);
                    }
                    Some(signal) = replied.next() => {
                        let Ok(args) = signal.args() else { continue };
                        this.report(args.id, "reply", Some(args.text.clone()));
                    }
                    Some(signal) = closed.next() => {
                        let Ok(args) = signal.args() else { continue };
                        // An expired notification stays in Plasma's history,
                        // where it can still be answered or withdrawn.
                        const EXPIRED: u32 = 1;
                        if args.reason != EXPIRED {
                            this.forget(args.id).await;
                        }
                    }
                    else => break,
                }
            }
        });
        Ok(())
    }

    /// Plasma closes a notification as it reports the answer, so the chat is
    /// kept long enough for that report to find it.
    async fn forget(&self, id: u32) {
        let this = self.clone();
        tokio::task::spawn_local(async move {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            this.shown.borrow_mut().retain(|_, shown| *shown != id);
        });
    }
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}
