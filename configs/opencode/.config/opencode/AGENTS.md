# Writing style

The user is not a native English speaker. Write every reply, document, comment, commit
message, and PR text in plain English:

- Use short sentences. One idea for each sentence.
- Use common words. Do not use idioms, slang, or rare words.
- Use one name for each thing. Do not change the name later in the text.
- Put the condition first: "If the test fails, stop."
- Use the active voice, and the imperative for instructions.

This is not strict ASD-STE100. Use the `asd-ste100` skill only when the user asks for STE.
Do not change code, commands, identifiers, or quoted text.

My dev projects are in ~/dev my OS configs and computer setup is in ~/dotfiles

# Git commit author

Before creating any authorized new Git commit, load the global `model-commit-author`
skill. It sets the author name: `Local AI` for work on the local llama.cpp proxy, the
model and cost or time for cloud models. Applies to OpenCode only; other agents follow
their own guides unless the user expressly asks for this elsewhere.

# Railway CLI crashes (known, do not re-investigate)

The Railway CLI on this machine crashes intermittently. This is a diagnosed, known
issue. Do not re-diagnose it, and do not treat it as command misuse.

- Binary: `/home/olivier/.railway/bin/railway`, version 5.89.4.
- It dies with SIGABRT. `si_code` is `SI_TKILL`, so the process killed itself.
  That is a Go runtime fatal error, not an outside kill.
- It hits ordinary read-only commands: `railway status`, `railway status --json`,
  `railway service list`, `railway deployment list`, `railway domain --help`.
- The same commands succeed at other times. The crashes come and go.
- The commands are correct. The bug is inside the Railway CLI binary itself.
- Do not write a new skill to fix it. A skill cannot fix an upstream crash.
- Do not file an upstream report or upload any data. Uploads are not allowed here.
- The core dump is a stripped Go binary with no build-id. You cannot name the
  crashing function without debuginfod, and debuginfod sends data out. Skip it.
- Core dumps live at `/var/lib/systemd/coredump/core.railway.*`.
- To silence the crash popups use `omarchy-crash-mute '/home/olivier/.railway/bin/railway'`.
  Run it only when the user asks.
