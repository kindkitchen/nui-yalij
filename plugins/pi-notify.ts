/** Loaded by the pane launchers for Pi and Noopi. No transcript is read from disk. */
import { existsSync } from "node:fs";
import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";

const snippet = (s: string) => Array.from(s.replace(/[\u0000-\u001f\u007f-\u009f]+/g, " ").trim()).slice(0, 100).join("");

export default function (pi: ExtensionAPI) {
  if (!process.env.NUI_YALIJ_TERMINAL || !process.stdout.isTTY) return;
  const provider = process.env.NUI_YALIJ_AGENT ?? "pi";
  if (!/^[A-Za-z0-9_+][A-Za-z0-9_.+-]{0,63}$/.test(provider)) {
    console.warn("nui-yalij: invalid NUI_YALIJ_AGENT; Pi adapter disabled");
    return;
  }
  const send = (payload: object) => {
    // One bounded terminal string. Escape the OSC parameter separator inside the JSON.
    const wire = JSON.stringify(payload).replaceAll(";", "\\u003b");
    process.stdout.write("\x1b]777;nui-agent;" + provider + ";" + wire + "\x07");
  };
  let reported = false;
  const reportSession = (ctx: ExtensionContext) => {
    if (reported || ctx.mode !== "tui") return;
    try {
      // Pi only writes a new session once it contains a message. Don't replace
      // a resumable session with an empty or ephemeral one.
      const file = ctx.sessionManager.getSessionFile();
      if (!file || !existsSync(file)) return;
      reported = true;
      send({ event: "pi-session", id: ctx.sessionManager.getSessionId() });
    } catch {
      reported = true;
      console.warn("nui-yalij: could not read the Pi session identifier");
    }
  };
  pi.on("session_start", (_event, ctx) => {
    send({ event: "start" });
    reported = false;
    reportSession(ctx);
  });
  pi.on("message_end", (_event, ctx) => { reportSession(ctx); });
  pi.on("session_shutdown", (_event, ctx) => {
    reportSession(ctx);
    send({ event: "end" });
  });
  pi.on("agent_settled", (event, ctx) => {
    reportSession(ctx);
    if (event.aborted) return;
    let user = "", answer = "", error = false, found = false;
    for (const entry of ctx.sessionManager.getBranch().slice().reverse()) {
      if (entry.type !== "message") continue;
      const m = entry.message;
      if (m.role === "assistant" && !found) {
        found = true;
        error = m.stopReason === "error";
        answer = m.content.flatMap(b => b.type === "text" ? [b.text] : []).join(" ") || m.errorMessage || "";
      }
      if (m.role === "user") {
        user = typeof m.content === "string" ? m.content : m.content.flatMap(b => b.type === "text" ? [b.text] : []).join(" ");
        break;
      }
    }
    if (found) send({ event: "settled", error, user: snippet(user), answer: snippet(answer) });
  });
}
