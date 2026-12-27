"use strict";

// Persistent line-JSON bridge to `bloodtype-signal-helper daemon` via Blood Type's Process.Open.
// Guarantees a single active Process.Read loop and correlates request/response IDs cleanly.

function createBridge(ctx, onEvent) {
    const Process = ctx.GetService("Process");
    const Preferences = ctx.GetService("Preferences");
    const Secrets = ctx.GetService("Secrets");
    const Log = ctx.GetService("Log");

    let procId = null;
    let starting = null;
    let nextId = 1;
    let readyInfo = { linked: false, aci: null, db_path: null };
    const pending = new Map();

    function helperBin() {
        const custom = Preferences.Get("helper_path");
        return typeof custom === "string" && custom.trim()
            ? custom.trim()
            : "bloodtype-signal-helper";
    }

    async function helperEnv() {
        const env = {};
        try {
            const pass = await Secrets.Get("db_passphrase");
            if (pass) env.BLOODTYPE_SIGNAL_PASSPHRASE = pass;
        } catch (_) {
            // Keyring may be unavailable in headless preview; fall back to unencrypted DB.
        }
        return env;
    }

    function rejectAll(reason) {
        const err = new Error(reason);
        for (const entry of pending.values()) {
            clearTimeout(entry.timer);
            entry.reject(err);
        }
        pending.clear();
    }

    function handleLine(raw) {
        const line = raw.trim();
        if (!line) return;
        let msg;
        try {
            msg = JSON.parse(line);
        } catch (err) {
            Log.Warn("helper emitted non-JSON line: " + line.slice(0, 140));
            return;
        }

        if (typeof msg.id === "number") {
            const entry = pending.get(msg.id);
            if (!entry) return;
            pending.delete(msg.id);
            clearTimeout(entry.timer);
            if (msg.ok) {
                entry.resolve(msg.result);
            } else {
                entry.reject(new Error(msg.error || "Signal helper request failed"));
            }
            return;
        }

        if (msg.event) {
            if (msg.event === "ready") {
                readyInfo = {
                    linked: Boolean(msg.linked),
                    aci: msg.aci || null,
                    db_path: msg.db_path || null,
                };
            } else if (msg.event === "linked") {
                readyInfo.linked = true;
                readyInfo.aci = msg.aci || readyInfo.aci;
            }
            if (typeof onEvent === "function") {
                try {
                    onEvent(msg);
                } catch (err) {
                    Log.Warn("event handler error: " + String(err));
                }
            }
        }
    }

    async function readLoop(id) {
        try {
            while (procId === id) {
                const lines = await Process.Read(id);
                if (lines === null) break;
                for (let i = 0; i < lines.length; i++) {
                    handleLine(lines[i]);
                }
            }
        } catch (err) {
            Log.Warn("helper read loop ended: " + String(err));
        } finally {
            if (procId === id) {
                procId = null;
                rejectAll("Signal helper exited");
            }
        }
    }

    async function ensureStarted() {
        if (procId) return procId;
        if (starting) return starting;

        starting = (async () => {
            const bin = helperBin();
            const env = await helperEnv();
            const id = await Process.Open(bin, ["daemon"], { env });
            procId = id;
            readLoop(id);
            return id;
        })();

        try {
            return await starting;
        } finally {
            starting = null;
        }
    }

    async function request(cmd, params, timeoutMs) {
        const id = await ensureStarted();
        const reqId = nextId++;
        const payload = Object.assign({ id: reqId, cmd: cmd }, params || {});
        const limit = typeof timeoutMs === "number" ? timeoutMs : 25000;

        return new Promise((resolve, reject) => {
            const timer = setTimeout(() => {
                pending.delete(reqId);
                reject(new Error("Signal helper timed out on " + cmd));
            }, limit);

            pending.set(reqId, { resolve, reject, timer });
            Process.Write(id, JSON.stringify(payload)).catch((err) => {
                if (pending.has(reqId)) {
                    pending.delete(reqId);
                    clearTimeout(timer);
                    reject(err);
                }
            });
        });
    }

    async function stop() {
        if (!procId) return;
        const id = procId;
        procId = null;
        rejectAll("Signal helper stopped");
        try {
            await Process.Close(id);
        } catch (_) {
            // Already exited.
        }
    }

    return {
        ensureStarted,
        request,
        stop,
        isRunning: () => procId !== null,
        getReadyInfo: () => readyInfo,
    };
}

module.exports = { createBridge };
