/**
 * engine.ts — the loop driver: deterministic TypeScript, no model involved.
 *
 * Ported from bin/ai-loop (the Python original), minus the curses UI: one pass
 * per iteration in a fresh child process, serial by construction. Between
 * passes it re-reads everything stateful, so notes queued while a pass ran
 * reach the next pass:
 *
 *   check tree -> build prompt (issues + queued notes + directive) -> run
 *   child -> count commits -> finalize at the cap -> stop.
 *
 * The engine never decides anything with an LLM; orchestration tokens are
 * zero. It is injectable for tests (spawn, clock-independent enough), and it
 * exposes queueNote/requestStop/requestPause for the pi extension layer.
 */

import { execFile } from "node:child_process";
import { spawnSync } from "node:child_process";
import { appendFileSync, existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { AGENTS_MARKER, AGENTS_SECTION } from "./prompts.ts";
import type { ChildHandle, LineSink, SpawnRequest, WorkerKind } from "./workers.ts";
import { spawnWorker } from "./workers.ts";

// ---------------------------------------------------------------- shell ----

export interface CmdResult {
  rc: number;
  out: string;
  err: string;
}

export function cmd(file: string, args: string[], cwd: string): Promise<CmdResult> {
  return new Promise((resolve) => {
    execFile(file, args, { cwd, maxBuffer: 16 * 1024 * 1024 }, (error, stdout, stderr) => {
      const code = error && typeof (error as NodeJS.ErrnoException).code === "number"
        ? (error as unknown as { code: number }).code
        : error ? 1 : 0;
      resolve({ rc: code, out: String(stdout ?? "").trim(), err: String(stderr ?? "").trim() });
    });
  });
}

export function git(cwd: string, ...args: string[]): Promise<CmdResult> {
  return cmd("git", args, cwd);
}

function has(bin: string): boolean {
  return spawnSync("sh", ["-c", `command -v ${bin}`], { encoding: "utf8" }).status === 0;
}

// --------------------------------------------------------------- knobs ----

export interface Knobs {
  timeoutSec: number;
  pauseSec: number;
  refactorEveryCommits: number;
  maxCommits: number;
}

/** Env knobs, same names as the Python originals; QA_* wins over AI_*. */
export function knobsFromEnv(profileName: string): Knobs {
  const prefixes = profileName === "qa-loop" ? ["QA_LOOP", "AI_LOOP"] : ["AI_LOOP"];
  const pick = (key: string, fallback: string): string => {
    for (const p of prefixes) {
      const v = process.env[`${p}_${key}`];
      if (v !== undefined && v !== "") return v;
    }
    return fallback;
  };
  return {
    timeoutSec: parseInt(pick("TIMEOUT", "3300"), 10) || 3300,
    pauseSec: parseFloat(pick("PAUSE", "3")) || 0,
    refactorEveryCommits: parseInt(pick("REFACTOR_EVERY_COMMITS", "20"), 10) || 0,
    maxCommits: parseInt(pick("MAX_COMMITS", "100"), 10) || 100,
  };
}

// ------------------------------------------------------------- profile ----

export interface ProfileConfig {
  /** Label in logs, messages and the log directory. */
  name: string;
  basePrompt: string;
  issueFraming: (issues: string) => string;
  /** The periodic refactor pass runs only when this is true. */
  refactorEnabled: boolean;
  /** The slash command the finalize review step runs; null skips it. */
  reviewSkill: string | null;
  /** qa-loop: the app under test ("" = discover it). */
  appUrl?: string;
  /** qa-loop url block prefix; ai-loop leaves it undefined. */
  urlBlock?: string;
  /** qa-loop gate: gh, a remote and gh auth are required. */
  requireGithub?: boolean;
  /** qa-loop: create the `qa` label once when missing. */
  ensureQaLabel?: boolean;
  /** Commit this folder before the tree check (run-app skill), if set. */
  skillDirCommit?: { dir: string; message: string };
  defaultWorker: WorkerKind;
}

// ---------------------------------------------------------------- deps ----

export interface EngineDeps {
  repo: string;
  profile: ProfileConfig;
  knobs: Knobs;
  /** Short instruction prepended to every pass prompt. */
  directive: string;
  /** Model reference forwarded to every child; undefined = child default. */
  model?: string;
  /** Worker kind override (LOOP_WORKER); defaults to the profile's worker. */
  worker?: WorkerKind;
  log: (text: string) => void;
  error: (text: string) => void;
  /** Live one-line status for the UI (footer or widget). */
  status: (text: string) => void;
  /** Every human-readable child line, appended to the log file and ring. */
  chatLine?: LineSink;
  /** Injectable child spawner (tests use a fake that exits immediately). */
  spawn?: (req: SpawnRequest, sink: LineSink) => ChildHandle;
}

const REF_RE = /@([0-9a-fA-F]{7,40})\b/g;

export function slugify(text: string, limit = 40): string {
  return text.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-+|-+$/g, "").slice(0, limit).replace(/-+$/, "") || "note";
}

