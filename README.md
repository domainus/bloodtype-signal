# bloodtype-signal

Signal in [Blood Type](https://github.com/domainus/bloodtype), for KDE Plasma and Bazzite (it should also build on macOS, where it is untested). No Electron, no Java, no container: a plugin and a small Rust helper built on [`presage`](https://github.com/whisperfish/presage).

## What it does

- **Chats.** Every conversation as bubbles, with photos, files, quotes, reactions, edits and disappearing messages. Type to find someone, ↑/↓ to move, ↵ to write, ↵ to send. A message shows at once as *Sending…*, then *Sent*, *Delivered*, *Read*. One that fails says *Not Delivered* and is kept until you send it again or delete it.
- **Read in one place, read everywhere.** Looking at a chat for a second marks it as read here and on your phone, and sends read receipts if your Signal account has them on. Reading on the phone clears the count and the notification here.
- **Notifications** come from the desktop, one per chat, with a reply field on Plasma. Messages that arrived while the computer was off come as a single one. Mute a chat, or make someone a VIP, from ⌘K.
- **Quiet while playing.** With a game in front, notifications wait and are summed up afterwards. VIPs get through.
- **Root search.** Type a name and ⇥ to send without opening anything, or run *Send Signal Message*. A name that could mean two people sends to neither.
- **Tray, widget and Quick AI.** Unread chats in the system tray and over root search; `@signal` can list what is unread, read a chat, and send a message once you confirm it.

Messages from before this computer was linked stay on the phone: Signal does not hand them to a device linked this way.

## Requirements

- [Blood Type](https://github.com/domainus/bloodtype) with conversation views (`ChatMessage` in its plugin types)
- To build the helper: Rust, `protoc`, `cmake`, and `clang` or `gcc`

## Install

```bash
git clone https://github.com/domainus/bloodtype-signal.git
cd bloodtype-signal
./install.sh
```

This builds the helper, puts it in `~/.local/bin/`, and adds the plugin to Blood Type.

Then open Blood Type, run **Link Signal**, allow what it asks for, and scan the code with Signal on your phone (**Settings › Linked Devices › Link New Device**).

A hotkey for your chats:

```bash
bloodtype hotkeys bind plugin:signal.inbox cmd+s
```

Settings are under **Settings → Extensions → Signal**.

## How it is built

```text
Blood Type
  └─ plugin/            what you see
       init.js          commands, tray, widget, Quick AI, and how the parts connect
       chats.js         the chats as last heard of, and messages on their way out
       views.js         inbox, files, search, linking
       alerts.js        when to notify
       bridge.js        one JSON object a line, to and from the helper
  └─ bloodtype-signal-helper daemon
       └─ ~/.local/share/bloodtype-signal/     readable by you alone
            presage.db3          keys and messages (SQLite, or SQLCipher with a passphrase)
            sidekick-state.json  what was read, delivery receipts, disappearing messages
            attachments/ avatars/
```

The helper also runs by itself:

```bash
bloodtype-signal-helper status
bloodtype-signal-helper link --ascii-qr
bloodtype-signal-helper daemon
```

Tests: `node --test tests/` for the plugin (made-up chats, no Signal account), `cargo test` in `helper/`.

## About Signal

This is an unofficial client built on `presage` and `libsignal`. Messages stay end-to-end encrypted, but Signal does not support third-party clients, and a change on its side can need an update here.

## License

AGPL-3.0-only (matching `presage`).
