/**
 * loop — run ai-loop / qa-loop from opencode.
 *
 * The deterministic core is shared with the pi extension, not copied: the
 * engine (the pass state machine), the workers (one fresh child process per
 * pass) and the prompts all live in
 * configs/pi/.pi/agent/extensions/loop/. This file is only the opencode
 * adapter: it registers the same slash commands as the pi extension and runs
 * one Engine per loop. The model never drives the loop — orchestration costs
 * no tokens; only the passes themselves do.
 *
 * USAGE (in any opencode session):
 *   /ai-loop [--model <ref>] [repo_dir] [directive words...]
 *   /qa-loop [--model <ref>] [repo_dir] [url] [directive words...]
 *   /loop-note <text>  /loop-pause  /loop-resume  /loop-stop  /loop-status
 *
 * Arguments are told apart by shape (the pi extension's parser, imported
 * below): an existing directory is the repo, an http(s) URL is the app under
 * test (qa), a provider/id token is the model reference forwarded to every
 * child, any other text joins the directive. Unset model = the child's own
 * default. repo_dir defaults to the project directory.
 *
 * The session that ran the command is where status lands: the loop posts a
 * line when it starts and when it stops. The agent can inspect or steer a
 * running loop with the loop_status and loop_note tools. Notes reach the
 * NEXT pass (the engine re-reads the queue before building each prompt): one
 * note is injected inline, two or more become plan files in specs/todo/
 * (same rules as the pi extension and the Python original).
 *
 * WORKERS. /ai-loop defaults to pi children, /qa-loop to opencode children
 * (the browse MCP lives in opencode's global config). LOOP_WORKER=pi|opencode
 * overrides. Env knobs keep their old names: AI_LOOP_TIMEOUT, AI_LOOP_PAUSE,
 * AI_LOOP_MAX_COMMITS, AI_LOOP_REFACTOR_EVERY_COMMITS, QA_LOOP_* winning over
 * AI_LOOP_*. The log file is the same one the pi extension writes.
 *
 * Not ported (opencode has no hook for these yet): live /model forwarding and
 * typing-anywhere input capture. Use --model and /loop-note instead.
 */

