/**
 * loop — run ai-loop / qa-loop inside pi instead of a curses process.
 *
 * WHY. bin/ai-loop and bin/qa-loop were standalone Python TUIs wrapping
 * `pi --mode json`. Pi is the better harness and UI, so the loop becomes an
 * extension here: one background driver task per session, one fresh child
 * process per pass, serial by construction. The model never drives the loop —
 * orchestration costs no tokens; only the passes themselves do.
 *
 * USAGE (in a pi session on the repo you want to improve):
 *   /ai-loop [--model <model_ref>] [repo_dir] [model_ref] [directive words...]
 *   /qa-loop [--model <model_ref>] [repo_dir] [url] [model_ref] [directive words...]
 *   /loop-note <text>     queue a steering note (plain text works too)
 *   /loop-pause / /loop-resume / /loop-stop / /loop-status
 *
 * Arguments are told apart by shape: an existing directory is the repo, an
 * http(s) URL is the app under test (qa), a provider/id-looking token is the
 * model reference forwarded to every child (`openrouter/auto`,
 * `openrouter/anthropic/claude-sonnet-4`, `llamacpp-auto/auto:high`), any
 * other text joins the directive. Unset model = the child's own default.
 *
 * MODEL SWITCH. While a loop runs, `/model <ref>` moves the main session to
 * the chosen model and this extension forwards it to the next loop passes.
 * The running pass is never interrupted; the change lands on the next one.
 *
 * STEERING. While a pass runs, typed input is captured as a note. Notes reach
 * the NEXT pass: the driver re-reads the queue before building each prompt,
 * so nothing is lost and the running child is never disturbed. One note is
 * injected inline; two or more become plan files under specs/todo/ with one
 * spec commit (same rules as the Python original).
 *
 * VIEW. The footer status line is the summary (run, state, commits, notes).
 * The widget above the editor is the window into the loop: the tail of
 * everything logged — loop lines, the child's messages, tool calls and
 * errors, your notes — plus the tool action in flight while a pass runs.
 *
 * WORKERS. /ai-loop defaults to pi children, /qa-loop to opencode children
 * (the browse MCP lives in opencode's global config). LOOP_WORKER=pi|opencode
 * overrides. Env knobs keep their old names: AI_LOOP_TIMEOUT, AI_LOOP_PAUSE,
 * AI_LOOP_MAX_COMMITS, AI_LOOP_REFACTOR_EVERY_COMMITS, QA_LOOP_* winning over
 * AI_LOOP_*.
 */

