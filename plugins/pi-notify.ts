/** Opt in with: pi -e /absolute/path/to/pi-notify.ts. No transcript is read from disk. */
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";

const snippet = (s: string) => Array.from(s.replace(/[\u0000-\u001f\u007f-\u009f]+/g, " ").trim()).slice(0, 100).join("");

export default function (pi: ExtensionAPI) {
  if (!process.env.NUI_YALIJ_TERMINAL || !process.stdout.isTTY) return;
  const send = (payload: object) => {
    // One bounded terminal string. Escape the OSC parameter separator inside the JSON.
    const wire = JSON.stringify(payload).replaceAll(";", "\\u003b");
    process.stdout.write("\x1b]777;nui-agent;pi;" + wire + "\x07");
  };
  pi.on("session_start", () => { send({ event: "start" }); });
  pi.on("session_shutdown", () => { send({ event: "end" }); });
  pi.on("agent_settled", (event, ctx) => {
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
