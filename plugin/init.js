"use strict";

const plugin = require("@bloodtype/plugin");
const { createBridge } = require("./bridge");

const ICON_SIGNAL = { symbol: "message-circle" };
const ICON_GROUP = { symbol: "users" };
const ICON_VIP = { symbol: "star", tint: "magenta" };
const ICON_SEND = { symbol: "send" };
const ICON_QR = { symbol: "qr-code" };
const ICON_SEARCH = { symbol: "search" };
const ICON_SYNC = { symbol: "refresh-cw" };

const QUICK_REACTIONS = ["👍", "❤️", "😂", "🔥", "👀", "🎉"];

module.exports = plugin.defineLauncher((ctx) => {
    const Store = ctx.GetService("Store");
    const Preferences = ctx.GetService("Preferences");
    const Toast = ctx.GetService("Toast");
    const HUD = ctx.GetService("HUD");
    const Banner = ctx.GetService("Banner");
    const Notify = ctx.GetService("Notify");
    const MenuBar = ctx.GetService("MenuBar");
    const BloodType = ctx.GetService("BloodType");
    const Log = ctx.GetService("Log");

    // Persistent local cache so root search, widget, and views render instantly.
    let cachedThreads = Array.isArray(Store.Get("threads")) ? Store.Get("threads") : [];
    let cachedStatus = Store.Get("status") || { linked: false, total_unread: 0 };
    let vipIds = new Set(Array.isArray(Store.Get("vip_ids")) ? Store.Get("vip_ids") : []);
    let gameModeActive = false;
    let activeGameApp = "";
    let heldAlerts = [];
    let linkState = { status: "idle", url: "", png_path: "", error: "" };
    let activeInboxId = null;
    let lastInboxPropId = null;
    const threadDetailsCache = new Map();

    /* ==================== PREFERENCES ==================== */
    ctx.AddPreference({
        id: "helper_path",
        title: "Helper Binary",
        type: "text",
        description: "Path or command name for the Rust presage helper binary.",
        default: "bloodtype-signal-helper",
    });
    ctx.AddPreference({
        id: "device_name",
        title: "Linked Device Name",
        type: "text",
        description: "Name shown under Linked Devices in the Signal phone app.",
        default: "Blood Type (Bazzite)",
    });
    ctx.AddPreference({
        id: "vip_contacts",
        title: "VIP Contacts",
        type: "text",
        description: "Comma-separated contact or group names that break through Game Mode.",
        default: "",
    });
    ctx.AddPreference({
        id: "game_mode_quiet",
        title: "Bazzite Game Mode Quiet Filter",
        type: "checkbox",
        description: "Hold non-VIP message banners while a game is frontmost.",
        default: true,
    });
    ctx.AddPreference({
        id: "game_apps",
        title: "Game Apps (Keywords)",
        type: "text",
        description: "Comma-separated app names that activate Game Mode quiet filtering.",
        default: "steam,gamescope,lutris,heroic,retroarch,wine,proton",
    });
    ctx.AddPreference({
        id: "banner_alerts",
        title: "Floating Banner Alerts",
        type: "checkbox",
        description: "Show non-focus-stealing Blood Type banners for incoming Signal messages.",
        default: true,
    });
    ctx.AddPreference({
        id: "show_tray",
        title: "Plasma System Tray Icon",
        type: "checkbox",
        description: "Keep a Signal unread indicator and quick menu in the KDE system tray.",
        default: true,
    });

    /* ==================== HELPERS ==================== */
    function isVip(thread) {
        if (!thread) return false;
        if (vipIds.has(thread.id)) return true;
        const pref = String(Preferences.Get("vip_contacts") || "");
        if (!pref.trim()) return false;
        const wanted = pref
            .split(",")
            .map((s) => s.trim().toLowerCase())
            .filter(Boolean);
        const name = (thread.name || "").toLowerCase();
        return wanted.some((w) => name.includes(w));
    }

    function saveVipIds() {
        Store.Set("vip_ids", Array.from(vipIds));
    }

    function isGameAppName(name, bundleId) {
        const hay = (String(name || "") + " " + String(bundleId || "")).toLowerCase();
        if (!hay.trim()) return false;
        const list = String(Preferences.Get("game_apps") || "")
            .split(",")
            .map((s) => s.trim().toLowerCase())
            .filter(Boolean);
        return list.some((k) => hay.includes(k));
    }

    function formatClock(ms) {
        if (!ms) return "";
        const d = new Date(ms);
        const hh = String(d.getHours()).padStart(2, "0");
        const mm = String(d.getMinutes()).padStart(2, "0");
        return hh + ":" + mm;
    }

    function findThread(query) {
        const q = String(query || "").trim().toLowerCase();
        if (!q) return null;
        return (
            cachedThreads.find((t) => t.id.toLowerCase() === q) ||
            cachedThreads.find((t) => t.name.toLowerCase() === q) ||
            cachedThreads.find((t) => t.name.toLowerCase().startsWith(q)) ||
            cachedThreads.find((t) => t.name.toLowerCase().includes(q)) ||
            cachedThreads.find((t) => (t.phone || "").toLowerCase().includes(q)) ||
            null
        );
    }

    function totalUnreadCount() {
        return cachedThreads.reduce((acc, t) => acc + (t.unread || 0), 0);
    }

    function publishRootItems() {
        const items = cachedThreads.slice(0, 40).map((t) => {
            const parts = [];
            if (t.unread > 0) parts.push(t.unread + " unread");
            if (t.last_message) parts.push(t.last_message);
            return {
                id: t.id,
                title: t.name,
                subtitle: parts.join(" · ") || (t.is_group ? "Signal group" : "Signal chat"),
                keywords: ["signal", "sig", t.name.toLowerCase()],
                icon: isVip(t) ? ICON_VIP : t.is_group ? ICON_GROUP : ICON_SIGNAL,
                argument: "Quick message",
            };
        });

        ctx.AddItems({
            id: "threads",
            items,
            async run(itemId, argument) {
                const thread = cachedThreads.find((t) => t.id === itemId);
                if (argument && argument.trim()) {
                    try {
                        await bridge.request("send", {
                            thread_id: itemId,
                            body: argument.trim(),
                        });
                        await refreshThreads();
                        HUD.Show("Sent to " + (thread ? thread.name : "Signal"));
                        return { close: true };
                    } catch (err) {
                        Toast.Show({ style: "failure", title: "Send failed", message: String(err.message || err) });
                        return;
                    }
                }
                return { push: "inbox", props: { selectedThreadId: itemId } };
            },
        });
    }

    async function updateTray() {
        const show = Preferences.Get("show_tray") !== false;
        if (!show) {
            try {
                await MenuBar.Hide("signal-tray");
            } catch (_) {}
            return;
        }

        const unread = totalUnreadCount();
        const rows = [];
        if (!cachedStatus.linked) {
            rows.push({ type: "header", title: "Signal · Not Linked" });
            rows.push({ title: "Link Signal Device…", command: "link" });
        } else {
            const header = gameModeActive
                ? "Signal · Game Mode" + (heldAlerts.length ? " (" + heldAlerts.length + " held)" : "")
                : unread > 0
                ? "Signal · " + unread + " unread"
                : "Signal · All caught up";
            rows.push({ type: "header", title: header });

            const unreadThreads = cachedThreads.filter((t) => t.unread > 0).slice(0, 6);
            for (const t of unreadThreads) {
                rows.push({
                    title: t.name + " (" + t.unread + ")",
                    command: "inbox",
                    context: { selectedThreadId: t.id },
                });
            }
            if (unreadThreads.length > 0) rows.push({ type: "separator" });
            rows.push({ title: "Open Signal Inbox", command: "inbox" });
            rows.push({ title: "Search Messages…", command: "search" });
            rows.push({ title: "Sync Now", command: "sync-now" });
        }

        const title = unread > 0 ? String(unread) : "";
        const tooltip = !cachedStatus.linked
            ? "Signal (not linked)"
            : gameModeActive
            ? "Signal · Game Mode active (" + heldAlerts.length + " held)"
            : unread > 0
            ? "Signal · " + unread + " unread"
            : "Signal · Connected";

        try {
            await MenuBar.Show({
                id: "signal-tray",
                title,
                icon: { asset: "assets/signal-tray.png" },
                tooltip,
                rows,
            });
        } catch (err) {
            Log.Warn("MenuBar.Show failed: " + String(err));
        }
    }

    async function refreshThreads() {
        const status = await bridge.request("status");
        cachedStatus = status || { linked: false, total_unread: 0 };
        Store.Set("status", cachedStatus);

        if (cachedStatus.linked) {
            const data = await bridge.request("list_threads", { limit: 60 });
            cachedThreads = Array.isArray(data && data.threads) ? data.threads : [];
            Store.Set("threads", cachedThreads);
        } else {
            cachedThreads = [];
            Store.Set("threads", []);
        }

        publishRootItems();
        await updateTray();
        return cachedThreads;
    }

    async function handleIncomingMessage(ev) {
        // Update local thread cache immediately for snappy UI/widget updates.
        let thread = cachedThreads.find((t) => t.id === ev.thread_id);
        if (!thread) {
            thread = {
                id: ev.thread_id,
                name: ev.thread_name || ev.sender_name || "Signal",
                is_group: Boolean(ev.is_group),
                last_message: ev.body || "",
                last_timestamp: ev.timestamp || Date.now(),
                unread: ev.from_me ? 0 : 1,
            };
            cachedThreads.unshift(thread);
        } else {
            thread.last_message = ev.body || thread.last_message;
            thread.last_timestamp = ev.timestamp || Date.now();
            if (!ev.from_me) thread.unread = (thread.unread || 0) + 1;
            cachedThreads.sort((a, b) => (b.last_timestamp || 0) - (a.last_timestamp || 0));
        }
        Store.Set("threads", cachedThreads);
        publishRootItems();
        threadDetailsCache.delete(ev.thread_id);

        if (ev.from_me) {
            await updateTray();
            return;
        }

        const vip = isVip(thread);
        const quietEnabled = Preferences.Get("game_mode_quiet") !== false;
        if (gameModeActive && quietEnabled && !vip) {
            heldAlerts.push({
                thread_id: ev.thread_id,
                title: ev.is_group ? ev.thread_name + " · " + ev.sender_name : ev.sender_name,
                body: ev.body,
            });
            await updateTray();
            return;
        }

        await updateTray();

        const title = ev.is_group
            ? ev.thread_name + " (" + ev.sender_name + ")"
            : ev.sender_name || ev.thread_name;
        const body = ev.body || "[New message]";

        if (Preferences.Get("banner_alerts") !== false) {
            try {
                const picked = await Banner.Show({
                    id: "signal-msg-" + ev.thread_id,
                    title: (vip ? "★ " : "") + title,
                    message: body,
                    icon: ICON_SIGNAL,
                    timeout: 12,
                    actions: [
                        { id: "reply", title: "Reply" },
                        { id: "read", title: "Mark Read" },
                    ],
                });
                if (picked === "reply") {
                    await BloodType.Run("run", {
                        action: "plugin:signal.reply",
                        context: { threadId: ev.thread_id, threadName: thread.name },
                    });
                } else if (picked === "read") {
                    await bridge.request("mark_read", { thread_id: ev.thread_id });
                    thread.unread = 0;
                    Store.Set("threads", cachedThreads);
                    await updateTray();
                }
            } catch (err) {
                Log.Warn("Banner.Show failed, falling back to Notify: " + String(err));
                try {
                    await Notify.Show(title, body);
                } catch (_) {}
            }
        }
    }

    const bridge = createBridge(ctx, (ev) => {
        if (ev.event === "qr") {
            linkState = { status: "qr", url: ev.url || "", png_path: ev.png_path || "", error: "" };
        } else if (ev.event === "linked") {
            linkState = { status: "linked", url: "", png_path: "", error: "" };
            cachedStatus.linked = true;
            Store.Set("status", cachedStatus);
            refreshThreads().catch((err) => Log.Warn("post-link refresh failed: " + String(err)));
        } else if (ev.event === "sync_complete") {
            refreshThreads().catch((err) => Log.Warn("post-sync refresh failed: " + String(err)));
        } else if (ev.event === "message") {
            handleIncomingMessage(ev).catch((err) => Log.Warn("incoming msg failed: " + String(err)));
        } else if (ev.event === "reaction") {
            threadDetailsCache.delete(ev.thread_id);
        } else if (ev.event === "error") {
            Log.Warn("helper error: " + (ev.message || "unknown"));
        }
    });

    /* ==================== ROOT COMMANDS ==================== */
    ctx.AddCommand({
        id: "send",
        title: "Send Signal Message",
        subtitle: "Signal",
        icon: ICON_SEND,
        keywords: ["sig", "signal", "send", "text", "dm"],
        arguments: [
            { name: "to", placeholder: "Contact or group", required: true },
            { name: "message", placeholder: "Message", required: true },
        ],
        async run(props) {
            const to = (props.arguments.to || "").trim();
            const message = (props.arguments.message || "").trim();
            if (!to || !message) {
                Toast.Show({ style: "failure", title: "Recipient and message are required" });
                return;
            }
            try {
                if (cachedThreads.length === 0) await refreshThreads();
                const target = findThread(to);
                if (!target) {
                    Toast.Show({
                        style: "failure",
                        title: "No Signal chat matched '" + to + "'",
                        message: "Open Signal Inbox to check exact contact or group names.",
                    });
                    return;
                }
                await bridge.request("send", { thread_id: target.id, body: message });
                await refreshThreads();
                HUD.Show("Sent to " + target.name);
                return { close: true };
            } catch (err) {
                Toast.Show({ style: "failure", title: "Send failed", message: String(err.message || err) });
            }
        },
    });

    ctx.AddCommand({
        id: "sync-now",
        title: "Sync Signal Contacts & Messages",
        subtitle: "Signal",
        icon: ICON_SYNC,
        keywords: ["signal", "sync", "refresh"],
        async run() {
            try {
                await bridge.request("sync");
                await refreshThreads();
                HUD.Show("Signal synced (" + cachedThreads.length + " chats)");
                return { close: true };
            } catch (err) {
                Toast.Show({ style: "failure", title: "Sync failed", message: String(err.message || err) });
            }
        },
    });

    /* ==================== LIVE UNREAD WIDGET ==================== */
    ctx.AddWidget({
        id: "unread",
        title: "Signal",
        description: "Live unread Signal threads over Blood Type root search.",
        icon: ICON_SIGNAL,
        every: "30s",
        render() {
            if (!cachedStatus.linked) {
                return {
                    value: "Not linked",
                    subtitle: "Scan QR code to connect Bazzite as a linked device",
                    actions: [{ kind: "Push", view: "link", title: "Link Device", icon: ICON_QR }],
                };
            }
            const unread = totalUnreadCount();
            const unreadThreads = cachedThreads.filter((t) => t.unread > 0).slice(0, 3);
            if (unread === 0) {
                return {
                    value: "All caught up",
                    subtitle: cachedThreads.length + " Signal chats synced",
                    actions: [{ kind: "Push", view: "inbox", title: "Open Inbox", icon: ICON_SIGNAL }],
                };
            }
            return {
                title: gameModeActive ? "Signal · Game Mode" : "Signal",
                value: unread + " unread",
                lines: unreadThreads.map(
                    (t) => (isVip(t) ? "★ " : "") + t.name + " (" + t.unread + "): " + (t.last_message || "")
                ),
                date: unreadThreads[0] ? unreadThreads[0].last_timestamp : undefined,
                actions: [
                    { kind: "Push", view: "inbox", title: "Open Inbox", icon: ICON_SIGNAL },
                ],
            };
        },
    });

    /* ==================== VIEWS ==================== */
    function renderThreadMarkdown(thread, messages) {
        const lines = ["## " + thread.name, ""];
        if (!messages || messages.length === 0) {
            lines.push("_No messages cached in this thread yet._");
            return lines.join("\n");
        }
        const recent = messages.slice(-18);
        for (const m of recent) {
            const who = m.from_me ? "**You**" : "**" + (m.sender_name || "Contact") + "**";
            const time = formatClock(m.timestamp);
            const rxn =
                m.reactions && m.reactions.length
                    ? "  " + m.reactions.map((r) => "`" + r.emoji + (r.count > 1 ? " " + r.count : "") + "`").join(" ")
                    : "";
            if (m.quote) {
                lines.push("> " + m.quote.replace(/\n/g, " "));
            }
            lines.push(who + " · `" + time + "`" + rxn);
            lines.push(m.body || "");
            if (m.attachments && m.attachments.length) {
                for (const att of m.attachments) {
                    if (att.is_image) {
                        lines.push("");
                        lines.push("![image](file:" + att.path + "?w=280&h=180)");
                    } else {
                        lines.push("📎 `" + (att.file_name || att.path) + "`");
                    }
                }
            }
            lines.push("");
        }
        return lines.join("\n");
    }

    async function loadDetailFor(threadId) {
        if (!threadId || !cachedStatus.linked) return null;
        try {
            const res = await bridge.request("get_messages", { thread_id: threadId, limit: 25 });
            if (res && Array.isArray(res.messages)) {
                threadDetailsCache.set(threadId, res.messages);
                return res.messages;
            }
        } catch (err) {
            Log.Warn("get_messages failed: " + String(err));
        }
        return threadDetailsCache.get(threadId) || null;
    }

    ctx.AddView({
        id: "inbox",
        title: "Signal Inbox",
        subtitle: "Signal",
        icon: ICON_SIGNAL,
        keywords: ["signal", "chat", "messages", "inbox", "sig"],
        async render(props, _query, filter) {
            let loadErr = "";
            if (cachedThreads.length === 0 || !bridge.isRunning()) {
                try {
                    await refreshThreads();
                } catch (err) {
                    loadErr = String(err.message || err);
                }
            }

            if (!cachedStatus.linked) {
                return {
                    kind: "list",
                    placeholder: "Signal is not linked yet",
                    emptyView: {
                        icon: ICON_QR,
                        title: loadErr ? "Signal Helper Unavailable" : "Link Signal to Blood Type",
                        description:
                            loadErr ||
                            "Link this Bazzite desktop as a secondary Signal device with a QR code. Zero containers or Electron required.",
                        actions: [
                            { kind: "Push", view: "link", title: "Link Signal Device", icon: ICON_QR },
                        ],
                    },
                };
            }

            const mode = filter || "all";
            let rows = cachedThreads.filter((t) => {
                if (mode === "unread") return (t.unread || 0) > 0;
                if (mode === "vip") return isVip(t);
                if (mode === "groups") return Boolean(t.is_group);
                return true;
            });

            const propId = props && props.selectedThreadId ? props.selectedThreadId : null;
            if (propId && propId !== lastInboxPropId) {
                lastInboxPropId = propId;
                activeInboxId = propId;
            }
            const activeExists = activeInboxId && rows.some((r) => r.id === activeInboxId);
            const selectedId = activeExists ? activeInboxId : rows[0] ? rows[0].id : null;
            activeInboxId = selectedId;

            // Preload details for the selected thread and top visible threads so arrow navigation stays instant.
            const toWarm = [];
            if (selectedId && !threadDetailsCache.has(selectedId)) toWarm.push(selectedId);
            for (let i = 0; i < Math.min(rows.length, 6); i++) {
                if (!threadDetailsCache.has(rows[i].id) && toWarm.indexOf(rows[i].id) === -1) {
                    toWarm.push(rows[i].id);
                }
            }
            if (toWarm.length > 0) {
                await Promise.all(toWarm.map((id) => loadDetailFor(id)));
            }

            const items = rows.map((t) => {
                const vip = isVip(t);
                const msgs = threadDetailsCache.get(t.id) || [];
                const lastMsg = msgs.length ? msgs[msgs.length - 1] : null;
                const accessories = [];
                if (vip) accessories.push({ tag: "VIP", color: "magenta" });
                if (t.unread > 0) accessories.push({ tag: String(t.unread), color: "blue" });
                if (t.last_timestamp) accessories.push({ date: t.last_timestamp });

                const reactActions = QUICK_REACTIONS.map((emoji) => ({
                    id: "react:" + emoji,
                    title: "React " + emoji,
                }));

                const metadata = [
                    { title: "Type", text: t.is_group ? "Group (" + (t.member_count || "?") + ")" : "Direct Message" },
                    { title: "VIP Breakthrough", text: vip ? "Enabled" : "Off", color: vip ? "magenta" : "secondaryText" },
                    { title: "Unread", text: String(t.unread || 0), color: t.unread > 0 ? "blue" : "secondaryText" },
                ];
                if (t.phone) metadata.push({ title: "Phone", text: t.phone });

                const actions = [
                    {
                        kind: "Push",
                        view: "reply",
                        title: "Reply…",
                        icon: ICON_SEND,
                        props: { threadId: t.id, threadName: t.name },
                    },
                    {
                        kind: "Submenu",
                        title: "Quick React",
                        icon: "👍",
                        actions: reactActions,
                    },
                    { id: "mark-read", title: "Mark Read", icon: { symbol: "check" }, shortcut: "cmd+m" },
                    {
                        id: "toggle-vip",
                        title: vip ? "Remove VIP" : "Mark as VIP (Game Mode)",
                        icon: ICON_VIP,
                    },
                ];
                if (lastMsg && lastMsg.body) {
                    actions.push({
                        kind: "Copy",
                        title: "Copy Last Message",
                        content: lastMsg.body,
                        shortcut: "cmd+c",
                    });
                }
                actions.push({
                    section: "Signal",
                    actions: [
                        { kind: "Push", view: "search", title: "Search All Messages…", icon: ICON_SEARCH, shortcut: "cmd+f" },
                        { id: "refresh", title: "Sync Now", icon: ICON_SYNC, shortcut: "cmd+r" },
                        { kind: "Push", view: "link", title: "Device Link Status", icon: ICON_QR },
                    ],
                });

                return {
                    id: t.id,
                    title: t.name,
                    subtitle: t.last_message || "",
                    keywords: [t.name, t.phone || ""].filter(Boolean),
                    icon: vip ? ICON_VIP : t.is_group ? ICON_GROUP : ICON_SIGNAL,
                    accessories,
                    detail: renderThreadMarkdown(t, msgs),
                    metadata,
                    actions,
                };
            });

            const selectedThread = rows.find((r) => r.id === selectedId) || rows[0] || null;
            return {
                kind: "list",
                placeholder: "Filter Signal chats…",
                selectedItemId: selectedId || undefined,
                composer: selectedThread
                    ? {
                          placeholder: "Message " + selectedThread.name + "… (Tab to reply, Enter to send)",
                          submitTitle: "Send",
                      }
                    : undefined,
                dropdown: {
                    tooltip: "Filter Chats",
                    storeValue: true,
                    items: [
                        { title: "All Chats", value: "all" },
                        { title: "Unread Only", value: "unread" },
                        { title: "VIP Only", value: "vip" },
                        { title: "Groups", value: "groups" },
                    ],
                },
                items,
                emptyView: {
                    icon: ICON_SIGNAL,
                    title: mode === "unread" ? "All caught up" : "No Signal chats match",
                    description: "Press Sync Now to refresh contacts and groups from Signal.",
                    actions: [{ id: "refresh", title: "Sync Now", icon: ICON_SYNC }],
                },
            };
        },
        async onSelectionChange(itemId) {
            if (!itemId) return;
            activeInboxId = itemId;
            if (threadDetailsCache.has(itemId)) return;
            await loadDetailFor(itemId);
            return { reload: true };
        },
        async onCompose(text, itemId) {
            const body = String(text || "").trim();
            const targetId = itemId || activeInboxId;
            if (!body || !targetId) return;
            const thread = cachedThreads.find((t) => t.id === targetId);
            try {
                await bridge.request("send", { thread_id: targetId, body });
                threadDetailsCache.delete(targetId);
                await Promise.all([refreshThreads(), loadDetailFor(targetId)]);
                Toast.Show("Sent to " + (thread ? thread.name : "Signal"));
                return { reload: true };
            } catch (err) {
                Toast.Show({ style: "failure", title: "Send failed", message: String(err.message || err) });
            }
        },
        async onAction(actionId, itemId) {
            if (actionId === "refresh") {
                try {
                    await bridge.request("sync");
                    await refreshThreads();
                    Toast.Show("Signal synced");
                } catch (err) {
                    Toast.Show({ style: "failure", title: "Sync failed", message: String(err.message || err) });
                }
                return { reload: true };
            }
            if (!itemId) return;
            const thread = cachedThreads.find((t) => t.id === itemId);

            if (actionId === "mark-read") {
                await bridge.request("mark_read", { thread_id: itemId });
                if (thread) thread.unread = 0;
                Store.Set("threads", cachedThreads);
                await updateTray();
                Toast.Show("Marked read");
                return { reload: true };
            }

            if (actionId === "toggle-vip") {
                if (vipIds.has(itemId)) vipIds.delete(itemId);
                else vipIds.add(itemId);
                saveVipIds();
                publishRootItems();
                Toast.Show(vipIds.has(itemId) ? "Added to VIP" : "Removed from VIP");
                return { reload: true };
            }

            if (actionId.startsWith("react:")) {
                const emoji = actionId.slice("react:".length);
                const msgs = (await loadDetailFor(itemId)) || [];
                const target = msgs.length ? msgs[msgs.length - 1] : null;
                if (!target) {
                    Toast.Show({ style: "failure", title: "No message to react to" });
                    return;
                }
                try {
                    await bridge.request("react", {
                        thread_id: itemId,
                        target_author: target.sender_id,
                        target_timestamp: target.timestamp,
                        emoji,
                    });
                    HUD.Show("Reacted " + emoji);
                    await loadDetailFor(itemId);
                    return { reload: true };
                } catch (err) {
                    Toast.Show({ style: "failure", title: "Reaction failed", message: String(err.message || err) });
                }
            }
        },
    });

    /* ==================== REPLY FORM VIEW ==================== */
    let replyError = "";
    ctx.AddView({
        id: "reply",
        title: "Reply on Signal",
        hidden: true,
        async render(props) {
            const threadId = props && (props.threadId || (props.context && props.context.threadId));
            const thread = cachedThreads.find((t) => t.id === threadId);
            const name = (props && props.threadName) || (thread && thread.name) || "Signal";
            const msgs = threadId ? (await loadDetailFor(threadId)) || [] : [];
            const contextLines = msgs
                .slice(-3)
                .map((m) => (m.from_me ? "You" : m.sender_name) + ": " + m.body)
                .join("\n");

            return {
                kind: "form",
                title: "Reply to " + name,
                drafts: true,
                fields: [
                    {
                        id: "ctx",
                        type: "description",
                        title: "Recent",
                        text: contextLines || "No recent messages cached.",
                    },
                    {
                        id: "message",
                        type: "textarea",
                        title: "Message",
                        placeholder: "Write your Signal reply…",
                        autoFocus: true,
                        error: replyError || undefined,
                    },
                    {
                        id: "attachment",
                        type: "file",
                        title: "Attachment",
                        info: "Optional file or Spectacle screenshot to attach.",
                    },
                ],
                actions: [{ id: "send-reply", title: "Send Reply", icon: ICON_SEND }],
            };
        },
        async onSubmit(values, props) {
            const threadId = props && (props.threadId || (props.context && props.context.threadId));
            const body = String(values.message || "").trim();
            const files = Array.isArray(values.attachment) ? values.attachment : [];
            const attachment = files.length ? files[0] : undefined;

            if (!body && !attachment) {
                replyError = "Write a message or attach a file.";
                return { reload: true };
            }
            replyError = "";

            try {
                await bridge.request("send", { thread_id: threadId, body, attachment });
                threadDetailsCache.delete(threadId);
                await refreshThreads();
                HUD.Show("Sent");
                return { pop: true };
            } catch (err) {
                replyError = String(err.message || err);
                return { reload: true };
            }
        },
    });

    /* ==================== FULL-HISTORY SEARCH VIEW ==================== */
    ctx.AddView({
        id: "search",
        title: "Search Signal Messages",
        subtitle: "Signal",
        icon: ICON_SEARCH,
        keywords: ["signal", "find", "search", "history"],
        searchable: true,
        throttle: true,
        async render(_props, query) {
            const q = String(query || "").trim();
            if (!cachedStatus.linked) {
                return {
                    kind: "list",
                    placeholder: "Link Signal first to search messages…",
                    emptyView: {
                        icon: ICON_QR,
                        title: "Signal Not Linked",
                        actions: [{ kind: "Push", view: "link", title: "Link Device", icon: ICON_QR }],
                    },
                };
            }
            if (!q) {
                return {
                    kind: "list",
                    placeholder: "Search local Signal history…",
                    emptyView: {
                        icon: ICON_SEARCH,
                        title: "Search Local History",
                        description: "Type keywords to search decrypted messages stored locally in presage SQLite.",
                    },
                };
            }

            let hits = [];
            try {
                const res = await bridge.request("search", { query: q, limit: 30 });
                hits = Array.isArray(res && res.hits) ? res.hits : [];
            } catch (err) {
                return {
                    kind: "list",
                    placeholder: "Search local Signal history…",
                    emptyView: { icon: ICON_SEARCH, title: "Search Error", description: String(err.message || err) },
                };
            }

            return {
                kind: "list",
                placeholder: "Search local Signal history…",
                items: hits.map((h, i) => ({
                    id: h.thread_id + ":" + h.timestamp + ":" + i,
                    title: h.thread_name,
                    subtitle: h.sender_name + ": " + h.body,
                    icon: ICON_SIGNAL,
                    accessories: [{ date: h.timestamp }],
                    detail: "**" + h.sender_name + "** in **" + h.thread_name + "**\n\n" + h.body,
                    actions: [
                        {
                            kind: "Push",
                            view: "inbox",
                            title: "Open Thread",
                            icon: ICON_SIGNAL,
                            props: { selectedThreadId: h.thread_id },
                        },
                        { kind: "Copy", title: "Copy Message", content: h.body, shortcut: "cmd+c" },
                    ],
                })),
                emptyView: {
                    icon: ICON_SEARCH,
                    title: "No Matches",
                    description: 'No local Signal messages matched "' + q + '".',
                },
            };
        },
    });

    /* ==================== QR DEVICE LINKING VIEW ==================== */
    ctx.AddView({
        id: "link",
        title: "Link Signal Device",
        subtitle: "Signal",
        icon: ICON_QR,
        keywords: ["signal", "qr", "link", "pair", "setup"],
        async render() {
            let status = cachedStatus;
            try {
                status = await bridge.request("status");
                cachedStatus = status;
                Store.Set("status", status);
            } catch (err) {
                return {
                    kind: "detail",
                    title: "Link Signal Device",
                    markdown:
                        "## Helper Binary Not Reachable\n\n" +
                        "Could not start `" +
                        String(Preferences.Get("helper_path") || "bloodtype-signal-helper") +
                        "`.\n\n" +
                        "**Error:** `" +
                        String(err.message || err) +
                        "`\n\n" +
                        "Install `bloodtype-signal-helper` into `~/.local/bin/` and press **Retry**.",
                    actions: [{ id: "retry", title: "Retry", icon: ICON_SYNC }],
                };
            }

            if (status.linked) {
                return {
                    kind: "detail",
                    title: "Signal Linked",
                    markdown:
                        "## Signal Is Linked\n\n" +
                        "This desktop is linked and syncing via the local Rust `presage` helper.\n\n" +
                        "- **Contacts:** " + (status.contacts || 0) + "\n" +
                        "- **Groups:** " + (status.groups || 0) + "\n" +
                        "- **Database:** `" + (status.db_path || "") + "`",
                    metadata: [
                        { title: "Status", text: "Connected", color: "green" },
                        { title: "Phone", text: status.phone || "—" },
                        { title: "ACI", text: status.aci || "—" },
                    ],
                    actions: [
                        { kind: "Push", view: "inbox", title: "Open Signal Inbox", icon: ICON_SIGNAL },
                        { id: "unlink", title: "Unlink This Device", style: "destructive" },
                    ],
                };
            }

            if (linkState.status === "qr" && linkState.png_path) {
                return {
                    kind: "detail",
                    title: "Scan QR Code in Signal",
                    markdown:
                        "## Scan With Signal on Your Phone\n\n" +
                        "Open **Signal → Settings → Linked Devices → Link New Device** and scan:\n\n" +
                        "![Signal Link QR](file:" + linkState.png_path + "?w=240&h=240)\n\n" +
                        "Press **Refresh Status** after scanning if this screen does not update automatically.",
                    actions: [
                        { id: "retry", title: "Refresh Status", icon: ICON_SYNC },
                        { id: "start-link", title: "Regenerate QR Code", icon: ICON_QR },
                        { kind: "Copy", title: "Copy Provisioning URI", content: linkState.url },
                    ],
                };
            }

            const errBlock = linkState.error ? "\n\n**Last error:** `" + linkState.error + "`" : "";
            return {
                kind: "detail",
                title: "Link Signal Device",
                markdown:
                    "## Pair Blood Type as a Linked Device\n\n" +
                    "Press **Generate QR Code** to create a Signal linking QR code inside Blood Type.\n\n" +
                    "End-to-end encryption keys stay local in `~/.local/share/bloodtype-signal/presage.db3`." +
                    errBlock,
                actions: [{ id: "start-link", title: "Generate QR Code", icon: ICON_QR }],
            };
        },
        async onAction(actionId) {
            if (actionId === "start-link") {
                linkState = { status: "waiting", url: "", png_path: "", error: "" };
                const deviceName = String(Preferences.Get("device_name") || "Blood Type (Bazzite)");
                try {
                    const res = await bridge.request("link", { device_name: deviceName }, 15000);
                    if (res && res.png_path) {
                        linkState = {
                            status: "qr",
                            url: res.url || "",
                            png_path: res.png_path,
                            error: "",
                        };
                    } else {
                        linkState = { status: "error", url: "", png_path: "", error: "Helper returned no QR path" };
                    }
                } catch (err) {
                    linkState = { status: "error", url: "", png_path: "", error: String(err.message || err) };
                    Toast.Show({ style: "failure", title: "QR generation failed", message: linkState.error });
                }
                return { reload: true };
            }
            if (actionId === "unlink") {
                try {
                    await bridge.request("unlink");
                    cachedStatus = { linked: false, total_unread: 0 };
                    cachedThreads = [];
                    Store.Set("status", cachedStatus);
                    Store.Set("threads", []);
                    publishRootItems();
                    await updateTray();
                    Toast.Show("Unlinked this device from Signal");
                } catch (err) {
                    Toast.Show({ style: "failure", title: "Unlink failed", message: String(err.message || err) });
                }
                return { reload: true };
            }
            return { reload: true };
        },
    });

    /* ==================== QUICK AI TOOLS (@signal) ==================== */
    ctx.AddTool({
        id: "list_unread",
        title: "List Unread Signal Messages",
        description: "Returns unread Signal conversations and their latest message previews.",
        instructions:
            "Use Signal tools when the user asks about their Signal chats or wants to send a Signal message. Always read thread context before summarizing, and never send a message unless the user asked to.",
        async run() {
            if (!cachedStatus.linked) await refreshThreads();
            return {
                linked: Boolean(cachedStatus.linked),
                total_unread: totalUnreadCount(),
                unread_threads: cachedThreads
                    .filter((t) => t.unread > 0)
                    .map((t) => ({
                        id: t.id,
                        name: t.name,
                        unread: t.unread,
                        vip: isVip(t),
                        last_message: t.last_message,
                        last_timestamp: t.last_timestamp,
                    })),
            };
        },
    });

    ctx.AddTool({
        id: "read_thread",
        title: "Read Signal Thread",
        description: "Reads recent decrypted messages from a Signal contact or group by name or thread ID.",
        input: {
            type: "object",
            properties: {
                chat: { type: "string", description: "Contact name, group name, or thread_id" },
                limit: { type: "number", description: "Max messages to return (default 15)" },
            },
            required: ["chat"],
        },
        async run(input) {
            if (cachedThreads.length === 0) await refreshThreads();
            const target = findThread(input && input.chat);
            if (!target) {
                return { error: "No matching Signal chat found", available: cachedThreads.slice(0, 15).map((t) => t.name) };
            }
            const limit = Math.min(40, Math.max(1, Number((input && input.limit) || 15)));
            const res = await bridge.request("get_messages", { thread_id: target.id, limit });
            return res;
        },
    });

    ctx.AddTool({
        id: "send_message",
        title: "Send Signal Message",
        description: "Sends a Signal message to a contact or group after user confirmation.",
        input: {
            type: "object",
            properties: {
                to: { type: "string", description: "Recipient contact name, group name, or thread_id" },
                message: { type: "string", description: "Exact message body to send" },
            },
            required: ["to", "message"],
        },
        async confirm(input) {
            if (cachedThreads.length === 0) {
                try {
                    await refreshThreads();
                } catch (_) {}
            }
            const target = findThread(input && input.to);
            return {
                message: "Send Signal message?",
                info: [
                    { name: "To", value: target ? target.name : String((input && input.to) || "") },
                    { name: "Message", value: String((input && input.message) || "") },
                ],
            };
        },
        async run(input) {
            const target = findThread(input && input.to);
            if (!target) throw new Error("No Signal chat matched '" + String((input && input.to) || "") + "'");
            const body = String((input && input.message) || "").trim();
            if (!body) throw new Error("Message body is empty");
            const res = await bridge.request("send", { thread_id: target.id, body });
            await refreshThreads();
            return { sent: true, to: target.name, timestamp: res && res.timestamp };
        },
    });

    /* ==================== BACKGROUND TASKS ==================== */
    ctx.AddBackgroundTask({
        id: "sync",
        on: ["start", "wake", "network", "preferences", { every: "5m" }],
        async run(event) {
            if (event.on === "network" && event.online === false) return;
            try {
                await bridge.ensureStarted();
                await refreshThreads();
            } catch (err) {
                Log.Warn("Signal background sync error: " + String(err));
            }
        },
    });

    ctx.AddBackgroundTask({
        id: "game-watch",
        on: { app: "activated" },
        async run(event) {
            const isGame = isGameAppName(event.name, event.bundleId);
            const wasGame = gameModeActive;
            gameModeActive = isGame;
            activeGameApp = isGame ? String(event.name || "") : "";

            if (wasGame !== isGame) {
                await updateTray();
                if (!isGame && heldAlerts.length > 0 && Preferences.Get("banner_alerts") !== false) {
                    const count = heldAlerts.length;
                    const summary = heldAlerts
                        .slice(-3)
                        .map((h) => h.title + ": " + h.body)
                        .join(" · ");
                    heldAlerts = [];
                    try {
                        const picked = await Banner.Show({
                            id: "signal-held-summary",
                            title: "Signal · " + count + " held during " + (activeGameApp || "Game Mode"),
                            message: summary,
                            icon: ICON_SIGNAL,
                            timeout: 10,
                            actions: [{ id: "open", title: "Open Inbox" }],
                        });
                        if (picked === "open") {
                            await BloodType.Run("run", { action: "plugin:signal.inbox" });
                        }
                    } catch (_) {}
                }
            }
        },
    });

    // Seed root items from cached threads immediately at load time.
    publishRootItems();
});
