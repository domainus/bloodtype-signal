"use strict";

// When to tell the user about a message, and how. The helper posts the desktop notification, with a
// reply field where the desktop has one; Blood Type's own notification is the fallback.

const SUMMARY = "summary";

function createAlerts(ctx, bridge, chats, isReading) {
    const Preferences = ctx.GetService("Preferences");
    const Notify = ctx.GetService("Notify");
    const BloodType = ctx.GetService("BloodType");
    const Log = ctx.GetService("Log");

    let game = ""; // the game in front
    let held = []; // came while a game was in front
    let missed = []; // came while this computer was off

    async function show(threadId, title, body, image) {
        try {
            await bridge.request("notify", { thread_id: threadId, title, body, image });
        } catch (err) {
            Log.Warn("notification: " + err.message);
            await Notify.Show(title, body).catch(() => {});
        }
    }

    function summary(list, title) {
        const names = Array.from(new Set(list.map((ev) => ev.thread_name)));
        const rest = names.length - 3;
        return show(SUMMARY, title, names.slice(0, 3).join(", ") + (rest > 0 ? " and " + rest + " more" : ""));
    }

    async function notice(ev) {
        const thread = chats.find(ev.thread_id);
        if (Preferences.Get("banner_alerts") === false || chats.isMuted(ev.thread_id)) return;
        if (ev.backlog) return void missed.push(ev);
        if (game && Preferences.Get("game_mode_quiet") !== false && !(thread && chats.isVip(thread))) return void held.push(ev);
        if (await isReading(ev.thread_id)) return;
        await tell(ev);
    }

    function tell(ev) {
        const words = ev.event === "reaction" ? "Reacted " + ev.emoji + " to your message" : ev.body;
        const shown = Preferences.Get("show_previews") === false ? (ev.event === "reaction" ? "New Reaction" : "New Message") : words;
        return show(ev.thread_id, ev.thread_name, ev.is_group ? ev.sender_name + ": " + shown : shown, ev.avatar);
    }

    const count = (n) => n + (n === 1 ? " New Message" : " New Messages");

    function release(list, title) {
        // What was read elsewhere meanwhile is old news.
        const fresh = list.filter((ev) => ev.event === "message" && (chats.find(ev.thread_id) || {}).unread > 0);
        if (!fresh.length) return;
        return fresh.length === 1 ? tell(fresh[0]) : summary(fresh, title(fresh.length));
    }

    return {
        message(ev) {
            if (!ev.from_me && !ev.read) return notice(ev);
        },
        reaction(ev) {
            if (ev.to_me && !ev.backlog) return notice(ev);
        },
        /** Everything that waited on the server has arrived. */
        caughtUp() {
            return release(missed.splice(0), count);
        },
        /** `name` is the game now in front, or empty. */
        playing(name) {
            const was = game;
            game = name;
            if (was && !name) return release(held.splice(0), (n) => count(n) + " During " + was);
        },
        game: () => game,
        held: () => held.length,
        async answered(ev) {
            if (ev.action === "open") {
                const context = ev.thread_id === SUMMARY ? {} : { selectedThreadId: ev.thread_id };
                await BloodType.Run("run", { action: "plugin:signal.inbox", context });
            } else if (ev.thread_id === SUMMARY) {
                return;
            } else if (ev.action === "read") {
                await chats.markRead(ev.thread_id);
            } else if (ev.action === "reply" && ev.text) {
                const thread = chats.find(ev.thread_id);
                try {
                    await chats.send(ev.thread_id, ev.text);
                    await chats.markRead(ev.thread_id);
                } catch (err) {
                    await show(ev.thread_id, "Message Not Delivered", "Your reply to " + (thread ? thread.name : "this chat") + " is kept in the inbox.");
                }
            }
        },
    };
}

module.exports = { createAlerts };
