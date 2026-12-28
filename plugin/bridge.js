"use strict";

// Persistent line-JSON bridge to `bloodtype-signal-helper daemon` via Blood Type's Process.Open.
// Guarantees a single active Process.Read loop and correlates request/response IDs cleanly.

function createBridge(ctx, onEvent) {
    const Process = ctx.GetService("Process");
    const Preferences = ctx.GetService("Preferences");
    const Secrets = ctx.GetService("Secrets");
    const Log = ctx.GetService("Log");

    let procId = null;
    let program = ""; // what `procId` runs
    let starting = null;
    let nextId = 1;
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
                entry.reject(new Error(msg.error || "Signal couldn’t do that"));
            }
            return;
        }

        if (msg.event) {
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
                rejectAll("Signal stopped unexpectedly");
                onEvent({ event: "exited" });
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
            program = bin;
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
                reject(new Error("Signal took too long to answer"));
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
        rejectAll("Signal was stopped");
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
        /** Whether the settings now name another program than the one running. */
        isOutdated: () => procId !== null && program !== helperBin(),
    };
}

module.exports = { createBridge };
