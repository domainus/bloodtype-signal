"use strict";

// What the plugin knows about the user's chats. The helper holds the truth; this keeps a copy the
// views can draw at once, plus the messages that are on their way out.

const PAGE = 80; // messages of the chat being read
const PEEK = 15; // messages of the others: enough to fill the pane until the rest is there
const CONTACTS = 400;
const SEND_TIMEOUT = 120000;

function createChats(ctx, bridge, onChange) {
    const Store = ctx.GetService("Store");
    const Preferences = ctx.GetService("Preferences");
    const Log = ctx.GetService("Log");
    const stored = (key, otherwise) => {
        const value = Store.Get(key);
        return value && Array.isArray(value) === Array.isArray(otherwise) ? value : otherwise;
    };

    let threads = stored("threads", []);
    let status = stored("status", { linked: false });
    const vip = new Set(stored("vip_ids", []));
    const muted = new Set(stored("muted_ids", []));
    const messages = new Map();
    // Written here and not yet confirmed: { id, thread_id, text, files, date, status }. Kept across
    // restarts, so a message that never left isn't lost.
    let outbox = stored("outbox", []).map((m) => Object.assign({}, m, { status: "failed" }));
    let refreshing = null;
    let refreshAgain = false;
    let known = false; // whether `status` is the helper's own word, not last time's

    const find = (id) => threads.find((t) => t.id === id) || null;
    const saveOutbox = () => Store.Set("outbox", outbox);

    function saveThreads() {
        Store.Set("threads", threads);
        onChange();
    }

    async function load() {
        status = (await bridge.request("status")) || { linked: false };
        known = true;
        const data = status.linked ? await bridge.request("list_threads", { limit: CONTACTS }) : null;
        threads = (data && data.threads) || [];
        if (!status.linked) messages.clear();
        Store.Set("status", status);
        saveThreads();
    }

    // Events come in bursts: one refresh runs at a time, and one more after it covers them all.
    function refresh() {
        if (refreshing) {
            refreshAgain = true;
            return refreshing;
        }
        refreshing = (async () => {
            do {
                refreshAgain = false;
                await load();
            } while (refreshAgain);
        })().finally(() => {
            refreshing = null;
        });
        return refreshing;
    }

    async function read(id, limit) {
        const answer = await bridge.request("get_messages", { thread_id: id, limit });
        const all = (answer && answer.messages) || [];
        messages.set(id, { all, limit });
        // One that seemed to fail may have left after all.
        const gone = outbox.filter(
            (m) => m.thread_id === id && m.status === "failed" && all.some((r) => r.from_me && r.body === m.text && r.timestamp >= m.date)
        );
        if (gone.length) {
            outbox = outbox.filter((m) => !gone.includes(m));
            saveOutbox();
        }
        return all;
    }

    /** Has at least `limit` of the chat's newest messages ready, and says whether that took a trip. */
    async function ensure(id, limit) {
        const thread = find(id);
        const have = messages.get(id);
        if (!thread || (have && have.limit >= limit)) return false;
        if (!thread.last_timestamp) messages.set(id, { all: [], limit: PAGE });
        else await read(id, limit);
        return true;
    }

    /** A chat changed: what is held of it is read again. */
    async function stale(id) {
        const have = messages.get(id);
        if (have) await read(id, Math.max(have.limit, PEEK));
    }

    async function deliver(entry) {
        entry.status = "sending";
        saveOutbox();
        onChange();
        try {
            await bridge.request("send", { thread_id: entry.thread_id, body: entry.text, attachments: entry.files }, SEND_TIMEOUT);
        } catch (err) {
            entry.status = "failed";
            saveOutbox();
            onChange();
            throw err;
        }
        // The sent message takes the place of the one on its way in a single render.
        const have = messages.get(entry.thread_id);
        await Promise.all([read(entry.thread_id, have ? have.limit : PEEK), refresh()]).catch((err) => Log.Warn("after sending: " + err.message));
        outbox = outbox.filter((m) => m !== entry);
        saveOutbox();
        onChange();
    }

    function send(threadId, text, files) {
        const date = Date.now();
        const entry = { id: "out:" + date + ":" + outbox.length, thread_id: threadId, text: text || "", files: files || [], date, status: "sending" };
        outbox.push(entry);
        return deliver(entry);
    }

    const failed = (threadId) => outbox.filter((m) => m.thread_id === threadId && m.status === "failed");

    async function retry(threadId) {
        for (const entry of failed(threadId)) await deliver(entry);
    }

    function discard(threadId) {
        const drop = failed(threadId);
        outbox = outbox.filter((m) => !drop.includes(m));
        saveOutbox();
        onChange();
    }

    async function markRead(id) {
        const thread = find(id);
        if (thread && thread.unread) {
            thread.unread = 0;
            saveThreads();
        }
        await bridge.request("mark_read", { thread_id: id });
    }

    /** The newest message someone else wrote: the one a reaction is for. */
    function lastReceived(id) {
        const have = messages.get(id);
        const theirs = ((have && have.all) || []).filter((m) => !m.from_me);
        return theirs[theirs.length - 1] || null;
    }

    async function react(id, emoji) {
        const target = lastReceived(id);
        if (!target) throw new Error("There is no message to react to");
        const remove = target.reactions.some((r) => r.emoji === emoji && r.mine);
        await bridge.request("react", { thread_id: id, target_author: target.sender_id, target_timestamp: target.timestamp, emoji, remove });
        await stale(id);
        onChange();
    }

    /** The chat as the host draws it, or undefined while nothing of it has been read. */
    function bubbles(thread, limit) {
        const have = messages.get(thread.id);
        const waiting = outbox.filter((m) => m.thread_id === thread.id);
        if (!have && !waiting.length && thread.last_timestamp) return undefined;
        const seen = ((have && have.all) || []).slice(-limit).map((m) => bubble(m, thread.is_group));
        return seen.concat(
            waiting.map((m) => ({
                id: m.id,
                text: m.text,
                mine: true,
                date: m.date,
                status: m.status,
                files: m.files.map((path) => ({ name: path.split("/").pop(), path })),
            }))
        );
    }

    function toggle(set, key, id) {
        if (!set.delete(id)) set.add(id);
        Store.Set(key, Array.from(set));
        onChange();
        return set.has(id);
    }

    function isVip(thread) {
        if (vip.has(thread.id)) return true;
        const names = String(Preferences.Get("vip_contacts") || "").split(",").map((n) => n.trim().toLowerCase()).filter(Boolean);
        const name = thread.name.toLowerCase();
        return names.some((n) => name === n || name.split(/\s+/).includes(n));
    }

    /** The one chat `query` names. Throws when there is none, or when it could mean several. */
    function resolve(query) {
        const q = String(query || "").trim().toLowerCase();
        if (!q) throw new Error("Say who it is for");
        const digits = q.replace(/[\s()-]/g, "");
        const exact = threads.filter((t) => t.id.toLowerCase() === q || t.name.toLowerCase() === q || (t.phone && t.phone === digits));
        const close = exact.length ? exact : threads.filter((t) => t.name.toLowerCase().startsWith(q) || t.name.toLowerCase().split(/\s+/).some((w) => w.startsWith(q)));
        if (!close.length) throw new Error("No chat matches “" + query + "”");
        if (close.length > 1) throw new Error("“" + query + "” could be " + close.slice(0, 3).map((t) => t.name).join(", ") + (close.length > 3 ? " or others" : ""));
        return close[0];
    }

    return {
        PAGE,
        PEEK,
        refresh,
        ensure,
        stale,
        send,
        retry,
        discard,
        failed,
        markRead,
        react,
        lastReceived,
        bubbles,
        resolve,
        find,
        isVip,
        isMuted: (id) => muted.has(id),
        toggleVip: (id) => toggle(vip, "vip_ids", id),
        toggleMuted: (id) => toggle(muted, "muted_ids", id),
        all: () => threads,
        status: () => status,
        isKnown: () => known,
        /** Something the helper reported about the connection, before the next refresh. */
        note: (change) => {
            status = Object.assign({}, status, change);
            Store.Set("status", status);
        },
        read: (id, unread) => {
            const thread = find(id);
            if (thread) thread.unread = unread;
            saveThreads();
        },
        /** What waits to be read, muted chats aside. */
        unread: () => threads.filter((t) => t.unread > 0 && !muted.has(t.id)),
    };
}

function bubble(m, inGroup) {
    const pictures = m.attachments.filter((a) => a.is_image && a.path);
    const others = m.attachments.filter((a) => !(a.is_image && a.path));
    return {
        id: m.sender_id + ":" + m.timestamp,
        // Only a message that has nothing else to show says what it was ("Sticker", "Deleted message").
        text: m.body || (m.attachments.length ? "" : m.preview),
        mine: m.from_me,
        sender: inGroup && !m.from_me ? m.sender_name : undefined,
        date: m.timestamp,
        status: m.status,
        edited: m.edited,
        quote: m.quote ? { sender: m.quote.sender_name, text: m.quote.text } : undefined,
        images: pictures.map((a) => ({ path: a.path, width: a.width, height: a.height })),
        files: others.map((a) => ({ name: a.file_name || (a.is_image ? "Photo" : kindOf(a.content_type)), path: a.path })),
        reactions: m.reactions,
    };
}

function kindOf(type) {
    if (type.startsWith("audio/")) return "Voice Message";
    if (type.startsWith("video/")) return "Video";
    return "File";
}

module.exports = { createChats };