type StepResult = "next" | "stop" | "child";

export class SetupError extends Error {}

export class Engine {
  private deps: EngineDeps;
  private repo: string;
  private profile: ProfileConfig;
  private knobs: Knobs;
  private directive: string;
  private model: string | undefined;
  private worker: WorkerKind;
  private spawnFn: (req: SpawnRequest, sink: LineSink) => ChildHandle;

  private notes: string[] = [];
  private issueBlock = "";
  private baseBranch = "?";

  runNo = 0;
  totalCommits = 0;
  nextRefactor: number;
  timedOut = false; // result of the last pass (drives the leftover commit)
  exitNotice = "";

  private stopRequested = false;
  private pauseRequested = false;
  private paused = false;
  private activeChild: ChildHandle | null = null;

  constructor(deps: EngineDeps) {
    this.deps = deps;
    this.repo = deps.repo;
    this.profile = deps.profile;
    this.knobs = deps.knobs;
    this.directive = deps.directive;
    this.model = deps.model;
    this.worker = deps.worker ?? deps.profile.defaultWorker;
    this.spawnFn = deps.spawn ?? ((req, sink) => spawnWorker(req, sink));
    this.nextRefactor = this.knobs.refactorEveryCommits;
  }

  isActive(): boolean {
    return !this.stopRequested;
  }

  noteCount(): number {
    return this.notes.length;
  }

  getWorker(): WorkerKind {
    return this.worker;
  }

  getModel(): string | undefined {
    return this.model;
  }

  /** Switch the model for the next child spawns; the running pass keeps going. */
  setModel(model: string | undefined): void {
    if (model === this.model) return;
    this.model = model;
    this.deps.log(`model set to ${model ?? "child default"}; applies to the next passes`);
  }

  /** One-line summary of the child's tool call in flight ("" when idle). */
  currentAction(): string {
    return this.activeChild?.currentAction() ?? "";
  }

  /** Queue a user note; it reaches the next pass's prompt (re-read per pass). */
  queueNote(text: string): void {
    this.notes.push(text);
    this.deps.log(`note queued (${this.notes.length} total)`);
  }

  requestStop(): void {
    this.stopRequested = true;
    if (this.activeChild) this.activeChild.killGroup("SIGTERM");
  }

  requestPause(on: boolean): void {
    this.pauseRequested = on;
    this.paused = on;
  }

  // ------------------------------------------------------------ setup ----

  private async setup(): Promise<void> {
    const g = (args: string[]) => git(this.repo, ...args);
    const inside = await g(["rev-parse", "--is-inside-work-tree"]);
    if (inside.rc !== 0) throw new SetupError(`${this.repo} is not a git repository`);
    this.baseBranch = (await g(["rev-parse", "--abbrev-ref", "HEAD"])).out || "?";

    if (this.profile.requireGithub) {
      if (!has("gh")) throw new SetupError("gh is not on PATH; concerns are filed as issues, so a GitHub project is required");
      const remotes = (await g(["remote"])).out;
      if (!remotes) throw new SetupError("no git remote; concerns are filed as issues, so a GitHub remote is required");
      const who = await cmd("gh", ["api", "user", "-q", ".login"], this.repo);
      if (!who.out) throw new SetupError("gh is not authenticated; run: gh auth login");
    }

    const issues = await this.fetchTrustedIssues();
    if (issues) {
      this.deps.log("startup: trusted open issues (author, assignee, or todo label):");
      for (const line of issues.split("\n")) this.deps.log("    " + line);
      this.issueBlock = this.profile.issueFraming(issues);
    } else {
      this.deps.log("startup: no trusted open issues (author, assignee, or todo label)");
    }

    if (this.profile.ensureQaLabel) await this.ensureQaLabel();
    if (this.directive) this.deps.log(`startup: directive: ${this.directive}`);
    this.deps.log(`startup: loop on ${this.baseBranch} in ${this.repo}, worker ${this.worker}`
      + (this.model ? `, model ${this.model}` : ""));
  }

