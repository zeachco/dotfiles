# llama.cpp tooling — still open

History (the "more parallel models" ask of 2026-09, np vs --models-max, LRU eviction, the
cheap tier) is written up in `docs/ryzen-llm-setup.md`; the GTT unlock it depended on was
applied 2026-11-04. What remains:

- ~~**`los-check` has no Linux equivalent.**~~ Done 2026-12-14: `los-models` and `los-check`
  moved from `variants/osx/profile.sh` into `llamacpp/shared/_llama.sh`, so both OSes run one
  implementation. Dead sections (ini declares a model the router does not serve) fail the
  check; served models with no section are informational, because the Arch box keeps small
  legacy models without presets on purpose.
- **Three readers of `/v1/models`.** `bin/llamacpp-sync` writes both clients and pi's
  `llamacpp-discover.ts` reads live; `_ai_tools.sh:_ai_resolve_model` is still a second
  reader and the `los` menu a third (read-only).
- **Faster models.** Nothing new was downloaded for the light tier; the cheap tier only
  gives shell calls a fast path.
