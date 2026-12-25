/**
 * test_engine.mjs — headless smoke tests for the loop extension's engine.
 *
 * Run:  node --test ~/dotfiles/tests/loop/
 *
 * The real worker spawns pi/opencode children; these tests inject a fake
 * child that exits immediately, so the state machine (tree check, note
 * queue, specs/todo, commit counting, timeout) is exercised without any
 * model call. Mirrors the behavioural tests of the Python original in
 * tests/ai-loop/test_ai_loop.py.
 *
 * Control channel: the spawn hook receives each launch and may call
 * eng.requestStop() — the engine finishes the current pass, then stops.
 */

import test from "node:test";
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync, readdirSync, readFileSync, existsSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { Engine, slugify } from "../../configs/pi/.pi/agent/extensions/loop/engine.ts";
import { parseLoopArgs } from "../../configs/pi/.pi/agent/extensions/loop/index.ts";
import { handleOpenCodeEvent } from "../../configs/pi/.pi/agent/extensions/loop/workers.ts";

// ------------------------------------------------------------- helpers ----

function makeRepo() {
  const dir = mkdtempSync(path.join(tmpdir(), "loop-test-"));
  const g = (...args) => execFileSync("git", args, { cwd: dir, stdio: "pipe" });
  g("init", "-q");
  g("config", "user.email", "t@t");
  g("config", "user.name", "t");
  writeFileSync(path.join(dir, "README.md"), "# hi\n");
  g("add", "-A");
  g("commit", "-qm", "init");
  return dir;
}

const gitLog = (repo) => execFileSync("git", ["log", "--format=%s"], { cwd: repo, encoding: "utf8" });

/**
 * Build an engine over `repo` whose children are fakes.
 * onSpawn(req, index) runs at every launch; its return value configures the
 * fake child ({ ms, code, signal, commit, dirty }).
 */
function harness(repo, { knobs = {}, onSpawn } = {}) {
  const logLines = [];
  const prompts = [];
  const models = [];
  const kills = [];
  let eng = null;
  const engine = new Engine({
    repo,
    profile: {
      name: "ai-loop",
      basePrompt: "BASE PROMPT",
      issueFraming: (i) => i,
      refactorEnabled: true,
      reviewSkill: null,
      defaultWorker: "pi",
    },
    knobs: { timeoutSec: 3600, pauseSec: 0, refactorEveryCommits: 0, maxCommits: 100, ...knobs },
    directive: "",
    log: (t) => logLines.push(t),
    error: (t) => logLines.push("ERROR " + t),
    status: () => {},
    chatLine: () => {},
    spawn: (req) => {
      prompts.push(req.prompt);
      models.push(req.model);
      const opts = onSpawn ? onSpawn(eng, req, prompts.length) : {};
      const done = new Promise((resolve) => {
        setTimeout(() => {
          try {
            if (opts.commit) {
              writeFileSync(path.join(repo, `change-${prompts.length}.txt`), String(Math.random()));
              execFileSync("git", ["add", "-A"], { cwd: repo });
              execFileSync("git", ["commit", "-qm", "fake pass commit"], { cwd: repo });
            }
            if (opts.dirty) writeFileSync(path.join(repo, "leftover.txt"), "x");
          } catch (e) {
            // Surface harness errors instead of hanging the engine's await.
            console.error("harness child error:", e);
          }
          resolve({ code: opts.signal ? null : (opts.code ?? 0), signal: opts.signal ?? null });
        }, opts.ms ?? 1);
      });
      return {
        pid: 4242,
        done,
        killGroup: (sig) => kills.push(sig),
        lastError: () => "",
        currentAction: () => "",
      };
    },
  });
  eng = engine;
  return { engine, logLines, prompts, models, kills };
}

// ---------------------------------------------------------------- tests ---

test("slugify matches the python behaviour", () => {
  assert.equal(slugify("Fix the BUG! now!!"), "fix-the-bug-now");
  assert.equal(slugify("???"), "note");
});

test("opencode events become session-content lines", () => {
  const lines = [];
  const state = { lastError: "", currentAction: "" };
  const sink = (l) => lines.push(l);
  const ev = (type, part) => handleOpenCodeEvent({ type, part }, sink, state);
  ev("step_start", { type: "step-start" });                      // bookkeeping: dropped
  ev("text", { type: "text", text: "hello from the worker" });   // content
  ev("tool_use", { type: "tool", tool: "shell", state: { status: "running" } }); // not finished: dropped
  ev("tool_use", { type: "tool", tool: "shell", state: { status: "completed", input: { command: "git status" } } });
  ev("step_finish", { type: "step-finish" });                     // bookkeeping: dropped
  handleOpenCodeEvent({ type: "error", data: "boom" }, sink, state); // error fields sit at the top level
  assert.deepEqual(lines, [
    "assistant: hello from the worker",
    "tool: shell git status",
    "ERROR: boom",
  ]);
  assert.equal(state.lastError, "boom");
});

test("parseLoopArgs splits repo / url / model / directive by shape", () => {
  const dir = mkdtempSync(path.join(tmpdir(), "loop-args-"));
  const p = parseLoopArgs([dir, "https://app.test", "openrouter/auto", "focus", "on tests"]);
  assert.equal(p.repo, dir);
  rmSync(dir, { recursive: true, force: true });
  assert.equal(p.url, "https://app.test");
  assert.equal(p.model, "openrouter/auto");
  assert.deepEqual(p.directives, ["focus", "on tests"]);
  const q = parseLoopArgs([]);
  assert.deepEqual(q, { directives: [] });
});