  private async fetchTrustedIssues(): Promise<string> {
    if (!has("gh")) return "";
    const remotes = (await git(this.repo, "remote")).out;
    if (!remotes) return "";
    const me = (await cmd("gh", ["api", "user", "-q", ".login"], this.repo)).out;
    if (!me) return "";
    const jq = `.[] | select(.author.login == "${me}" `
      + `or any(.assignees[]?; .login == "${me}") `
      + `or any(.labels[]?; .name == "todo")) | "#\\(.number) \\(.title)"`;
    const r = await cmd("gh", ["issue", "list", "--state", "open", "--limit", "200",
      "--json", "number,title,author,assignees,labels", "--jq", jq], this.repo);
    return r.out;
  }

  private async ensureQaLabel(): Promise<void> {
    const list = await cmd("gh", ["label", "list", "--json", "name", "-q", ".[].name"], this.repo);
    if (list.rc !== 0) {
      this.deps.log("startup: could not list labels; issues will be filed without the qa label");
      return;
    }
    if (list.out.split(/\s+/).includes("qa")) return;
    const create = await cmd("gh", ["label", "create", "qa", "--color", "0e8a16",
      "--description", "QA finding from the qa-loop agent"], this.repo);
    this.deps.log(create.rc === 0
      ? "startup: created the qa label"
      : `startup: could not create the qa label (${create.err.slice(0, 120)}); issues will be filed without it`);
  }

  // -------------------------------------------------------------- run ----

  async run(): Promise<string> {
    try {
      await this.setup();
    } catch (e) {
      const notice = e instanceof SetupError ? e.message : String(e);
      this.deps.error(notice);
      return notice;
    }
    this.deps.status("starting");

    while (!this.stopRequested) {
      // Paused between passes: wait here until resumed or stopped.
      if (this.paused) {
        this.deps.status("paused");
        await this.waitWhile(() => !this.paused || this.stopRequested);
        continue;
      }

      const halted = await this.checkTree();
      if (halted || this.stopRequested) break;

      this.runNo++;
      const userBlock = await this.buildUserBlock();
      let prompt: string;
      if (this.profile.refactorEnabled && this.knobs.refactorEveryCommits > 0
          && this.totalCommits >= this.nextRefactor) {
        if (this.worker === "pi") {
          prompt = "/skill:zeachco-refactor-simplify";
          if (userBlock) prompt += "\n\n" + userBlock;
          this.nextRefactor = (Math.floor(this.totalCommits / this.knobs.refactorEveryCommits) + 1)
            * this.knobs.refactorEveryCommits;
          this.deps.log(`loop ${this.runNo}: refactor pass at ${this.totalCommits} commits`);
        } else {
          this.deps.log(`loop ${this.runNo}: refactor pass skipped on worker ${this.worker}`
            + " (the skill command does not exist there)");
          prompt = this.buildRunPrompt(userBlock);
        }
      } else {
        prompt = this.buildRunPrompt(userBlock);
      }

      await this.runChild(prompt, `loop ${this.runNo}`);
      if (this.stopRequested) break;

      if (this.totalCommits >= this.knobs.maxCommits) {
        this.deps.log(`loop ${this.runNo}: reached ${this.knobs.maxCommits} commits, finalizing`);
        await this.finalize();
        break;
      }

      this.deps.status(`pausing ${this.knobs.pauseSec}s`);
      await this.waitWhile(
        () => this.stopRequested || this.pauseRequested,
        this.knobs.pauseSec * 1000,
      );
      if (this.pauseRequested) this.paused = true;
    }

    this.deps.status("stopped");
    return this.exitNotice;
  }

  // -------------------------------------------------------- tree check ----