import { Plugin } from "@opencode/plugin";
import { appendFileSync, mkdirSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import {
  AI_BASE_PROMPT,
  QA_BASE_PROMPT,
  aiIssueFraming,
  qaIssueFraming,
  qaUrlBlock,
} from "../../../../../pi/.pi/agent/extensions/loop/prompts.ts";
import {
  Engine,
  knobsFromEnv,
} from "../../../../../pi/.pi/agent/extensions/loop/engine.ts";
import type { ProfileConfig } from "../../../../../pi/.pi/agent/extensions/loop/engine.ts";
// The argument parser lives in the pi adapter; importing it keeps both
// harnesses parsing arguments the same way. Its pi-only imports are types,
// erased at load time.
import { parseLoopArgs } from "../../../../../pi/.pi/agent/extensions/loop/index.ts";

interface Invocation {
  sessionID: string;
  prompt: { text?: string; [key: string]: unknown };
  delivery: "steer" | "queue";
}

interface ActiveLoop {
  engine: Engine;
  label: string;
  repo: string;
  logFile: string | null;
  startedAt: number;
  state: { lastStatus: string };
  report: (text: string) => Promise<void>;
}

let active: ActiveLoop | null = null;

function profileFor(kind: "ai" | "qa", url: string): ProfileConfig {
  if (kind === "qa") {
    return {
      name: "qa-loop",
      basePrompt: QA_BASE_PROMPT,
      issueFraming: qaIssueFraming,
      refactorEnabled: false,
      reviewSkill: null,
      appUrl: url,
      urlBlock: qaUrlBlock(url),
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

/** One status line into the session that ran the command; never throws. */
function makeReporter(ctx: unknown, inv: Invocation): (text: string) => Promise<void> {
  return async (text: string) => {
    try {
      await (ctx as { session: { prompt: (req: Record<string, unknown>) => Promise<unknown> } }).session.prompt({
        ...inv.prompt,
        sessionID: inv.sessionID,
        text,
        delivery: inv.delivery,
      });
    } catch {
      /* the session may be closed or deleted; the log file keeps the record */
    }
  };
}

function statusText(): string {
  if (!active) return "no loop is running";
  const e = active.engine;
  const minutes = Math.max(1, Math.round((Date.now() - active.startedAt) / 60000));
  const max = knobsFromEnv(active.label).maxCommits;
  const action = e.currentAction();
  const lines = [
    `${active.label} on ${active.repo}`,
    `run #${e.runNo}, ${e.totalCommits}/${max} commits, ${e.noteCount()} note(s) queued`,
    `status: ${active.state.lastStatus}`,
    `worker ${e.getWorker()}, model ${e.getModel() ?? "child default"}, up ${minutes} min`,
  ];
  if (action) lines.push(`in flight: ${action}`);
  lines.push(active.logFile ? `log: ${active.logFile}` : "log: memory only");
  return lines.join("\n");
}

/** Drop a leading command name from the raw command text, if present. */
function commandWords(text: string, name: string): string[] {
  const words = String(text ?? "").split(/\s+/).filter(Boolean);
  if (words[0] === name || words[0] === `/${name}`) words.shift();
  return words;
}

const launch = async (ctx: unknown, kind: "ai" | "qa", name: string, inv: Invocation) => {
  const say = makeReporter(ctx, inv);
  if (active) {
    await say(`a loop is already running (${active.label} on ${active.repo}); use /loop-stop first`);
    return;
  }
  const parsed = parseLoopArgs(commandWords(inv.prompt.text ?? "", name));
  const repo = parsed.repo ?? (ctx as { location?: { directory?: string } }).location?.directory ?? process.cwd();
  const profile = profileFor(kind, parsed.url ?? "");
  const knobs = knobsFromEnv(profile.name);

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
  const log = (text: string) => {
    if (logFile) {
      appendFileSync(logFile, `[${new Date().toISOString().slice(0, 19).replace("T", " ")}] ${text}\n`);
    }
  };

  const state = { lastStatus: "starting" };
  const engine = new Engine({
    repo,
    profile,
    knobs,
    directive: parsed.directives.join(" "),
    model: parsed.model,
    worker: process.env.LOOP_WORKER || undefined,
    log,
    error: (text) => log("ERROR " + text),
    status: (text) => {
      state.lastStatus = text;
    },
    chatLine: log,
  });
  const mine: ActiveLoop = {
    engine,
    label: profile.name,
    repo,
    logFile,
    startedAt: Date.now(),
    state,
    report: say,
  };
  active = mine;

  await say(
    `${profile.name} started in ${repo} (worker ${engine.getWorker()}`
    + (parsed.model ? `, model ${parsed.model}` : "")
    + `). Log: ${logFile ?? "memory only"}.`
    + " Steering: /loop-note <text>. Status: /loop-status. Stop: /loop-stop.",
  );

  engine.run().then((notice) => {
    if (active === mine) active = null;
    if (notice) say(`${profile.name} stopped: ${notice}`);
    else say(`${profile.name} stopped (run #${engine.runNo}, ${engine.totalCommits}/${knobs.maxCommits} commits)`);
  }).catch((e) => {
    if (active === mine) active = null;
    say(`${profile.name} crashed: ${String(e)}`);
  });
};

export default Plugin.define({
  id: "loop",
  async setup(ctx) {
    await ctx.command.transform((editor) => {
      editor.add({
        name: "ai-loop",
        description: "Run the improvement loop on a repo: one fresh pass per iteration, draft PR at the commit cap",
        execute: (inv: Invocation) => launch(ctx, "ai", "ai-loop", inv),
      });
      editor.add({
        name: "qa-loop",
        description: "Run the QA loop: fix one open issue, explore the app as a new user, file every concern",
        execute: (inv: Invocation) => launch(ctx, "qa", "qa-loop", inv),
      });
      editor.add({
        name: "loop-note",
        description: "Queue a steering note for the next loop pass",
        execute: async (inv: Invocation) => {
          const say = makeReporter(ctx, inv);
          if (!active) {
            await say("no loop is running");
            return;
          }
          let text = String(inv.prompt.text ?? "").trim();
          text = text.replace(/^\/?loop-note\b/, "").trim();
          if (!text) {
            await say("usage: /loop-note <text>");
            return;
          }
          active.engine.queueNote(text);
          await say(`note queued (${active.engine.noteCount()} total); it reaches the next pass`);
        },
      });
      editor.add({
        name: "loop-stop",
        description: "Stop the running loop (kills the current pass)",
        execute: async (inv: Invocation) => {
          const say = makeReporter(ctx, inv);
          if (!active) {
            await say("no loop is running");
            return;
          }
          active.engine.requestStop();
          await say("loop stopping; the running pass is killed");
        },
      });
      editor.add({
        name: "loop-pause",
        description: "Do not start the next pass until resumed",
        execute: async (inv: Invocation) => {
          const say = makeReporter(ctx, inv);
          if (!active) {
            await say("no loop is running");
            return;
          }
          active.engine.requestPause(true);
          await say("the current pass finishes; no new pass starts until /loop-resume");
        },
      });
      editor.add({
        name: "loop-resume",
        description: "Resume a paused loop",
        execute: async (inv: Invocation) => {
          const say = makeReporter(ctx, inv);
          if (!active) {
            await say("no loop is running");
            return;
          }
          active.engine.requestPause(false);
          await say("resumed");
        },
      });
      editor.add({
        name: "loop-status",
        description: "Show the running loop's state and log path",
        execute: async (inv: Invocation) => {
          await makeReporter(ctx, inv)(statusText());
        },
      });
    });

    await ctx.tool.transform((editor) => {
      editor.add({
        name: "loop_status",
        description: "Show the running ai-loop/qa-loop: run number, commits, queued notes, live status and log path.",
        input: { type: "object", properties: {}, additionalProperties: false },
        execute: async () => ({ content: statusText() }),
      });
      editor.add({
        name: "loop_note",
        description: "Queue a steering note for the next pass of the running loop. Use it when the user asks the "
          + "loop to focus on something. The note reaches the next pass, never the one in flight.",
        input: {
          type: "object",
          properties: { text: { type: "string", description: "The note, in the user's words." } },
          required: ["text"],
          additionalProperties: false,
        },
        execute: async (input: unknown) => {
          const text = String((input as { text?: string }).text ?? "").trim();
          if (!active) return { content: "No loop is running." };
          if (!text) return { content: "Empty note ignored." };
          active.engine.queueNote(text);
          return { content: `Note queued (${active.engine.noteCount()} total); it reaches the next pass.` };
        },
      });
    });

    return () => {
      if (active) active.engine.requestStop();
    };
  },
});