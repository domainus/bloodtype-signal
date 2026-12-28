"use strict";

// What the user sees: the inbox, sending files, searching, and linking.

const SIGNAL = { symbol: "message-circle" };
const LINK = { symbol: "qr-code" };
const FIND = { symbol: "search" };
const SYNC = { symbol: "refresh-cw" };

const TINTS = ["#5e8bff", "#e8833a", "#3aa76d", "#a06ee0", "#d9598c", "#2f9fb3", "#c7772e", "#6f7bd9"];
const REACTIONS = [["👍", "Thumbs Up"], ["❤️", "Heart"], ["😂", "Laugh"], ["😮", "Wow"], ["😢", "Sad"], ["🙏", "Thanks"]];
const WARM = 12; // chats read ahead, so arrowing through them never waits
const READ_AFTER = 1000; // a chat counts as read once it has been on screen this long

const why = (err) => String((err && err.message) || err);

/** A person's or group's picture, or their initials. */
function face(thread) {
    const words = thread.name.replace(/[^\p{L}\p{N} ]/gu, " ").split(" ").filter(Boolean);
    const initials = words.length && !/^\d/.test(words[0]) ? [words[0], words.length > 1 ? words[words.length - 1] : ""].map((w) => (Array.from(w)[0] || "").toUpperCase()).join("") : "#";
    let hash = 0;
    for (const c of thread.id) hash = (hash * 31 + c.charCodeAt(0)) >>> 0;
    const letters = { glyph: initials, mask: "circle", tint: TINTS[hash % TINTS.length] };
    return thread.avatar ? { file: thread.avatar, mask: "circle", fallback: letters } : letters;
}

/** A chat's newest message in one line, with who wrote it where that isn't plain. */
function lastLine(thread) {
    const who = thread.last_from_me ? "You: " : thread.is_group && thread.last_sender ? thread.last_sender + ": " : "";
    return thread.last_message ? who + thread.last_message.replace(/\s+/g, " ") : "";
}