  /** True when the loop must stop (dirty tree). */
  private async checkTree(): Promise<boolean> {
    const g = (args: string[]) => git(this.repo, ...args);

    if (this.profile.skillDirCommit) {
      const { dir, message } = this.profile.skillDirCommit;
      const st = await g(["status", "--porcelain", "--", dir]);
      if (st.rc === 0 && st.out) {
        await g(["add", "--", dir]);
        const c = await g(["commit", "-m", message]);
        this.deps.log(c.rc === 0
          ? "committed the run-app skill the agent left behind"
          : `could not commit the run-app skill: ${c.err}`);
      }
    }

    let r = await g(["status", "--porcelain"]);
    if (r.rc !== 0) {
      this.deps.log(`loop ${this.runNo + 1}: WARNING could not read git status; continuing without the tree check`);
      return false;
    }
    if (r.out) {
      if (this.timedOut) {
        this.deps.log(`loop ${this.runNo + 1}: previous run timed out, committing leftover changes`);
        await g(["add", "-A"]);
        const c = await g(["commit", "-m", `${this.profile.name}: leftover changes from the timed-out run`]);
        this.deps.log(c.rc === 0
          ? `loop ${this.runNo + 1}: leftover changes committed`
          : `loop ${this.runNo + 1}: could not commit leftover changes: ${c.err}`);
      }
      r = await g(["status", "--porcelain"]);
      if (r.out) {
        this.deps.error(`loop ${this.runNo + 1}: WARNING early exit: the repo has uncommitted `
          + "(staged, unstaged, or untracked) changes, so " + this.profile.name + " stops instead of starting a new run.");
        for (const line of r.out.split("\n")) this.deps.log("    " + line);
        this.deps.error("Commit or stash the changes, then start the loop again.");
        this.exitNotice = `${this.profile.name}: WARNING early exit: the repo has uncommitted `
          + "changes, so the loop stopped instead of starting a new run. Commit or stash them, then run it again.";
        return true;
      }
    }
    return false;
  }

  // ------------------------------------------------------------ notes ----

  private async resolveRefs(text: string): Promise<string> {
    const matches = [...text.matchAll(REF_RE)];
    let out = text;
    for (const m of matches) {
      const h = m[1];
      const exists = await git(this.repo, "cat-file", "-e", `${h}^{commit}`);
      if (exists.rc !== 0) {
        this.deps.log(`note: @${h} is not a known commit, left as-is`);
        continue;
      }
      const reachable = await git(this.repo, "merge-base", "--is-ancestor", h, "HEAD");
      if (reachable.rc !== 0) {
        this.deps.log(`note: @${h} is not reachable from HEAD, left as-is`);
        continue;
      }
      const short = (await git(this.repo, "log", "-1", "--format=%h", h)).out;
      const subject = (await git(this.repo, "log", "-1", "--format=%s", h)).out;
      out = out.replace(m[0], `@${short} (${subject})`);
    }
    return out;
  }

  /** Append the specs/todo section to AGENTS.md/CLAUDE.md; return touched files. */
  private async ensureAgentsDocs(agentsSection: string, marker: string): Promise<string[]> {
    const touched: string[] = [];
    for (const name of ["AGENTS.md", "CLAUDE.md"]) {
      const file = path.join(this.repo, name);
      if (name === "CLAUDE.md" && !existsSync(file)) continue;
      const text = existsSync(file) ? readFileSync(file, "utf8") : "";
      if (text.includes(marker)) continue;
      writeFileSync(file, (text && !text.endsWith("\n") ? text + "\n" : "") + agentsSection);
      touched.push(name);
    }
    return touched;
  }

