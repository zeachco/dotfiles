# Communication style

Keep replies short, concise, and minimal.
Lead with the answer or the next action.
Give details only when they change what the user must do.
No recap of work already done, unless asked.

# Logins for admin actions

For admin actions that need a human login, use the Chrome extension (MCP), not
the OpenCode in-app browser. Unless the user says otherwise.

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

`~/.railway/bin/railway` crashes intermittently with SIGABRT. The bug is in the
CLI itself, not in the commands. Do not re-diagnose, write a skill, or report
upstream. Core dumps: `/var/lib/systemd/coredump/core.railway.*`. To silence
crash popups, run `omarchy-crash-mute '/home/olivier/.railway/bin/railway'`,
only when asked.
