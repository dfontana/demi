// Spike S3 probe extension: appends one JSON line per session_start / session_shutdown
// to $DEMI_SESSION_TRACE so a supervisor can learn the *current* session file of an
// interactive Pi (after /new, /resume, /fork, /clone) without scraping the TUI.
import { appendFileSync } from "node:fs";

export default function (pi: any) {
	const trace = process.env.DEMI_SESSION_TRACE;
	if (!trace) return;
	const write = (rec: Record<string, unknown>) =>
		appendFileSync(trace, JSON.stringify({ t: Date.now(), pid: process.pid, ...rec }) + "\n");
	pi.on("session_start", async (event: any, ctx: any) => {
		write({
			event: "session_start",
			reason: event.reason,
			previousSessionFile: event.previousSessionFile,
			sessionFile: ctx.sessionManager.getSessionFile(),
			sessionId: ctx.sessionManager.getSessionId(),
			mode: ctx.mode,
		});
	});
	pi.on("session_shutdown", async (_event: any, ctx: any) => {
		write({ event: "session_shutdown", sessionFile: ctx.sessionManager.getSessionFile() });
	});
}
