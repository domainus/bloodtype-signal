"use strict";

// Signal in Blood Type. `bridge` talks to the helper, `chats` keeps what it said, `alerts` decides
// when to notify, `views` draws; this file puts them together and adds what lives in root search,
// the tray, the widget and Quick AI.

const plugin = require("@bloodtype/plugin");
const { createBridge } = require("./bridge");
const { createChats } = require("./chats");
const { createAlerts } = require("./alerts");
const { addViews, face, lastLine } = require("./views");

const SIGNAL = { symbol: "message-circle" };

module.exports = plugin.defineLauncher((ctx) => {
    const Preferences = ctx.GetService("Preferences");
    const Toast = ctx.GetService("Toast");
    const HUD = ctx.GetService("HUD");
    const MenuBar = ctx.GetService("MenuBar");
    const Log = ctx.GetService("Log");
    const why = (err) => String((err && err.message) || err);
    const quietly = (what, work) => Promise.resolve(work).catch((err) => Log.Warn(what + ": " + why(err)));

    /* ---------- Settings ---------- */

    ctx.AddPreference({ id: "banner_alerts", title: "Notifications", type: "checkbox", description: "Notify me about new messages. Mute single chats from their actions.", default: true });
    ctx.AddPreference({ id: "show_previews", title: "Show Previews", type: "checkbox", description: "Show what a message says in its notification.", default: true });
    ctx.AddPreference({ id: "show_tray", title: "Show in System Tray", type: "checkbox", description: "Unread chats, one click away.", default: true });
    ctx.AddPreference({ id: "game_mode_quiet", title: "Quiet While Playing", type: "checkbox", description: "Hold notifications while a game is in front, and sum them up afterwards.", default: true });
    ctx.AddPreference({ id: "game_apps", title: "Games", type: "text", description: "Apps that count as games, with commas between them.", default: "steam,gamescope,lutris,heroic,retroarch,wine,proton" });
    ctx.AddPreference({ id: "vip_contacts", title: "VIPs", type: "text", description: "Names that always get through, with commas between them.", default: "" });
    ctx.AddPreference({ id: "device_name", title: "Device Name", type: "text", description: "What your phone calls this computer under Linked Devices.", default: "Blood Type" });
    ctx.AddPreference({ id: "helper_path", title: "Helper Program", type: "text", description: "The program that talks to Signal: its name or path.", default: "bloodtype-signal-helper" });

    /* ---------- The parts ---------- */

    let ui = null;
    const bridge = createBridge(ctx, (ev) => quietly(ev.event, handle(ev)));
    const chats = createChats(ctx, bridge, () => {
        publish();
        void tray();
        if (ui) ui.changed();
    });
    const alerts = createAlerts(ctx, bridge, chats, (id) => ui.isReading(id));
    ui = addViews(ctx, bridge, chats);

    let restart = 5000;

    async function handle(ev) {
        switch (ev.event) {
            case "message":
            case "reaction":
                await Promise.all([chats.refresh(), chats.stale(ev.thread_id)]);
                if (ui) ui.changed();
                await (ev.event === "message" ? alerts.message(ev) : alerts.reaction(ev));
                return tray();
            case "changed":
                await Promise.all([chats.refresh(), chats.stale(ev.thread_id)]);
                return ui.changed();
            case "read":
                return chats.read(ev.thread_id, ev.unread);
            case "sync_complete":
                await chats.refresh();
                return alerts.caughtUp();
            case "connection":
                restart = 5000;
                if (ev.state === "unlinked") await chats.refresh();
                else chats.note({ connection: ev.state });
                return ui.changed();
            case "linked":
                ui.linked();
                await chats.refresh();
                return ui.linked();
            case "link_failed":
                return ui.linkFailed(ev.message);
            case "notification_action":
                return alerts.answered(ev);
            case "exited":
                // Messages stop arriving without it, so it comes back by itself, less and less eagerly.
                setTimeout(() => quietly("restart", chats.refresh()), restart);
                restart = Math.min(restart * 2, 300000);
                return;
            case "error":
                Log.Warn(ev.message);
        }
    }

    /* ---------- Root search ---------- */

    let published = "";
    function publish() {
        const items = chats
            .all()
            .filter((t) => t.last_timestamp)
            .slice(0, 40)
            .map((t) => ({
                id: t.id,
                title: t.name,
                subtitle: t.unread ? t.unread + " new" : "Signal",
                keywords: ["signal", "sig"],
                icon: face(t),
                argument: "Message",
            }));
        const now = JSON.stringify(items);
        if (now === published) return;
        published = now;
        ctx.AddItems({
            id: "threads",
            items,
            run: (id, text) => (text && text.trim() ? deliver(chats.find(id), text.trim()) : { push: "inbox", props: { selectedThreadId: id } }),
        });
    }

    async function deliver(thread, text) {
        Toast.Show({ style: "animated", title: "Sending…" });
        try {
            if (!thread) throw new Error("This chat is gone");
            await chats.send(thread.id, text);
        } catch (err) {
            Toast.Show({ style: "failure", title: "Not Delivered", message: why(err) });
            return;
        }
        HUD.Show("Sent to " + thread.name);
        return { close: true };
    }

    const known = async () => {
        if (!chats.all().length) await chats.refresh();
        if (!chats.status().linked) throw new Error("Signal isn’t linked yet");
    };

    ctx.AddCommand({
        id: "send",
        title: "Send Signal Message",
        subtitle: "Signal",
        icon: { symbol: "send" },
        keywords: ["sig", "text", "dm"],
        arguments: [
            { name: "to", placeholder: "To", required: true },
            { name: "message", placeholder: "Message", required: true },
        ],
        async run(props) {
            try {
                await known();
                return await deliver(chats.resolve(props.arguments.to), String(props.arguments.message).trim());
            } catch (err) {
                Toast.Show({ style: "failure", title: why(err) });
            }
        },
    });

    ctx.AddCommand({
        id: "sync-now",
        title: "Sync Signal Contacts",
        subtitle: "Signal",
        icon: { symbol: "refresh-cw" },
        keywords: ["refresh"],
        async run() {
            Toast.Show({ style: "animated", title: "Syncing…" });
            try {
                await known();
                await bridge.request("sync", {}, 60000);
                await chats.refresh();
                HUD.Show("Signal Is Up to Date");
                return { close: true };
            } catch (err) {
                Toast.Show({ style: "failure", title: "Couldn’t Sync", message: why(err) });
            }
        },
    });

    /* ---------- Tray and widget ---------- */

    const total = () => chats.unread().reduce((sum, t) => sum + t.unread, 0);

    let trayed = "";
    async function tray() {
        const linked = chats.status().linked;
        const unread = chats.unread();
        const rows = linked
            ? [
                  { type: "header", title: alerts.game() ? "Quiet While Playing" : unread.length ? "Unread" : "All Caught Up" },
                  ...unread.slice(0, 8).map((t) => ({ title: t.name + "  " + t.unread, command: "inbox", context: { selectedThreadId: t.id } })),
                  { type: "separator" },
                  { title: "Open Chats", command: "inbox" },
                  { title: "Search Messages…", command: "search" },
              ]
            : [{ title: "Link Signal…", command: "link" }];
        const held = alerts.held();
        const tooltip = !linked ? "Signal isn’t linked" : held ? held + " held while playing" : unread.length ? total() + " unread" : "No unread messages";
        const item = Preferences.Get("show_tray") === false ? null : { id: "signal-tray", title: "Signal", icon: { asset: "assets/signal-tray.png" }, tooltip, rows };
        const now = JSON.stringify(item);
        if (now === trayed) return;
        trayed = now;
        await quietly("tray", item ? MenuBar.Show(item) : MenuBar.Hide("signal-tray"));
    }

    ctx.AddWidget({
        id: "unread",
        title: "Signal",
        description: "Unread messages, over root search.",
        icon: SIGNAL,
        every: "10s",
        render() {
            const open = { kind: "Push", view: "inbox", title: "Open Chats", icon: SIGNAL };
            if (!chats.status().linked) return { value: "Not Linked", actions: [{ kind: "Push", view: "link", title: "Link This Computer", icon: { symbol: "qr-code" } }] };
            const unread = chats.unread();
            if (!unread.length) return { value: "All Caught Up", actions: [open] };
            const [first] = unread;
            const actions = [Object.assign(open, unread.length === 1 ? { props: { selectedThreadId: first.id } } : {})];
            if (unread.length === 1) return { value: first.name, subtitle: lastLine(first), date: first.last_timestamp, actions };
            return { title: total() + " Unread", lines: unread.slice(0, 3).map((t) => t.name + ": " + lastLine(t)), date: first.last_timestamp, actions };
        },
    });

    /* ---------- Quick AI (@signal) ---------- */

    ctx.AddTool({
        id: "list_unread",
        title: "List Unread Signal Messages",
        description: "Returns the Signal chats with unread messages and the newest message of each.",
        instructions: "Use the Signal tools when the user asks about their Signal chats or wants to send a Signal message. Read a chat before summarising it. Never send a message the user didn't ask for.",
        async run() {
            await known();
            return { unread: chats.unread().map((t) => ({ id: t.id, name: t.name, unread: t.unread, last_message: lastLine(t), last_timestamp: t.last_timestamp })) };
        },
    });

    ctx.AddTool({
        id: "read_thread",
        title: "Read Signal Chat",
        description: "Reads the newest messages of a Signal chat, found by the person's or group's name.",
        input: {
            type: "object",
            properties: {
                chat: { type: "string", description: "A person's or group's name, or a chat id" },
                limit: { type: "number", description: "How many messages (default 15, at most 40)" },
            },
            required: ["chat"],
        },
        async run(input) {
            await known();
            const thread = chats.resolve(input.chat);
            const limit = Math.min(40, Math.max(1, Number(input.limit) || 15));
            const { messages } = await bridge.request("get_messages", { thread_id: thread.id, limit });
            return { chat: thread.name, messages: messages.map((m) => ({ from: m.from_me ? "me" : m.sender_name, text: m.preview, timestamp: m.timestamp })) };
        },
    });

    ctx.AddTool({
        id: "send_message",
        title: "Send Signal Message",
        description: "Sends a Signal message to one person or group, once the user confirms it.",
        input: {
            type: "object",
            properties: {
                to: { type: "string", description: "The person's or group's name, or a chat id" },
                message: { type: "string", description: "The message, exactly as it is to be sent" },
            },
            required: ["to", "message"],
        },
        async confirm(input) {
            await known();
            return { message: "Send this message?", info: [{ name: "To", value: chats.resolve(input.to).name }, { name: "Message", value: String(input.message) }] };
        },
        async run(input) {
            await known();
            const thread = chats.resolve(input.to);
            const text = String(input.message).trim();
            if (!text) throw new Error("The message is empty");
            await chats.send(thread.id, text);
            return { sent: true, to: thread.name };
        },
    });

    /* ---------- In the background ---------- */

    ctx.AddBackgroundTask({
        id: "sync",
        on: ["start", "wake", "network", "preferences", { every: "5m" }],
        async run(event) {
            if (event.on === "network" && event.online === false) return;
            if (bridge.isOutdated()) await bridge.stop();
            await quietly("sync", chats.refresh());
            await tray();
        },
    });

    ctx.AddBackgroundTask({
        id: "game-watch",
        on: { app: "activated" },
        async run(event) {
            const app = (String(event.name || "") + " " + String(event.bundleId || "")).toLowerCase();
            const games = String(Preferences.Get("game_apps") || "").split(",").map((g) => g.trim().toLowerCase()).filter(Boolean);
            await alerts.playing(games.some((g) => app.includes(g)) ? String(event.name || "a game") : "");
            await tray();
        },
    });

    publish();
});
