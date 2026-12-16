# llama.cpp tooling — still open

History (the "more parallel models" ask of 2026-09, np vs --models-max, LRU eviction, the
cheap tier) is written up in `docs/ryzen-llm-setup.md`; the GTT unlock it depended on was
applied 2026-11-04. What remains:

- ~~**`los-check` has no Linux equivalent.**~~ Done 2026-12-14: `los-models` and `los-check`
  moved from `variants/osx/profile.sh` into `llamacpp/shared/_llama.sh`, so both OSes run one
  implementation. Dead sections (ini declares a model the router does not serve) fail the
  check; served models with no section are informational, because the Arch box keeps small
  legacy models without presets on purpose.
- ~~**Three readers of `/v1/models`.**~~ Done 2026-12-15: the bash layer's eight inline
  parses (los-models, the resident filter, los-load's listing + status poll, the menu's
  idle drain, both update.sh `_resident_models`, `_ai_resolve_model`) are one reader now,
  `llamacpp/shared/_models.sh`, pinned by `tests/models`. The whole-body readers stay by
  design: the menu snapshot and los-status render per-model detail, and llamacpp-sync /
  llamacpp-discover.ts rebuild the clients' defs. The two update.sh copies also carried a
  real divergence -- they normalized only the dict form of `status`, so an older router
  reporting a bare string read as unreachable and the script never restarted it.
- ~~**Faster models.**~~ Retired 2026-11-06: light.ini / cheap.ini / heavy.ini merged into
  one models.ini and the three routers (:7070 light, :7071 cheap, :7072 heavy) became one.
  The cheap tier only ever gave shell calls a fast path; with one router there is no tier
  left to fast-path.