  /** Drop each note as a plan file in specs/todo/; one spec commit. */
  private async writePlans(notes: string[], agentsSection: string, marker: string): Promise<boolean> {
    const todo = path.join(this.repo, "specs", "todo");
    mkdirSync(todo, { recursive: true });
    const now = new Date();
    const stamp = now.toISOString().slice(0, 10).replace(/-/g, "") + "-"
      + now.toTimeString().slice(0, 8).replace(/:/g, "");
    const written: string[] = [];
    for (let i = 0; i < notes.length; i++) {
      const note = await this.resolveRefs(notes[i]);
      const day = now.toISOString().slice(0, 10);
      const time = now.toTimeString().slice(0, 8);
      const file = path.join(todo, `${stamp}-${String(i + 1).padStart(2, "0")}-${slugify(note)}.md`);
      writeFileSync(file,
        `# Queued user note (${day} ${time})\n\n${note}\n\n`
        + "This note was queued for the loop agent by the user. "
        + "Treat it as an approved task and focus on it before new work.\n");
      written.push(path.basename(file));
    }
    const touched = await this.ensureAgentsDocs(agentsSection, marker);
    await git(this.repo, "add", "specs/todo");
    for (const name of touched) await git(this.repo, "add", name);
    const c = await git(this.repo, "commit", "-m",
      `specs: ${notes.length} queued user note(s)\n\n` + written.map((n) => `- ${n}`).join("\n"));
    if (c.rc !== 0) {
      this.deps.error(`spec commit failed: ${c.err}`);
      return false;
    }
    const docs = touched.length ? `, docs updated: ${touched.join(", ")}` : "";
    this.deps.log(`spec commit created: ${notes.length} plan file(s) in specs/todo/${docs}`);
    return true;
  }

  /** Turn queued notes into a prompt block; "" when none. Re-reads per pass. */
  private async buildUserBlock(): Promise<string> {
    const notes = this.notes;
    this.notes = [];
    if (!notes.length) return "";
    if (notes.length === 1) {
      const note = await this.resolveRefs(notes[0]);
      return "Before you start on something new, the user wants you to focus "
        + `on this <USER>\n${note}\n</USER>\n\n`;
    }
    if (await this.writePlans(notes, AGENTS_SECTION, AGENTS_MARKER)) {
      return "Before you start on something new, the user queued notes while "
        + "the loop was running. Each note is now a plan file in "
        + "specs/todo/ in this repository. Read every .md file in "
        + "specs/todo/, treat each as an approved task the user wants you "
        + "to focus on, and delete a plan file once it is fully handled "
        + "(the rules are in the specs/todo section of AGENTS.md).\n\n";
    }
    // The spec commit failed: inject the notes inline so nothing is lost.
    const blocks: string[] = [];
    for (const n of notes) blocks.push(await this.resolveRefs(n));
    return "Before you start on something new, the user wants you to focus on "
      + "these <USER>\n" + blocks.join("\n---\n") + "\n</USER>\n\n";
  }

  private buildRunPrompt(userBlock: string): string {
    const directive = this.directive ? `Special directive for this run: ${this.directive}\n\n` : "";
    const url = this.profile.urlBlock ?? "";
    return url + this.issueBlock + userBlock + directive + this.profile.basePrompt;
  }

  // ----------------------------------------------------------- child ----

  private async runChild(prompt: string, label: string): Promise<void> {
    const beforeHead = (await git(this.repo, "rev-parse", "HEAD")).out;
    const branch = (await git(this.repo, "rev-parse", "--abbrev-ref", "HEAD")).out;
    this.deps.log(`${label}: starting ${this.worker} on branch ${branch}`);
    this.deps.status(`${label} running`);

    const started = Date.now();
    let procTimedOut = false;
    const sink: LineSink = (line) => {
      this.deps.chatLine?.(line);
    };
    const child = this.spawnFn({ kind: this.worker, prompt, model: this.model, cwd: this.repo }, sink);
    this.activeChild = child;

    const timer = setTimeout(() => {
      procTimedOut = true;
      this.deps.log(`${label}: killing ${this.worker} after ${this.knobs.timeoutSec}s timeout`);
      child.killGroup("SIGTERM");
      const killer = setTimeout(() => child.killGroup("SIGKILL"), 5000);
      killer.unref?.();
    }, this.knobs.timeoutSec * 1000);

    const { code, signal } = await child.done;
    clearTimeout(timer);
    this.activeChild = null;

    const elapsed = Math.round((Date.now() - started) / 1000);
    const madeRaw = (await git(this.repo, "rev-list", "--count", `${beforeHead}..HEAD`)).out;
    const made = Number.parseInt(madeRaw || "0", 10) || 0;
    const killed = procTimedOut || signal === "SIGTERM" || signal === "SIGKILL"
      || code === 137 || code === 143;
    if (code === 0) {
      this.timedOut = false;
      this.deps.log(`${label}: ${this.worker} completed after ${elapsed}s`);
    } else if (killed) {
      this.timedOut = true;
      this.deps.log(`${label}: ${this.worker} timed out after ${elapsed}s`);
    } else {
      this.timedOut = false;
      this.deps.log(`${label}: ${this.worker} exited with status ${code ?? "?"}${signal ? ` (${signal})` : ""}`);
    }
    if (code !== 0 && child.lastError()) this.deps.log("last error: " + child.lastError());
    const last = (await git(this.repo, "log", "-1", "--format=%h %s")).out;
    this.deps.log(`${label}: last commit: ${last || "(no commits)"}`);
    this.totalCommits += made;
    this.deps.log(`${label}: ${made} new commit(s), total ${this.totalCommits}/${this.knobs.maxCommits}`);
  }