function addViews(ctx, bridge, chats) {
    const Views = ctx.GetService("Views");
    const Toast = ctx.GetService("Toast");
    const Preferences = ctx.GetService("Preferences");
    const Log = ctx.GetService("Log");
    const failed = (title) => (err) => Toast.Show({ style: "failure", title, message: why(err) });

    let active = null; // the chat picked in the inbox
    let justRead = null; // read by looking at it: stays under Unread until the user moves on
    let reading = null; // the timer that marks it read
    let warming = false;
    let trouble = ""; // why the helper couldn't be reached
    let link = { state: "idle" }; // idle, starting, waiting { url, picture }, failed { message }

    /* ---------- Reading ---------- */

    // Seen for a moment is read. Arrowing past isn't.
    function look() {
        clearTimeout(reading);
        const id = active;
        reading = setTimeout(async () => {
            const thread = id && chats.find(id);
            if (!thread || !thread.unread || id !== active || !(await Views.IsShowing("inbox"))) return;
            justRead = id;
            await chats.markRead(id).catch((err) => Log.Warn("mark_read: " + why(err)));
        }, READ_AFTER);
    }

    async function warm(rows) {
        if (warming) return;
        warming = true;
        let more = false;
        try {
            for (const thread of rows.slice(0, WARM)) more = (await chats.ensure(thread.id, chats.PEEK)) || more;
        } catch (err) {
            Log.Warn("reading ahead: " + why(err));
        } finally {
            warming = false;
        }
        if (more) Views.Refresh("inbox");
    }

    /* ---------- Inbox ---------- */

    function rowActions(thread) {
        const actions = [];
        if (chats.failed(thread.id).length) {
            actions.push({ section: "Not Delivered", actions: [{ id: "retry", title: "Try Again", icon: SYNC }, { id: "discard", title: "Delete Unsent Message", icon: { symbol: "trash-2" }, style: "destructive" }] });
        }
        const last = chats.lastReceived(thread.id);
        const chat = [{ kind: "Push", view: "attach", title: "Send Files…", icon: { symbol: "paperclip" }, props: { threadId: thread.id }, shortcut: "cmd+shift+a" }];
        if (last) {
            const mine = (emoji) => last.reactions.some((r) => r.emoji === emoji && r.mine);
            chat.push({ kind: "Submenu", title: "React", icon: { symbol: "smile-plus" }, actions: REACTIONS.map(([emoji, name]) => ({ id: "react:" + emoji, title: mine(emoji) ? "Remove " + name : name, icon: emoji })) });
            if (last.body) chat.push({ kind: "Copy", title: "Copy Last Message", content: last.body, shortcut: "cmd+shift+c" });
        }
        if (thread.unread) chat.push({ id: "mark-read", title: "Mark as Read", icon: { symbol: "check" }, shortcut: "cmd+shift+u" });
        const quiet = chats.isMuted(thread.id);
        actions.push({ section: "", actions: chat });
        actions.push({
            section: "Notifications",
            actions: [
                { id: "mute", title: quiet ? "Unmute" : "Mute", icon: { symbol: quiet ? "bell" : "bell-off" } },
                { id: "vip", title: chats.isVip(thread) ? "Remove from VIPs" : "Add to VIPs", icon: { symbol: "star" } },
            ],
        });
        return actions;
    }

    const VIEW_ACTIONS = [
        {
            section: "Signal",
            actions: [
                { kind: "Push", view: "search", title: "Search Messages…", icon: FIND, shortcut: "cmd+shift+f" },
                { id: "refresh", title: "Sync Contacts", icon: SYNC, shortcut: "cmd+r" },
                { kind: "Push", view: "link", title: "This Device", icon: { symbol: "monitor-smartphone" } },
            ],
        },
    ];

    function row(thread) {
        const accessories = [];
        if (thread.last_timestamp) accessories.push({ date: thread.last_timestamp });
        if (chats.isMuted(thread.id)) accessories.push({ icon: { symbol: "bell-off", tint: "secondaryText" } });
        if (chats.isVip(thread)) accessories.push({ icon: { symbol: "star", tint: "yellow" } });
        if (thread.unread) accessories.push({ tag: thread.unread > 99 ? "99+" : String(thread.unread), color: chats.isMuted(thread.id) ? "secondaryText" : "blue" });
        return {
            id: thread.id,
            title: thread.name,
            subtitle: lastLine(thread),
            keywords: thread.phone ? [thread.phone] : [],
            icon: face(thread),
            accessories,
            messages: chats.bubbles(thread, thread.id === active ? chats.PAGE : chats.PEEK),
            actions: rowActions(thread),
        };
    }

    /** Whether there are chats to show. Last time's show at once; what the helper says comes after. */
    async function ready(view) {
        if (!bridge.isRunning() || !chats.isKnown() || trouble) {
            const was = trouble;
            const asked = chats.refresh().then(() => (trouble = ""), (err) => (trouble = why(err)));
            if (was || !chats.status().linked) await asked;
            else void asked.then(() => Views.Refresh(view));
        }
        return !trouble && chats.status().linked;
    }

    const linkFirst = () => ({
        kind: "list",
        placeholder: "Search",
        emptyView: trouble
            ? { icon: SIGNAL, title: "Signal Isn’t Running", description: trouble, actions: [{ id: "refresh", title: "Try Again", icon: SYNC }] }
            : { icon: SIGNAL, title: "Your Signal chats, right here", description: "Link this computer with the Signal app on your phone.", actions: [{ kind: "Push", view: "link", title: "Link This Computer", icon: LINK }] },
    });

    const keeps = {
        unread: (t) => t.unread > 0 || (t.id === active && t.id === justRead),
        vip: (t) => chats.isVip(t),
        groups: (t) => t.is_group,
    };

    ctx.AddView({
        id: "inbox",
        title: "Signal",
        subtitle: "Messages",
        icon: SIGNAL,
        keywords: ["signal", "chat", "messages", "inbox", "sig"],
        async render(props, _query, filter) {
            if (!(await ready("inbox"))) return linkFirst();

            const all = chats.all();
            const wanted = keeps[filter];
            const talks = all.filter((t) => t.last_timestamp && (!wanted || wanted(t)));
            const people = wanted ? [] : all.filter((t) => !t.last_timestamp);
            const asked = props && props.selectedThreadId;
            if (!active || !all.some((t) => t.id === active)) active = asked || (talks[0] || people[0] || {}).id || null;
            // The chat on screen is all it waits for.
            await chats.ensure(active, chats.PAGE).catch((err) => Log.Warn("get_messages: " + why(err)));
            void warm(talks);
            return {
                kind: "list",
                rowSize: "large",
                placeholder: chats.status().connection === "offline" ? "Waiting for the network…" : "Search",
                selectedItemId: asked || undefined,
                composer: { placeholder: "Signal message" },
                dropdown: {
                    tooltip: "Show",
                    storeValue: true,
                    items: [
                        { title: "All Chats", value: "all" },
                        { title: "Unread", value: "unread" },
                        { title: "VIPs", value: "vip" },
                        { title: "Groups", value: "groups" },
                    ],
                },
                items: talks.map(row),
                sections: people.length ? [{ title: "Contacts", items: people.map(row) }] : [],
                emptyView: filter === "unread" ? { icon: { symbol: "check" }, title: "All Caught Up" } : { icon: SIGNAL, title: "No Chats" },
                actions: VIEW_ACTIONS,
            };
        },
        async onSelectionChange(id) {
            if (justRead !== id) justRead = null;
            active = id;
            look();
            if (id && (await chats.ensure(id, chats.PAGE)) && active === id) return { reload: true };
        },
        onCompose(text, id) {
            if (!id) throw new Error("Pick a chat first");
            // It shows at once as on its way, and says so itself if it doesn't arrive.
            chats.send(id, text).catch((err) => Log.Warn("send: " + why(err)));
            chats.markRead(id).catch(() => {});
        },
        async onAction(action, id) {
            if (action === "refresh") {
                Toast.Show({ style: "animated", title: "Syncing…" });
                try {
                    trouble = "";
                    await chats.refresh();
                    if (chats.status().linked) await bridge.request("sync", {}, 60000);
                    Toast.Show("Synced");
                } catch (err) {
                    failed("Couldn’t Sync")(err);
                }
                return { reload: true };
            }
            if (!id) return;
            if (action === "retry") await chats.retry(id).catch(failed("Not Delivered"));
            else if (action === "discard") chats.discard(id);
            else if (action === "mark-read") await chats.markRead(id).catch(failed("Couldn’t Mark as Read"));
            else if (action === "mute") Toast.Show(chats.toggleMuted(id) ? "Muted" : "Unmuted");
            else if (action === "vip") Toast.Show(chats.toggleVip(id) ? "Added to VIPs" : "Removed from VIPs");
            else if (action.startsWith("react:")) await chats.react(id, action.slice(6)).catch(failed("Couldn’t React"));
            return { reload: true };
        },
    });

    /* ---------- Files ---------- */

    let refused = "";
    ctx.AddView({
        id: "attach",
        title: "Send Files",
        icon: { symbol: "paperclip" },
        hidden: true,
        render(props) {
            const thread = chats.find(props && props.threadId);
            return {
                kind: "form",
                title: "Send Files to " + (thread ? thread.name : "Signal"),
                fields: [
                    { id: "files", type: "file", title: "Files", multiple: true, error: refused || undefined },
                    { id: "message", type: "textarea", title: "Message", placeholder: "Optional" },
                ],
                actions: [{ id: "send", title: "Send", icon: { symbol: "send" } }],
            };
        },
        onSubmit(values, props) {
            const files = Array.isArray(values.files) ? values.files : [];
            refused = files.length ? "" : "Choose at least one file";
            if (refused) return { reload: true };
            chats.send(props.threadId, String(values.message || "").trim(), files).catch(failed("Not Delivered"));
            return { pop: true };
        },
    });

    /* ---------- Search ---------- */

    async function find(query) {
        const q = String(query || "").trim();
        const page = { kind: "list", rowSize: "large", placeholder: "Search messages", searchable: true, throttle: true };
        if (!(await ready("search"))) return linkFirst();
        if (!q) return Object.assign(page, { emptyView: { icon: FIND, title: "Search Your Messages", description: "Everything received on this computer." } });
        let hits;
        try {
            hits = (await bridge.request("search", { query: q, limit: 40 })).hits || [];
        } catch (err) {
            return Object.assign(page, { emptyView: { icon: FIND, title: "Couldn’t Search", description: why(err) } });
        }
        return Object.assign(page, {
            items: hits.map((hit, i) => {
                const thread = chats.find(hit.thread_id) || { id: hit.thread_id, name: hit.thread_name };
                return {
                    id: hit.thread_id + ":" + hit.timestamp + ":" + i,
                    title: hit.thread_name,
                    subtitle: (hit.sender_name === hit.thread_name ? "" : hit.sender_name + ": ") + hit.body.replace(/\s+/g, " "),
                    icon: face(thread),
                    accessories: [{ date: hit.timestamp }],
                    actions: [
                        { kind: "Push", view: "inbox", title: "Open Chat", icon: SIGNAL, props: { selectedThreadId: hit.thread_id } },
                        { kind: "Copy", title: "Copy Message", content: hit.body },
                    ],
                };
            }),
            emptyView: { icon: FIND, title: "No Messages Found" },
        });
    }

    ctx.AddView({
        id: "search",
        title: "Search Signal Messages",
        subtitle: "Signal",
        icon: FIND,
        keywords: ["signal", "find", "history"],
        render: (_props, query) => find(query),
        onSearch: (query) => find(query),
    });

    /* ---------- Linking ---------- */

    async function startLink() {
        link = { state: "starting" };
        try {
            const code = await bridge.request("link", { device_name: String(Preferences.Get("device_name") || "Blood Type") }, 30000);
            // The phone may have answered before this did.
            if (link.state === "starting") link = { state: "waiting", picture: code.png_path };
        } catch (err) {
            link = { state: "failed", message: why(err) };
        }
        Views.Refresh("link");
    }

    ctx.AddView({
        id: "link",
        title: "Link Signal",
        subtitle: "Signal",
        icon: LINK,
        keywords: ["signal", "qr", "pair", "setup", "device"],
        async render() {
            const page = (markdown, actions) => ({ kind: "detail", title: "Signal", markdown, actions });
            try {
                if (!bridge.isRunning() || !chats.isKnown() || trouble) await chats.refresh();
                trouble = "";
            } catch (err) {
                trouble = why(err);
                return page("## Signal Isn’t Running\n\n" + trouble + "\n\nInstall `bloodtype-signal-helper`, or set where it is in this extension’s settings.", [{ id: "again", title: "Try Again", icon: SYNC }]);
            }
            const status = chats.status();
            if (status.linked) {
                link = { state: "idle" };
                return Object.assign(
                    page("## Linked\n\nMessages sent and received from now on show here and on your phone. What you read in one place is read in the other.", [
                        { kind: "Push", view: "inbox", title: "Open Chats", icon: SIGNAL },
                        { id: "unlink", title: "Unlink This Computer…", icon: { symbol: "unlink" }, style: "destructive" },
                    ]),
                    {
                        metadata: [
                            { title: "Connection", text: status.connection === "online" ? "Online" : "Waiting for the Network", color: status.connection === "online" ? "green" : "secondaryText" },
                            { title: "Phone Number", text: status.phone || "—" },
                            { title: "Contacts", text: String(status.contacts || 0) },
                            { title: "Groups", text: String(status.groups || 0) },
                        ],
                    }
                );
            }
            if (link.state === "idle") void startLink();
            if (link.state === "failed") return page("## Couldn’t Link\n\n" + link.message, [{ id: "again", title: "New Code", icon: LINK }]);
            if (link.state !== "waiting") return Object.assign(page("## Preparing a Code…", []), { isLoading: true });
            return page(
                "## Scan With Your Phone\n\n![QR code](file:" + link.picture + "?w=230&h=230)\n\nIn Signal on your phone, open **Settings › Linked Devices**, tap **Link New Device** and scan.",
                [{ id: "again", title: "New Code", icon: LINK }]
            );
        },
        onAction(action) {
            if (action === "unlink") return { push: "unlink" };
            if (link.state !== "starting") link = { state: "idle" };
            return { reload: true };
        },
    });

    ctx.AddView({
        id: "unlink",
        title: "Unlink This Computer",
        icon: { symbol: "unlink" },
        hidden: true,
        render: () => ({
            kind: "detail",
            title: "Unlink This Computer?",
            markdown: "## Unlink This Computer?\n\nNew messages will stop arriving here. Your phone and its messages are not affected.",
            actions: [{ id: "unlink", title: "Unlink", icon: { symbol: "unlink" }, style: "destructive" }],
        }),
        async onAction() {
            try {
                await bridge.request("unlink", {}, 60000);
                await chats.refresh();
                Toast.Show("Unlinked");
            } catch (err) {
                failed("Couldn’t Unlink")(err);
            }
            return { popToRoot: true };
        },
    });

    return {
        /** Whether the user has chat `id` in front of them. */
        isReading: async (id) => id === active && (await Views.IsShowing("inbox")),
        /** What the inbox draws has changed. */
        changed() {
            Views.Refresh("inbox");
            const thread = active && chats.find(active);
            if (thread && thread.unread) look();
        },
        linked() {
            link = { state: "idle" };
            Views.Refresh("link");
        },
        linkFailed(message) {
            link = { state: "failed", message };
            Views.Refresh("link");
        },
    };
}

module.exports = { addViews, face, lastLine };
