/**
 * workers.ts — one fresh child process per loop pass.
 *
 * A worker spawns the harness CLI headlessly in the repo, streams its output
 * into the loop log, and can be killed as a whole process group. Two kinds:
 *
 *   pi        `pi --mode json [--model M] <prompt>`      (event stream parsed)
 *   opencode  `opencode run --auto --format json [-m M] <prompt>`
 *
 * The model reference is passed straight through: pi takes `provider/id`
 * (optionally `:thinking-level`), opencode takes `provider/model#variant`.
 * A `:level` suffix is translated to `#level` for opencode.
 *
 * Failures never throw out of the stream handlers: a malformed event line is
 * dropped, a missing binary surfaces as a failed child.
 */

import { spawn } from "node:child_process";

export type WorkerKind = "pi" | "opencode";

export interface SpawnRequest {
  kind: WorkerKind;
  prompt: string;
  /** Provider-scoped model reference; undefined = the child's own default. */
  model?: string;
  cwd: string;
}

export interface ChildHandle {
  pid: number;
  /** Resolves when the process exits; never rejects. */
  done: Promise<{ code: number | null; signal: NodeJS.Signals | null }>;
  /** Signals the whole process group (the child and anything it spawned). */
  killGroup(signal: NodeJS.Signals): void;
  /** Detail of the last error event seen on the stream ("" when clean). */
  lastError(): string;
  /** One-line summary of the tool call in flight ("" when idle). */
  currentAction(): string;
}

/** Receives every human-readable line the child produced. */
export type LineSink = (line: string) => void;

/** Translate a pi-style model reference for opencode (`a/b:high` -> `a/b#high`). */
export function toOpenCodeModel(model: string): string {
  const m = model.match(/^(.*):([a-z]+)$/);
  return m ? `${m[1]}#${m[2]}` : model;
}

function actionSummary(toolName: string, args: Record<string, unknown>): string {
  if (toolName === "bash") return "bash: " + String(args.command ?? "").slice(0, 60);
  if (["read", "write", "edit"].includes(toolName)) {
    return `${toolName} ${String(args.path ?? "")}`;
  }
  if (toolName === "todo") {
    const action = String(args.action ?? "");
    if (action === "create") return `todo: create ${((args.tasks as unknown[]) ?? []).length} task(s)`;
    if (action === "update") return `todo: update ${String(args.subject ?? args.id ?? "")}`;
    return "todo: " + action;
  }
  const first = Object.values(args ?? {}).find((v) => typeof v === "string");
  return (toolName + " " + (first ?? "")).trim().slice(0, 80);
}

function messageText(content: unknown): string {
  if (typeof content === "string") return content;
  if (Array.isArray(content)) {
    return (content as Array<Record<string, unknown>>)
      .filter((b) => b.type === "text")
      .map((b) => String(b.text ?? ""))
      .join("");
  }
  return "";
}

export function spawnWorker(req: SpawnRequest, sink: LineSink): ChildHandle {
  let args: string[];
  if (req.kind === "pi") {
    args = ["--mode", "json"];
    if (req.model) args.push("--model", req.model);
    args.push(req.prompt);
  } else {
    args = ["run", "--auto", "--format", "json", "--archived"];
    if (req.model) args.push("-m", toOpenCodeModel(req.model));
    args.push(req.prompt);
  }
  const bin = req.kind;

  const proc = spawn(bin, args, {
    cwd: req.cwd,
    stdio: ["ignore", "pipe", "pipe"],
    detached: true, // own process group: timeout and stop kill the whole tree
  });

  const state = { lastError: "", currentAction: "" };

  const done = new Promise<{ code: number | null; signal: NodeJS.Signals | null }>(
    (resolve) => {
      proc.on("exit", (code, signal) => resolve({ code, signal: signal as NodeJS.Signals | null }));
      proc.on("error", () => resolve({ code: -1, signal: null }));
    },
  );

  if (proc.stdout) pump(proc.stdout, req.kind, sink, state);
  if (proc.stderr) {
    proc.stderr.setEncoding("utf8");
    proc.stderr.on("data", (chunk: string) => {
      for (const line of chunk.split("\n")) {
        const t = line.trim();
        if (t) sink(t.length > 300 ? t.slice(0, 300) : t);
      }
    });
  }

  return {
    pid: proc.pid ?? -1,
    done,
    killGroup: (signal) => {
      try {
        process.kill(-proc.pid!, signal);
      } catch {
        /* already gone */
      }
    },
    lastError: () => state.lastError,
    currentAction: () => state.currentAction,
  };
}