import { appendFileSync, mkdirSync, statSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { Engine, knobsFromEnv } from "./engine.ts";
import type { ProfileConfig } from "./engine.ts";
import { AI_BASE_PROMPT, QA_BASE_PROMPT, aiIssueFraming, qaIssueFraming, qaUrlBlock } from "./prompts.ts";

const MODEL_RE = /^[A-Za-z0-9][A-Za-z0-9._-]*(?:\/[A-Za-z0-9][A-Za-z0-9._:#-]*)+$/;
const URL_RE = /^https?:\/\//;

interface ParsedArgs {
  repo?: string;
  url?: string;
  model?: string;
  directives: string[];
}

/** Split args: --model -> model, directory -> repo, URL -> app, provider/id -> model. */
export function parseLoopArgs(words: string[]): ParsedArgs {
  const out: ParsedArgs = { directives: [] };
  for (let i = 0; i < words.length; i++) {
    const w = words[i];
    if (w === "--model" && i + 1 < words.length) {
      out.model = words[++i];
    } else if (w.startsWith("--model=")) {
      out.model = w.slice("--model=".length);
    } else if (!out.repo && isDir(w)) out.repo = w;
    else if (!out.url && URL_RE.test(w)) out.url = w;
    else if (!out.model && MODEL_RE.test(w)) out.model = w;
    else out.directives.push(w);
  }
  return out;
}

function isDir(p: string): boolean {
  try {
    return statSync(p).isDirectory();
  } catch {
    return false;
  }
}

interface ActiveLoop {
  engine: Engine;
  statusTimer: NodeJS.Timeout;
  label: string;
}

let active: ActiveLoop | null = null;

function profileFor(kind: "ai" | "qa", parsed: ParsedArgs): ProfileConfig {
  if (kind === "qa") {
    return {
      name: "qa-loop",
      basePrompt: QA_BASE_PROMPT,
      issueFraming: qaIssueFraming,
      refactorEnabled: false,
      reviewSkill: null,
      appUrl: parsed.url ?? "",
      urlBlock: qaUrlBlock(parsed.url ?? ""),
      requireGithub: true,
      ensureQaLabel: true,
      skillDirCommit: { dir: ".agents", message: "qa-loop: run-app skill update" },
      defaultWorker: process.env.LOOP_WORKER === "pi" ? "pi" : "opencode",
    };
  }
  return {
    name: "ai-loop",
    basePrompt: AI_BASE_PROMPT,
    issueFraming: aiIssueFraming,
    refactorEnabled: true,
    reviewSkill: "/skill:zeachco-code-review",
    defaultWorker: process.env.LOOP_WORKER === "opencode" ? "opencode" : "pi",
  };
}

export default function (pi: ExtensionAPI) {
  const launch = async (kind: "ai" | "qa", args: string, ctx: { cwd: string; ui: any; [k: string]: any }) => {
    if (active) {
      ctx.ui.notify(`a loop is already running (${active.label}); use /loop-stop first`, "warning");
      return;
    }
    const parsed = parseLoopArgs(args.split(/\s+/).filter(Boolean));
    const repo = parsed.repo ?? ctx.cwd;
    const profile = profileFor(kind, parsed);

    const logDir = path.join(
      process.env.XDG_STATE_HOME || path.join(os.homedir(), ".local", "state"),
      profile.name,
    );
    let logFile: string | null = null;
    try {
      mkdirSync(logDir, { recursive: true });
      logFile = path.join(logDir, repo.replace(/[/ ]/g, "_").replace(/^_+/, "") + ".log");
    } catch {
      /* logging stays memory-only */
    }
    const ring: string[] = [];
    const log = (text: string) => {
      ring.push(text);
      if (ring.length > 2000) ring.splice(0, ring.length - 2000);
      if (logFile) appendFileSync(logFile, `[${new Date().toISOString().slice(0, 19).replace("T", " ")}] ${text}\n`);
    };
    const error = (text: string) => log("ERROR " + text);

    // The widget above the editor: the tail of the ring (loop lines, child
    // output, notes) plus the tool action in flight. The status line stays
    // the summary; this is the content.
    const WIDGET_TAIL = 6;
    const SPINNER = ["-", "\\", "|", "/"];
    let spin = 0;
    const clip = (text: string) => (text.length > 160 ? text.slice(0, 159) + "…" : text);
    const renderWidget = () => {
      if (!ctx.hasUI) return;
      const lines = ring.slice(-WIDGET_TAIL).map(clip);
      if (engine.isActive()) {
        const action = engine.currentAction();
        const frame = SPINNER[spin++ % SPINNER.length];
        lines.push(action ? `${frame} ${clip(action)}` : `${frame} thinking…`);
      }
      ctx.ui.setWidget("loop", lines);
    };

    const workerOverride = process.env.LOOP_WORKER || undefined;
    const engine = new Engine({
      repo,
      profile,
      knobs: knobsFromEnv(profile.name),
      directive: parsed.directives.join(" "),
      model: parsed.model,
      worker: workerOverride,
      log,
      error,
      status: (text) => ctx.ui.setStatus("loop", text),
      chatLine: (line) => { log(line); renderWidget(); },
    });
    const maxCommits = knobsFromEnv(profile.name).maxCommits;

    const refreshStatus = () => {
      const state = engine.isActive() ? "running" : "stopped";
      ctx.ui.setStatus("loop",
        `${profile.name} #${engine.runNo} · ${state} · commits ${engine.totalCommits}`
        + `/${maxCommits} · notes ${engine.noteCount()} · model ${engine.getModel() ?? "default"}`);
      renderWidget();
    };
    const statusTimer = setInterval(refreshStatus, 1000);
    statusTimer.unref?.();
    active = { engine, statusTimer, label: profile.name };

    ctx.ui.notify(`${profile.name} started in ${repo} (worker ${engine.getWorker()})`
      + (parsed.model ? `, model ${parsed.model}` : "") + ". Type a note at any time.", "info");

    engine.run().then((notice) => {
      clearInterval(statusTimer);
      active = null;
      ctx.ui.setWidget("loop", undefined);
      if (notice) ctx.ui.notify(notice, "error");
      else ctx.ui.notify(`${profile.name} stopped`, "info");
    }).catch((e) => {
      clearInterval(statusTimer);
      active = null;
      ctx.ui.setWidget("loop", undefined);
      ctx.ui.notify(`${profile.name} crashed: ${String(e)}`, "error");
    });
  };

  pi.registerCommand("ai-loop", {
    description: "Run the improvement loop on this repo (fresh pass per iteration)",
    getArgumentCompletions: (prefix: string) => {
      const items = ["openrouter/auto", "llamacpp-auto/auto"]
        .filter((v) => v.startsWith(prefix))
        .map((v) => ({ value: v, label: v }));
      return items.length ? items : null;
    },
    handler: (args, ctx) => launch("ai", args, ctx),
  });
  pi.registerCommand("qa-loop", {
    description: "Run the QA loop (file issues, explore the app; opencode workers)",
    handler: (args, ctx) => launch("qa", args, ctx),
  });

  pi.registerCommand("loop-note", {
    description: "Queue a steering note for the next loop pass",
    handler: (args, ctx) => {
      if (!active) return ctx.ui.notify("no loop is running", "warning");
      const text = String(args ?? "").trim();
      if (!text) return ctx.ui.notify("usage: /loop-note <text>", "warning");
      active.engine.queueNote(text);
      ctx.ui.notify(`note queued (${active.engine.noteCount()} total)`, "info");
    },
  });
  pi.registerCommand("loop-stop", {
    description: "Stop the loop (kills the running pass)",
    handler: (_args, ctx) => {
      if (!active) return ctx.ui.notify("no loop is running", "warning");
      active.engine.requestStop();
      ctx.ui.notify("loop stopping…", "info");
    },
  });
  pi.registerCommand("loop-pause", {
    description: "Do not start the next pass until resumed",
    handler: (_args, ctx) => {
      if (!active) return ctx.ui.notify("no loop is running", "warning");
      active.engine.requestPause(true);
      ctx.ui.notify("the current pass finishes; no new pass starts", "info");
    },
  });
  pi.registerCommand("loop-resume", {
    description: "Resume a paused loop",
    handler: (_args, ctx) => {
      if (!active) return ctx.ui.notify("no loop is running", "warning");
      active.engine.requestPause(false);
      ctx.ui.notify("resumed", "info");
    },
  });
  pi.registerCommand("loop-status", {
    description: "Show the loop's run number, commits and queued notes",
    handler: (_args, ctx) => {
      if (!active) return ctx.ui.notify("no loop is running", "warning");
      const e = active.engine;
      ctx.ui.notify(`run #${e.runNo} · ${e.totalCommits} commits · ${e.noteCount()} note(s) queued`, "info");
    },
  });

  // `/model <ref>` while a loop runs: the main session moves natively and the
  // loop forwards the same model to its next passes.
  pi.on("model_select", (event) => {
    if (!active || !event.model) return;
    active.engine.setModel(`${event.model.provider}/${event.model.id}`);
  });

  // Steering capture: while a loop runs, plain typed input becomes a note.
  pi.on("input", (event, ctx) => {
    if (!active) return undefined;
    if (event.source !== "interactive") return undefined;
    const text = event.text.trim();
    if (!text) return undefined;
    // Let pi's built-in model command through instead of queueing it as a note.
    if (/^\/model\b/.test(text)) return undefined;
    active.engine.queueNote(text);
    ctx.ui.notify(`note queued for the next pass (${active.engine.noteCount()} total)`, "info");
    return { action: "handled" };
  });

  pi.on("session_shutdown", () => {
    if (active) {
      clearInterval(active.statusTimer);
      active.engine.requestStop();
      active = null;
    }
  });
}