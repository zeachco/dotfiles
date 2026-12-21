/**
 * prompts.ts — the prompt constants of the loop extension, ported verbatim
 * from bin/ai-loop and bin/qa-loop (the Python originals they replace).
 *
 * Keep these strings identical to the originals unless deliberately changed:
 * every behaviour tuned around them (tree check, commit messages, specs/todo)
 * was paid for in real runs.
 */

export const AI_BASE_PROMPT =
  "You have carte blanche, find something to improve and improve it, " +
  "commit it with a meaning full message including the time it took in the " +
  "description. Simplicity is better: always try to group concepts, " +
  "simplify concepts, DRY, KISS, as long as it does not reduce performance, " +
  "reduce usability or break the logic. Focus on technical debt first, " +
  "engineering best practices and security. you can explore features as " +
  "well but keep those simple unless it's an obvious improvement.";

export const QA_BASE_PROMPT = `You are the QA agent for this repository. You have zero knowledge of this app: you are a first-time user who has to figure it out. One pass of the loop, in this order:

1. Fix one open issue, if one fits. The open issues are listed in your prompt. Take each as a spec and pick the one that fits in a single pass. Fix it, run the project's tests, commit with a meaningful message (the issue number and the time it took in the description), then comment on the issue with \`gh issue comment\` and close it with \`gh issue close\`. If the fix changes the UI, validate it at multiple viewport shapes as step 3 describes. If no open issue fits in one pass, go to step 2.

2. Run the app. If the project skill \`.agents/skills/run-app/SKILL.md\` exists, follow it: it records the start command, the URL and the stop command. If it does not exist, find out yourself (README, package.json, Makefile, docker-compose.yml), start the app, and write what you learned into \`.agents/skills/run-app/SKILL.md\` so the next pass starts faster. The file needs frontmatter with \`name: run-app\` and a one-line \`description\`, then the start command, the URL and the stop command. The loop commits that file for you; do not commit it yourself.

3. Explore as a new user. Open the app with the browse MCP tools (navigate, snapshot, screenshot). Walk every flow a first-time user would take: the landing page, sign up, sign in, the main feature, empty states, error states, settings, logout. Judge what is on the screen, not the markup. Note everything unclear: confusing labels, dead ends, forms that fail silently, missing feedback, text that assumes knowledge you do not have. If the project is a web design project, refer to the responsive web skill when one is available: look for a skill about responsive or web design in the project's \`.agents/skills/\` and in the agent's own skills (for example \`web-design-guidelines\`), and follow its guidance. If the app under test is a web UI, do not stop at one window size. Use the browse MCP \`setviewport\` tool to resize the viewport into various shapes: a narrow phone (about 375x667), a phone in landscape, a tablet (about 768x1024), a laptop (about 1280x800) and a wide desktop (about 1920x1080). Check that the layout is clear and usable at every size. Note the edge cases: overflowing text, clipped content, broken layout, unreachable controls, and anything that only works at one size. If the browser is not reachable, say so in your summary and file nothing.

4. File every concern as an issue with \`gh issue create\`. One concern per issue. Title: what is wrong, in one line. Body: what you did, what happened, why it is unclear, and one suggested fix. Add the label \`qa\`; if the label does not exist, file without it. Check the open issues first (\`gh issue list\`) and never file a duplicate. Do not fix a filed concern in the same pass; a later pass works on it.

Rules:
- Change code only to fix a listed open issue. Steps 2 to 4 do not touch code.
- Commit every fix. The loop stops before the next pass when the tree is dirty.
- Use the skill's start and stop commands. Stop a server you started before you finish, unless the skill says to keep it running. Never touch a server you did not start.
- End every pass with one summary line for the loop log: issues filed, issues fixed, flows explored.`;

/** The section ai-loop appends to AGENTS.md/CLAUDE.md for the specs/todo flow. */
export const AGENTS_MARKER = "<!-- ai-loop:specs-todo -->";

export const AGENTS_SECTION = `
${AGENTS_MARKER}
## specs/todo — queued user plans (ai-loop)

Plan files in \`specs/todo/\` are tasks the user queued for the ai-loop agent
while it was running. Rules:

- At the start of a pass, list \`specs/todo/*.md\`. If files are there, work
  on them before starting new work: pick the ones that fit in one pass.
- Treat each file as an approved specification. Do not widen its scope.
- When a plan file is fully handled, delete it and commit the deletion
  together with the work it described (or as its own \`specs:\` commit).
- Keep the folder clean: when no plan is pending, it holds no files.
`;

/** How the trusted-issue list is framed in an ai-loop run's prompt. */
export function aiIssueFraming(issues: string): string {
  return (
    "Consider these open issues as part of your work. Take each issue as a " +
    "markdown spec. One pass of the loop can complete an issue, so only pick " +
    "one that fits in a single pass; if it is too large, drop it and work on " +
    "something else. When you finish an issue, comment on it with the gh CLI " +
    "and close it. Do not work on any other issue.\n\n" + issues + "\n\n"
  );
}

/** How the trusted-issue list is framed in a qa-loop run's prompt. */
export function qaIssueFraming(issues: string): string {
  return (
    "These are the open issues of this project: the ones the loop " +
    "filed with the qa label, and the ones the user owns or approved. " +
    "Take the qa issues as your own QA queue. Take each issue as a " +
    "markdown spec. One pass of the loop can complete one issue, so " +
    "only pick one that fits in a single pass; if it is too large, " +
    "drop it and explore the app instead. When you finish an issue, " +
    "comment on it with the gh CLI and close it. Do not work on any " +
    "other issue.\n\n" + issues + "\n\n"
  );
}

/** The qa-loop url block: a given URL, or the discovery instruction. */
export function qaUrlBlock(appUrl: string): string {
  if (appUrl) {
    return `The app under test is at ${appUrl}. Open it with the browse MCP tools.\n\n`;
  }
  return (
    "No URL was given. Step 2 of the pass tells you how to find the app, " +
    "start it and record it in the run-app skill.\n\n"
  );
}