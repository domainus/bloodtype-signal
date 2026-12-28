"use strict";

// Runs the plugin with made-up services and a made-up helper: `node --test tests/`.

const test = require("node:test");
const assert = require("node:assert/strict");
const Module = require("node:module");

const load = Module._load;
Module._load = function (name, ...rest) {
    return name === "@bloodtype/plugin" ? { defineLauncher: (setup) => setup } : load.call(this, name, ...rest);
};
const setup = require("../plugin/init.js");

const settle = (ms = 20) => new Promise((resolve) => setTimeout(resolve, ms));
const message = (timestamp, from, body, more) =>
    Object.assign({ timestamp, sender_id: from || "me", sender_name: from || "You", from_me: !from, body, preview: body, edited: false, attachments: [], reactions: [] }, more);

function start({ prefs = {}, store = {}, linked = true } = {}) {
    const chats = {
        maya: { name: "Maya Lindqvist", is_group: false, unread: 2, messages: [message(1000, "Maya", "Hi"), message(2000, "Maya", "Lake?")] },
        group: { name: "Climbing Group", is_group: true, unread: 0, messages: [message(500, "Jo", "Gym at 8"), message(600, "", "In", { status: "read" })] },
        sam: { name: "Sam Okafor", is_group: false, unread: 0, messages: [] },
        maria: { name: "Maria Silva", is_group: false, unread: 0, messages: [message(100, "Maria", "Olá")] },
    };
    const world = { chats, linked, requests: [], showing: null, refreshed: [], notified: [], toasts: [], ran: [], views: {}, commands: {}, tasks: {}, tools: {}, items: [], refuse: null };
    let deliver = null;
    let lines = [];
    const print = (o) => {
        lines.push(JSON.stringify(o));
        if (deliver) deliver();
    };
    world.event = async (event, more) => {
        print(Object.assign({ event }, more));
        await settle();
    };
    world.asked = (cmd) => world.requests.filter((r) => r.cmd === cmd);

    const answers = {
        status: () => ({ linked: world.linked, connection: "online" }),
        list_threads: () => ({
            threads: Object.entries(chats)
                .map(([id, c]) => {
                    const last = c.messages[c.messages.length - 1];
                    return { id, name: c.name, is_group: c.is_group, unread: c.unread, last_message: last ? last.preview : "", last_sender: last && c.is_group ? last.sender_name : "", last_from_me: Boolean(last && last.from_me), last_timestamp: last ? last.timestamp : 0 };
                })
                .sort((a, b) => b.last_timestamp - a.last_timestamp),
        }),
        get_messages: (r) => ({ messages: chats[r.thread_id].messages.slice(-r.limit) }),
        send: (r) => void chats[r.thread_id].messages.push(message(Date.now(), "", r.body, { status: "sent" })),
        mark_read: (r) => void (chats[r.thread_id].unread = 0),
        search: (r) => ({
            hits: Object.entries(chats).flatMap(([id, c]) => c.messages.filter((m) => m.body.toLowerCase().includes(r.query)).map((m) => ({ thread_id: id, thread_name: c.name, sender_name: m.sender_name, timestamp: m.timestamp, body: m.body }))),
        }),
        link: () => ({ url: "sgnl://", png_path: "/tmp/qr.png" }),
    };
    const services = {
        Store: { Get: (k) => store[k], Set: (k, v) => void (store[k] = JSON.parse(JSON.stringify(v))) },
        Preferences: { Get: (k) => prefs[k] },
        Secrets: { Get: async () => null },
        Toast: { Show: (t) => void world.toasts.push(t) },
        HUD: { Show: (t) => void world.toasts.push(t) },
        Notify: { Show: async (title, body) => void world.notified.push({ title, body }) },
        MenuBar: { Show: async (item) => void (world.tray = item), Hide: async () => void (world.tray = null) },
        BloodType: { Run: async (...args) => void world.ran.push(args) },
        Views: { Refresh: (id) => void world.refreshed.push(id), IsShowing: async (id) => id === world.showing },
        Log: { Warn: (m) => world.log.push(m), Info: () => {} },
        Process: {
            Open: async () => {
                if (world.missing) throw new Error("bloodtype-signal-helper isn't installed");
                return "p" + ++world.opened;
            },
            Write: async (_id, line) => {
                const r = JSON.parse(line);
                world.requests.push(r);
                setTimeout(() => {
                    if (world.refuse === r.cmd) return print({ id: r.id, ok: false, error: "No connection" });
                    const result = (answers[r.cmd] || (() => ({})))(r);
                    print({ id: r.id, ok: true, result: result || {} });
                });
            },
            Read: () =>
                new Promise((resolve) => {
                    deliver = () => {
                        deliver = null;
                        resolve(world.ended ? null : lines.splice(0));
                    };
                    if (lines.length || world.ended) deliver();
                }),
            Close: async () => {},
        },
    };
    Object.assign(world, { log: [], opened: 0, store });
    world.exit = () => {
        world.ended = true;
        if (deliver) deliver();
        world.ended = false;
    };
    const keep = (where) => (spec) => void (where[spec.id] = spec);
    setup({
        GetService: (name) => services[name],
        AddPreference: () => {},
        AddCommand: keep(world.commands),
        AddView: keep(world.views),
        AddTool: keep(world.tools),
        AddBackgroundTask: keep(world.tasks),
        AddWidget: (w) => void (world.widget = w),
        AddItems: (i) => void (world.items = i),
    });
    world.inbox = (filter = "all", props = {}) => world.views.inbox.render(props, "", filter);
    world.sync = async () => {
        await world.tasks.sync.run({ on: "start" });
        await settle();
    };
    return world;
}