/** Read one stdout stream line by line and dispatch it. */
function pump(stream: NodeJS.ReadableStream, kind: WorkerKind, sink: LineSink, state: { lastError: string; currentAction: string }): void {
  let buf = "";
  stream.setEncoding("utf8");
  stream.on("data", (chunk: string) => {
    buf += chunk;
    let idx: number;
    while ((idx = buf.indexOf("\n")) >= 0) {
      const line = buf.slice(0, idx).replace(/\r$/, "");
      buf = buf.slice(idx + 1);
      handleLine(kind, line, sink, state);
    }
  });
  stream.on("end", () => {
    if (buf.trim()) handleLine(kind, buf, sink, state);
  });
}

function handleLine(kind: WorkerKind, line: string, sink: LineSink, state: { lastError: string; currentAction: string }): void {
  try {
    const stripped = line.trim();
    if (stripped.startsWith("{")) {
      const ev = JSON.parse(stripped) as Record<string, unknown>;
      if (ev && typeof ev.type === "string") {
        if (kind === "pi") handlePiEvent(ev, sink, state);
        else handleOpenCodeEvent(ev, sink, state);
        return;
      }
    }
    if (stripped) sink(stripped);
  } catch {
    /* never raise out of the stream */
  }
}

/** Consume one `pi --mode json` event; mirrors bin/ai-loop's handle_event. */
function handlePiEvent(ev: Record<string, unknown>, sink: LineSink, state: { lastError: string; currentAction: string }): void {
  switch (ev.type) {
    case "tool_execution_start":
      state.currentAction = actionSummary(String(ev.toolName ?? ""), (ev.args ?? {}) as Record<string, unknown>);
      break;
    case "tool_execution_end":
      state.currentAction = "";
      break;
    case "message_end": {
      const msg = (ev.message ?? {}) as Record<string, unknown>;
      if (msg.role === "assistant") {
        const text = messageText(msg.content).trim();
        if (text) sink("assistant: " + text.slice(0, 400));
      }
      break;
    }
    case "message_update": {
      const ame = (ev.assistantMessageEvent ?? {}) as Record<string, unknown>;
      if (ame.type === "error") {
        state.lastError = String(ame.error ?? ame.message ?? "unknown").slice(0, 200);
        sink("ERROR: " + state.lastError);
      }
      break;
    }
    case "auto_retry_start":
      sink(`retry ${String(ev.attempt)}/${String(ev.maxAttempts)}: ${String(ev.errorMessage ?? "")}`);
      break;
    case "auto_retry_end":
      if (ev.success === false) {
        state.lastError = String(ev.finalError ?? "").slice(0, 200);
        sink("ERROR: retry failed: " + state.lastError);
      }
      break;
    case "compaction_end":
      if (ev.aborted || ev.errorMessage) {
        state.lastError = state.lastError || String(ev.errorMessage ?? "aborted").slice(0, 200);
        sink("compaction problem: " + state.lastError);
      }
      break;
  }
}

/**
 * OpenCode's JSON event shape differs from pi's. Keep the parts that are
 * session content -- the assistant's text and its finished tool calls --
 * and drop the step bookkeeping; an error-ish event sets lastError.
 */
export function handleOpenCodeEvent(ev: Record<string, unknown>, sink: LineSink, state: { lastError: string; currentAction: string }): void {
  const type = String(ev.type ?? "");
  if (type.includes("error")) {
    state.lastError = String(ev.data ?? ev.error ?? type).slice(0, 200);
    sink("ERROR: " + state.lastError);
    return;
  }
  const part = (ev.part ?? {}) as Record<string, unknown>;
  if (type === "text") {
    const text = String(part.text ?? "").trim();
    if (text) sink("assistant: " + text.slice(0, 400));
    return;
  }
  if (type === "tool_use") {
    const st = (part.state ?? {}) as Record<string, unknown>;
    const status = String(st.status ?? "");
    if (status !== "completed" && status !== "error") return; // only the finished call
    const summary = actionSummary(String(part.tool ?? "?"), (st.input ?? {}) as Record<string, unknown>);
    sink(status === "error" ? `ERROR: tool ${summary}` : `tool: ${summary}`);
  }
}