test("parseLoopArgs accepts multi-segment model refs and --model", () => {
  const p = parseLoopArgs(["openrouter/anthropic/claude-sonnet-4:high", "do", "things"]);
  assert.equal(p.model, "openrouter/anthropic/claude-sonnet-4:high");
  assert.deepEqual(p.directives, ["do", "things"]);
  const q = parseLoopArgs(["--model", "llamacpp/qwen3.8", "focus"]);
  assert.equal(q.model, "llamacpp/qwen3.8");
  assert.deepEqual(q.directives, ["focus"]);
  const r = parseLoopArgs(["--model=llamacpp-auto/auto:high"]);
  assert.equal(r.model, "llamacpp-auto/auto:high");
});

test("setModel moves the next passes to the new model", async () => {
  const repo = makeRepo();
  const { engine, models } = harness(repo, {
    onSpawn: (eng, _req, n) => {
      if (n === 1) eng.setModel("openrouter/auto");
      if (n === 2) queueMicrotask(() => eng.requestStop());
      return {};
    },
  });
  await engine.run();
  assert.deepEqual(models, [undefined, "openrouter/auto"]);
  assert.equal(engine.getModel(), "openrouter/auto");
  rmSync(repo, { recursive: true, force: true });
});

test("a clean pass carries the base prompt and the directive", async () => {
  const repo = makeRepo();
  const { engine, prompts } = harness(repo, { onSpawn: (eng) => { eng.requestStop(); return {}; } });
  await engine.run();
  assert.equal(prompts.length, 1);
  assert.ok(prompts[0].includes("BASE PROMPT"));
  assert.ok(!prompts[0].includes("<USER>"));
  assert.ok(!prompts[0].includes("Special directive"));
  rmSync(repo, { recursive: true, force: true });
});

test("a dirty tree stops the loop before the first pass", async () => {
  const repo = makeRepo();
  writeFileSync(path.join(repo, "dirty.txt"), "x");
  const { engine, prompts } = harness(repo);
  const notice = await engine.run();
  assert.equal(prompts.length, 0);
  assert.match(notice, /uncommitted/);
  rmSync(repo, { recursive: true, force: true });
});

test("a note queued mid-run reaches the next pass inline", async () => {
  const repo = makeRepo();
  const { engine, prompts, kills } = harness(repo, {
    onSpawn: (eng, _req, n) => {
      if (n === 1) eng.queueNote("focus on the parser");
      if (n === 2) queueMicrotask(() => eng.requestStop());
      return {};
    },
  });
  await engine.run();
  assert.equal(prompts.length, 2);
  assert.match(prompts[1], /<USER>\nfocus on the parser\n<\/USER>/);
  assert.ok(kills.includes("SIGTERM"), "requestStop killed the running child");
  rmSync(repo, { recursive: true, force: true });
});

test("two notes become spec files, one spec commit, docs marker", async () => {
  const repo = makeRepo();
  const { engine, prompts } = harness(repo, {
    onSpawn: (eng) => { queueMicrotask(() => eng.requestStop()); return {}; },
  });
  engine.queueNote("first plan");
  engine.queueNote("second plan");
  await engine.run();
  assert.equal(prompts.length, 1);
  assert.match(prompts[0], /specs\/todo\//);
  const todoDir = path.join(repo, "specs", "todo");
  assert.ok(existsSync(todoDir));
  assert.equal(readdirSync(todoDir).length, 2);
  assert.ok(gitLog(repo).includes("specs: 2 queued user note(s)"));
  assert.match(readFileSync(path.join(repo, "AGENTS.md"), "utf8"), /<!-- ai-loop:specs-todo -->/);
  rmSync(repo, { recursive: true, force: true });
});

test("@hash tags resolve against HEAD in a note", async () => {
  const repo = makeRepo();
  const short = execFileSync("git", ["rev-parse", "--short", "HEAD"], { cwd: repo, encoding: "utf8" }).trim();
  const { engine, prompts } = harness(repo, {
    onSpawn: (eng) => { queueMicrotask(() => eng.requestStop()); return {}; },
  });
  engine.queueNote(`revert @${short} please`);
  await engine.run();
  assert.match(prompts[0], new RegExp(`@${short} \\(init\\)`));
  rmSync(repo, { recursive: true, force: true });
});

test("a timed-out pass arms the leftover-commit path", async () => {
  const repo = makeRepo();
  const { engine, logLines } = harness(repo, {
    onSpawn: (eng, _req, n) => {
      if (n === 1) return { signal: "SIGTERM", dirty: true }; // killed, leaves files
      eng.requestStop();
      return {};
    },
  });
  await engine.run();
  assert.ok(logLines.some((l) => l.includes("timed out")), "timeout logged");
  assert.ok(gitLog(repo).includes("leftover changes from the timed-out run"),
    "leftovers committed before the next pass");
  rmSync(repo, { recursive: true, force: true });
});

test("commit counting feeds the refactor pass", async () => {
  const repo = makeRepo();
  const { engine, prompts } = harness(repo, {
    knobs: { refactorEveryCommits: 2 },
    onSpawn: (eng, _req, n) => {
      if (n === 3) queueMicrotask(() => eng.requestStop());
      return { commit: true }; // each pass adds one commit
    },
  });
  await engine.run();
  // pass 1: 1 commit, pass 2: 2 commits -> refactor pass at 2
  assert.match(prompts[2], /zeachco-refactor-simplify/);
  rmSync(repo, { recursive: true, force: true });
});