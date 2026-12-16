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
skill. It sets the commit author name to the model, variant, and cost or time used. Applies to OpenCode only; other agents follow their own
guides unless the user expressly asks for this elsewhere.