const incoming = (chat, body, more) => Object.assign({ thread_id: chat, thread_name: chat, is_group: false, sender_name: chat, from_me: false, timestamp: Date.now(), body, read: false, backlog: false }, more);

test("the inbox shows chats as conversations and people without one apart", async () => {
    const w = start();
    const page = await w.inbox();
    assert.deepEqual(page.items.map((i) => i.id), ["maya", "group", "maria"]);
    assert.deepEqual(page.sections.map((s) => [s.title, s.items.map((i) => i.id)]), [["Contacts", ["sam"]]]);
    assert.deepEqual(page.items[0].messages.map((m) => m.text), ["Hi", "Lake?"]);
    assert.equal(page.items[1].subtitle, "You: In");
    await settle();
    const again = await w.inbox();
    assert.equal(again.items[1].messages[0].sender, "Jo");
    assert.equal(again.items[0].messages[0].sender, undefined);
    assert.deepEqual(again.sections[0].items[0].messages, []);
});

test("reading ahead renders once more, not for ever", async () => {
    const w = start();
    await w.inbox();
    await settle(50);
    assert.equal(w.refreshed.filter((v) => v === "inbox").length <= 3, true);
    const before = w.refreshed.length;
    await w.inbox();
    await settle(50);
    assert.equal(w.refreshed.length, before);
});

test("a chat is read once it has been looked at, not when passed by", async () => {
    const w = start();
    w.showing = "inbox";
    await w.inbox();
    await w.views.inbox.onSelectionChange("maya");
    await w.views.inbox.onSelectionChange("maria");
    await settle(1200);
    assert.equal(w.asked("mark_read").length, 0);
    await w.views.inbox.onSelectionChange("maya");
    await settle(1200);
    assert.deepEqual(w.asked("mark_read").map((r) => r.thread_id), ["maya"]);
    // Under Unread it stays while it is being read, and goes afterwards.
    assert.deepEqual((await w.inbox("unread")).items.map((i) => i.id), ["maya"]);
    await w.views.inbox.onSelectionChange("group");
    assert.deepEqual((await w.inbox("unread")).items, []);
});

test("a chat isn't read while the launcher is closed", async () => {
    const w = start();
    await w.inbox();
    await w.views.inbox.onSelectionChange("maya");
    await settle(1200);
    assert.equal(w.asked("mark_read").length, 0);
});

test("a read on the phone clears the count here", async () => {
    const w = start();
    await w.sync();
    assert.match(w.tray.tooltip, /2 unread/);
    w.chats.maya.unread = 0;
    await w.event("read", { thread_id: "maya", unread: 0 });
    assert.equal(w.tray.tooltip, "No unread messages");
});

test("a message shows as on its way at once, then as sent, once", async () => {
    const w = start();
    await w.inbox();
    w.views.inbox.onCompose("On my way", "maya");
    const during = (await w.inbox()).items[0].messages.at(-1);
    assert.deepEqual([during.text, during.status], ["On my way", "sending"]);
    await settle(40);
    const after = (await w.inbox()).items[0].messages.filter((m) => m.text === "On my way");
    assert.deepEqual(after.map((m) => m.status), ["sent"]);
    assert.deepEqual(w.store.outbox, []);
});

test("a message that fails stays, can be sent again, and survives a restart", async () => {
    const w = start();
    await w.inbox();
    w.refuse = "send";
    w.views.inbox.onCompose("Hello?", "maya");
    await settle(40);
    const row = (await w.inbox()).items[0];
    assert.equal(row.messages.at(-1).status, "failed");
    assert.equal(row.actions[0].section, "Not Delivered");

    const later = start({ store: w.store });
    const kept = (await later.inbox()).items[0].messages.at(-1);
    assert.deepEqual([kept.text, kept.status], ["Hello?", "failed"]);
    await later.views.inbox.onAction("retry", "maya");
    assert.equal((await later.inbox()).items[0].messages.at(-1).status, "sent");
});

