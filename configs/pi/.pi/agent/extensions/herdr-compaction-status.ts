// Companion to herdr-agent-state.ts (installed by herdr, managed by herdr).
//
// herdr-agent-state.ts reports pi's state over herdr's socket API, but only
// tracks agent_start / agent_settled / herdr:blocked. While pi is compacting
// (auto-compaction or /compact) the state it reports is stale: between turns
// the pane shows "idle" even though pi is summarizing context for a long
// model call.
//
// pi already reports compaction through its OSC 7501 program-status channel
// (state=working, msg="Compacting context"), but herdr does not implement
// that protocol, so the socket channel is the only one herdr sees.
//
// This extension reports the same "working" state with an explicit label
// while compaction runs, then re-publishes the base state when it ends.
// It shares the "herdr:pi" source and seq scheme with herdr-agent-state.ts,
// so both reporters interleave as one logical reporter on this pane.
//
// Per the header of herdr-agent-state.ts, custom hooks live beside the
// managed file instead of editing it. This file is owned by the dotfiles
// repo; herdr updates do not touch it.
// @ts-nocheck

import net from "node:net";
import path from "node:path";

const HERDR_ENV = process.env.HERDR_ENV;
const socketPath = process.env.HERDR_SOCKET_PATH;
const socketEndpoint =
  process.platform === "win32" && socketPath ? `\\\\.\\pipe\\${socketPath}` : socketPath;
const paneId = process.env.HERDR_PANE_ID;
const source = "herdr:pi";

function enabled() {
  return HERDR_ENV === "1" && !!socketPath && !!paneId;
}

function sendRequestAttempt(request: unknown, timeoutMs: number): Promise<boolean> {
  if (!enabled()) {
    return Promise.resolve(true);
  }

  return new Promise((resolve) => {
    let done = false;
    let timeout: ReturnType<typeof setTimeout> | undefined;
    const finish = (delivered: boolean) => {
      if (done) return;
      done = true;
      if (timeout) {
        clearTimeout(timeout);
      }
      socket.destroy();
      resolve(delivered);
    };

    const socket = net.createConnection(socketEndpoint!);
    socket.on("error", () => finish(false));
    socket.on("connect", () => socket.write(`${JSON.stringify(request)}\n`));
    socket.on("data", () => finish(true));
    socket.on("end", () => finish(false));
    timeout = setTimeout(() => finish(false), timeoutMs);
    timeout.unref?.();
  });
}

async function sendRequest(request: unknown): Promise<void> {
  if (await sendRequestAttempt(request, 500)) {
    return;
  }
  await sendRequestAttempt(request, 1500);
}

type AgentState = "working" | "blocked" | "idle";

type QueuedState = {
  state: AgentState;
  message?: string;
  seq: number;
};

let reportSeq = Date.now() * 1000;
let currentAgentSessionId: string | undefined;
let currentAgentSessionPath: string | undefined;

function nextReportSeq(): number {
  reportSeq += 1;
  return reportSeq;
}

function updateSessionRef(ctx: any): void {
  try {
    const file = ctx?.sessionManager?.getSessionFile?.();
    currentAgentSessionPath =
      typeof file === "string" &&
      (path.posix.isAbsolute(file) || path.win32.isAbsolute(file))
        ? file
        : undefined;
  } catch {
    currentAgentSessionPath = undefined;
  }

  try {
    const id = ctx?.sessionManager?.getSessionId?.();
    currentAgentSessionId = typeof id === "string" && id.length > 0 ? id : undefined;
  } catch {
    currentAgentSessionId = undefined;
  }
}

function withSessionRef(params: Record<string, unknown>): Record<string, unknown> {
  if (currentAgentSessionPath) {
    return { ...params, agent_session_path: currentAgentSessionPath };
  }
  if (currentAgentSessionId) {
    return { ...params, agent_session_id: currentAgentSessionId };
  }
  return params;
}

function sendState(state: AgentState, message?: string, seq = nextReportSeq()): Promise<void> {
  return sendRequest({
    id: `${source}:${Date.now()}:${Math.random().toString(36).slice(2)}`,
    method: "pane.report_agent",
    params: withSessionRef({
      pane_id: paneId,
      source,
      agent: "pi",
      state,
      message,
      seq,
    }),
  });
}