  // --------------------------------------------------------- finalize ----

  private async finalize(): Promise<void> {
    const now = new Date();
    const stamp = now.toISOString().slice(0, 10).replace(/-/g, "") + "-"
      + now.toTimeString().slice(0, 8).replace(/:/g, "");
    const tmpBranch = `${this.profile.name}/${stamp}`;

    const remotes = (await git(this.repo, "remote")).out;
    if (!remotes) {
      this.deps.log("finalize: no git remote, skipping PR");
      return;
    }
    if (!has("gh")) {
      this.deps.log("finalize: gh not installed, skipping PR");
      return;
    }

    let pr = "";
    const steps: Array<() => Promise<StepResult>> = [
      async () => ((await git(this.repo, "checkout", "-b", tmpBranch)).rc === 0 ? "next"
        : (this.deps.log(`finalize: could not create branch ${tmpBranch}, skipping PR`), "stop")),
      async () => {
        const push = await cmd("git", ["push", "-u", "origin", tmpBranch], this.repo);
        if (push.rc !== 0) {
          this.deps.log(`finalize: could not push ${tmpBranch}, skipping PR`);
          await git(this.repo, "checkout", this.baseBranch);
          return "stop";
        }
        return "next";
      },
      async () => {
        const create = await cmd("gh", ["pr", "create", "--draft", "--base", this.baseBranch,
          "--head", tmpBranch, "--title", `${this.profile.name}: ${this.totalCommits} improvement commits`,
          "--body", `The loop reached ${this.knobs.maxCommits} commits on top of ${this.baseBranch}. `
            + "The description is filled in by the next step."], this.repo);
        if (create.rc !== 0) {
          this.deps.log("finalize: gh pr create failed, skipping");
          await git(this.repo, "checkout", this.baseBranch);
          return "stop";
        }
        const view = await cmd("gh", ["pr", "view", "--json", "number", "-q", ".number"], this.repo);
        pr = view.out;
        if (!pr) {
          this.deps.log("finalize: could not read the PR number, skipping");
          await git(this.repo, "checkout", this.baseBranch);
          return "stop";
        }
        this.deps.log(`finalize: draft PR #${pr} created on ${tmpBranch}`);
        return "next";
      },
      async () => {
        await this.runChild(
          `Update the description of draft PR #${pr} with a detailed, human-readable changelog `
          + `of all ${this.totalCommits} commits on this branch. Keep things simple, less is more, regroup `
          + "concepts. List features first, then fixes, then security, then refactors, then everything "
          + "else. Use the gh CLI to read the commit history and to update the PR description. Do not change any code.",
          "finalize: description");
        return "next";
      },
    ];
    if (this.profile.reviewSkill && this.worker === "pi") {
      steps.push(async () => {
        await this.runChild(`${this.profile.reviewSkill} ${pr}`, "finalize: review");
        return "next";
      });
    }
    steps.push(async () => {
      await git(this.repo, "checkout", this.baseBranch);
      this.deps.log(`finalize: done, back on ${this.baseBranch}`);
      return "stop";
    });

    for (const step of steps) {
      const result = await step();
      if (result === "stop") return;
    }
  }

  // ---------------------------------------------------------- waiting ----

  /** Wait until pred() is true or ms elapses; wakes early on stop/pause. */
  private waitWhile(pred: () => boolean, ms = 250): Promise<void> {
    return new Promise((resolve) => {
      const started = Date.now();
      const tick = () => {
        if (pred() || Date.now() - started >= ms) {
          clearInterval(handle);
          resolve();
        }
      };
      const handle = setInterval(tick, 250);
      handle.unref?.();
    });
  }
}