test("a new message notifies, unless it is on screen, muted, read or old", async () => {
    const w = start();
    await w.inbox();
    await settle();
    const told = () => w.asked("notify").length;
    await w.event("message", incoming("maria", "Oi"));
    assert.equal(told(), 1);
    await w.event("message", incoming("maria", "seen on the phone", { read: true }));
    await w.event("message", incoming("maria", "mine", { from_me: true }));
    assert.equal(told(), 1);
    w.showing = "inbox";
    await w.views.inbox.onSelectionChange("maria");
    await w.event("message", incoming("maria", "on screen"));
    assert.equal(told(), 1);
    await w.views.inbox.onAction("mute", "group");
    await w.event("message", incoming("group", "muted"));
    assert.equal(told(), 1);
});

test("what came while the computer was off is one notification", async () => {
    const w = start();
    await w.sync();
    w.chats.maria.unread = 1;
    await w.event("message", incoming("maya", "one", { backlog: true }));
    await w.event("message", incoming("maria", "two", { backlog: true }));
    assert.equal(w.asked("notify").length, 0);
    await w.event("sync_complete");
    assert.deepEqual(w.asked("notify").map((r) => [r.title, r.body]), [["2 New Messages", "maya, maria"]]);
});

test("a game holds notifications, but not a VIP's", async () => {
    const w = start({ prefs: { game_apps: "steam", vip_contacts: "maria" } });
    await w.sync();
    await w.tasks["game-watch"].run({ name: "Steam" });
    await w.event("message", incoming("maya", "held"));
    assert.equal(w.asked("notify").length, 0);
    assert.equal(w.tray.tooltip, "1 held while playing");
    await w.event("message", incoming("maria", "through"));
    assert.equal(w.asked("notify").length, 1);
    await w.event("message", incoming("maya", "held too"));
    await w.tasks["game-watch"].run({ name: "Firefox" });
    assert.equal(w.asked("notify").at(-1).title, "2 New Messages During Steam");
});

test("a reply from the notification is sent, and marks the chat read", async () => {
    const w = start();
    await w.sync();
    await w.event("notification_action", { thread_id: "maya", action: "reply", text: "Yes" });
    await settle(40);
    assert.equal(w.asked("send")[0].body, "Yes");
    assert.equal(w.asked("mark_read")[0].thread_id, "maya");
    await w.event("notification_action", { thread_id: "maya", action: "open" });
    assert.deepEqual(w.ran[0], ["run", { action: "plugin:signal.inbox", context: { selectedThreadId: "maya" } }]);
});

test("a name that could mean two people sends to neither", async () => {
    const w = start();
    await w.sync();
    await w.commands.send.run({ arguments: { to: "ma", message: "Hi" } });
    assert.match(w.toasts[0].title, /could be Maya Lindqvist, Maria Silva/);
    assert.equal(w.asked("send").length, 0);
    await w.commands.send.run({ arguments: { to: "maya", message: "Hi" } });
    assert.equal(w.asked("send")[0].thread_id, "maya");
});

test("a reaction goes to what someone else wrote last", async () => {
    const w = start();
    await w.inbox("all", { selectedThreadId: "group" });
    await w.views.inbox.onAction("react:👍", "group");
    assert.deepEqual([w.asked("react")[0].target_author, w.asked("react")[0].target_timestamp], ["Jo", 500]);
});

test("a search opens the chat it was found in", async () => {
    const w = start();
    assert.equal((await w.views.search.render({}, "")).searchable, true);
    const page = await w.views.search.onSearch("lake");
    assert.deepEqual(page.items.map((i) => i.actions[0].props.selectedThreadId), ["maya"]);
    assert.equal((await w.views.search.onSearch("zebra")).items.length, 0);
});

test("linking shows a code by itself, and says when it is done or fails", async () => {
    const w = start({ linked: false });
    assert.equal((await w.inbox()).emptyView.actions[0].view, "link");
    await w.views.link.render();
    await settle();
    assert.equal(w.refreshed.includes("link"), true);
    assert.match((await w.views.link.render()).markdown, /qr\.png/);
    await w.event("link_failed", { message: "The code ran out" });
    assert.match((await w.views.link.render()).markdown, /The code ran out/);
    w.linked = true;
    await w.event("linked", { aci: "x" });
    assert.match((await w.views.link.render()).markdown, /Linked/);
});

test("a missing helper is explained, and Try Again finds it", async () => {
    const w = start();
    w.missing = true;
    assert.match((await w.inbox()).emptyView.description, /isn't installed/);
    w.missing = false;
    assert.equal((await w.inbox()).items.length, 3);
});

test("last time's chats show at once, and trouble with the helper after them", async () => {
    const w = start();
    await w.sync();
    const later = start({ store: w.store });
    later.missing = true;
    assert.equal((await later.inbox()).items.length, 3);
    await settle();
    assert.equal(later.refreshed.includes("inbox"), true);
    assert.equal((await later.inbox()).emptyView.title, "Signal Isn’t Running");
});
