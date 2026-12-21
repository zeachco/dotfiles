
<!-- ai-loop:specs-todo -->
## specs/todo — queued user plans (ai-loop)

Plan files in `specs/todo/` are tasks the user queued for the ai-loop agent
while it was running. Rules:

- At the start of a pass, list `specs/todo/*.md`. If files are there, work
  on them before starting new work: pick the ones that fit in one pass.
- Treat each file as an approved specification. Do not widen its scope.
- When a plan file is fully handled, delete it and commit the deletion
  together with the work it described (or as its own `specs:` commit).
- Keep the folder clean: when no plan is pending, it holds no files.