let sendInFlight = false;
let queuedState: QueuedState | undefined;

function queueState(state: AgentState, message?: string): void {
  queuedState = { state, message, seq: nextReportSeq() };
  if (!sendInFlight) {
    void drainStateQueue();
  }
}

async function drainStateQueue(): Promise<void> {
  if (sendInFlight) {
    return;
  }

  sendInFlight = true;
  try {
    while (queuedState) {
      const next = queuedState;
      queuedState = undefined;
      await sendState(next.state, next.message, next.seq);
    }
  } finally {
    sendInFlight = false;
    if (queuedState) {
      void drainStateQueue();
    }
  }
}

// Mirrors pi's own TUI labels for the compaction banner.
function compactLabel(reason: unknown): string {
  if (reason === "manual") {
    return "Compacting context...";
  }
  if (reason === "overflow") {
    return "Context overflow, auto-compacting...";
  }
  return "Auto-compacting...";
}

export default function (pi) {
  if (!enabled()) {
    return;
  }

  let agentActive = false;
  let compacting = false;
  let compactMessage: string | undefined;
  let blockedCount = 0;
  let blockedMessage: string | undefined;
  let lastState: AgentState | undefined;
  let lastMessage: string | undefined;
  let rootSession = false;

  function desiredState() {
    if (blockedCount > 0) {
      return { state: "blocked" as const, message: blockedMessage };
    }
    if (compacting) {
      return { state: "working" as const, message: compactMessage };
    }
    if (agentActive) {
      return { state: "working" as const, message: undefined };
    }
    return { state: "idle" as const, message: undefined };
  }

  function publishState(force = false): void {
    const next = desiredState();
    if (!force && next.state === lastState && next.message === lastMessage) {
      return;
    }
    lastState = next.state;
    lastMessage = next.message;
    queueState(next.state, next.message);
  }

  function endCompaction(): void {
    if (!compacting) {
      return;
    }
    compacting = false;
    compactMessage = undefined;
    // Re-publish the base state: working if the run is still active, idle
    // if compaction ran between turns. herdr-agent-state.ts holds the same
    // base state, so this only heals missed events.
    publishState();
  }

  pi.on("session_start", async (_event, ctx) => {
    // TUI only, same gate as herdr-agent-state.ts: RPC/JSON/print modes are
    // headless and not what herdr is displaying.
    if (ctx?.mode !== "tui") {
      return;
    }
    rootSession = true;
    updateSessionRef(ctx);
    // A reload can replace extensions mid-run; sync with reality.
    agentActive = ctx?.isIdle?.() === false;
    publishState(true);
  });

  pi.on("agent_start", (_event, ctx) => {
    if (!rootSession) {
      return;
    }
    updateSessionRef(ctx);
    agentActive = true;
    publishState();
  });

  pi.on("agent_settled", (_event, ctx) => {
    if (!rootSession || ctx?.isIdle?.() !== true) {
      return;
    }
    agentActive = false;
    publishState();
  });

  pi.events.on("herdr:blocked", (data) => {
    if (!rootSession) {
      return;
    }
    if (!data?.active) {
      blockedCount = Math.max(0, blockedCount - 1);
      if (blockedCount === 0) {
        blockedMessage = undefined;
      }
      publishState();
      return;
    }

    blockedCount += 1;
    blockedMessage = data.label;
    publishState();
  });

  pi.on("session_before_compact", (event, _ctx) => {
    if (!rootSession) {
      return;
    }
    compacting = true;
    compactMessage = compactLabel(event?.reason);
    publishState();
    // Safety net: if another extension cancels the compaction, the end
    // events may not fire and the abort is the signal to drop the label.
    event?.signal?.addEventListener?.("abort", endCompaction, { once: true });
  });

  pi.on("session_compact", (_event, _ctx) => {
    if (!rootSession) {
      return;
    }
    endCompaction();
  });

  pi.on("session_compact_failed", (_event, _ctx) => {
    if (!rootSession) {
      return;
    }
    endCompaction();
  });
}
