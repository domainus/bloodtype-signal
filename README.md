# bloodtype-signal

A lightweight, native Signal companion plugin for [Blood Type](https://github.com/domainus/bloodtype) on KDE Plasma / Bazzite (and macOS).

Instead of running Electron, Java, or a container, it pairs a Blood Type Contract 0.4 plugin with a small Rust [`presage`](https://github.com/whisperfish/presage) helper (`bloodtype-signal-helper`) over persistent line-JSON IPC (`Process.Open`).

## Features

- **Root Search Quick-Send (`sig`):** Send a Signal message straight from Blood Type's search bar (`Send Signal Message` with `to` and `message` arguments, or type a contact's name with an inline message).
- **Signal Inbox (`AddView`):** Filterable chats list (`All`, `Unread`, `VIP`, `Groups`) with Markdown conversation transcripts, inline image attachments, reactions (`Ctrl+K` → Quick React), and Form-based replies with file/screenshot attachments.
- **Live Unread Widget (`AddWidget`):** Shows unread count and top threads over Blood Type root search.
- **In-App QR Linking (`Link Signal Device`):** Generates a high-contrast PNG QR code rendered directly inside Blood Type—no terminal needed.
- **KDE Plasma System Tray (`MenuBar.Show`):** Live unread count and jump menu in StatusNotifierItem.
- **Bazzite Game Mode Quiet Filter (`{ app: "activated" }`):** Watches the frontmost app via Blood Type's KWin integration. Holds non-VIP `Banner.Show` alerts while a game (Steam, GameScope, Lutris, Heroic, Proton, etc.) is active, lets VIP contacts break through, and summarizes held messages when you exit the game.
- **Quick AI Tools (`@signal`):** Ask Quick AI to summarize unread threads (`list_unread`, `read_thread`) or draft and send a reply (`send_message`, always gated by Blood Type's built-in confirmation prompt).
- **Local History Search (`Search Signal Messages`):** Search decrypted messages stored locally in `presage` SQLite.

## Requirements

- [Blood Type](https://github.com/domainus/bloodtype) (Contract 0.4)
- Rust toolchain (`cargo`, `rustc`), `protoc`, `cmake`, and a C/C++ compiler (`clang` or `gcc`) to build the `presage` helper

## Install

```bash
git clone https://github.com/domainus/bloodtype-signal.git
cd bloodtype-signal
chmod +x install.sh
./install.sh
```

This builds `helper/` in release mode, installs `bloodtype-signal-helper` into `~/.local/bin/`, and loads `plugin/` into Blood Type via `bloodtype plugins save signal ./plugin`.

## First-Time Setup

1. Open Blood Type and run **Link Signal Device**.
2. Grant the requested plugin permissions (`process`, `notifications`, `menubar`, `apps.watch`, `bloodtype`) when Blood Type prompts.
3. Press **Generate QR Code** and scan it from **Signal → Settings → Linked Devices → Link New Device** on your phone.
4. Optional:
   - Bind a global hotkey for instant access:
     ```bash
     bloodtype hotkeys bind plugin:signal.inbox cmd+s
     ```
   - Enable the **Signal** widget in **Settings → Widgets**.
   - Add VIP contact names under **Settings → Extensions → Signal**.

## Architecture

```text
Blood Type (Wayland / KDE Plasma)
  └─ plugin/init.js + plugin/bridge.js   (Psychoscript, Contract 0.4)
       │  Process.Open (stdin/stdout line-JSON RPC + push events)
       ▼
  ~/.local/bin/bloodtype-signal-helper   (Rust + presage + libsignal)
       └─ ~/.local/share/bloodtype-signal/
            ├─ presage.db3               (local SQLite / optional SQLCipher)
            ├─ sidekick-state.json       (per-thread read watermarks)
            ├─ link-qr.png               (device linking QR code)
            └─ attachments/              (downloaded media previews)
```

### Helper CLI (also usable standalone)

```bash
bloodtype-signal-helper status
bloodtype-signal-helper link --ascii-qr --device-name "Blood Type (Bazzite)"
bloodtype-signal-helper daemon
```

## Notes on Signal Terms of Service

This project is an unofficial third-party client built on `presage` and `libsignal`. End-to-end encryption remains intact, but Signal does not officially support third-party clients and upstream protocol changes may occasionally require updating `presage`.

## License

AGPL-3.0-only (matching `presage`).
