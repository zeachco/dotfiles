# specs/huggingface.md — los huggingface (search and download GGUFs)

A los addon that searches HuggingFace for GGUF models from the model-list
filter, reads the model's GGUF header for its resources, offers the presets
the resources-aware advisor computed (specs/model-presets.md), and downloads
the picked quant into the router's model directory, ready to load.

The addon follows the addon rules in `llamacpp/los/addons/README.md`: it is a
feature-gated module inside the los crate (`feature = "huggingface"`), compiled
in by default on every box (`build-lib.sh`), with no new crate dependencies.
It shells out to `curl` for the network, like `proxy.rs`. When `curl` is
missing or the network is down, the search returns an error and the rest of
los is unaffected.

This addon replaces the old bash download layer (the per-OS fetch scripts, the
fzf fetch picker and the setup-time model offer): models are downloaded from
los now, and their configuration is a preset.

## Layout

```
llamacpp/los/
  addons/huggingface/
    mod.rs            the module list
    domain.rs         the pure logic: HF API JSON parsing, quant + shard +
                      mmproj selection, destination id, provenance row. No I/O.
    daemon.rs         HuggingFaceAddon (HardwareAddon): the control-API
                      surface (search, details, download, job, cancel) and
                      the download thread. No TUI types.
    view.rs           the TUI side: the control-API client calls and the
                      search/preview/confirm data. No daemon types.
  src/model_presets/  the base Preset, the per-model defaults, the GGUF
                      header reader and the resources-aware advisor
  src/tui.rs          mounts the view behind the feature: the filter query,
                      the remote rows, the download preset picker
  src/daemon.rs       dispatches {"op":"huggingface",...} to the addon
  src/cli.rs          `los huggingface search|details|download|job|cancel`
```

## Search

- The TUI triggers a search when the trimmed model-list filter has **more than
  3 characters** (`MIN_QUERY_CHARS = 4`), after a ~300 ms pause in typing.
- API call: `{"op":"huggingface","action":"search","q":"<query>"}`.
- Upstream call: `GET <HF>/api/models?search=<q>&filter=gguf&sort=downloads&direction=-1&limit=20`.
  `<HF>` is `$HF`, default `https://huggingface.co`. Gated and private repos
  are skipped.
- Results appear as extra rows **after** the local models: the row id is the
  repo (`owner/name`), the badge reads `huggingface`, and the row is not part
  of marks, load/unload, or any local model action.
- Rows are shown only while the filter still matches the query the results
  were fetched for.
- The repo being downloaded keeps its row while the
  job runs, whatever the filter holds: the badge reads `getting <pct>%` and
  the size column reads `<done> / <total> dl`. The row leaves once the job
  settles; by then the router reload has listed the model among the local
  ones. A download started from the CLI or another client joins the list the
  same way: the TUI probes the job every few seconds while none is known to
  run.

## Details (the plan and the preset options)

- Selecting a HuggingFace row fetches the repo details once and caches them:
  `{"op":"huggingface","action":"details","repo":"<owner/name>"}`.
- Upstream calls:
  - `GET <HF>/api/models/<repo>?blobs=true` — the GGUF metadata
    (`gguf.architecture`, `gguf.context_length`) and `siblings[]` with every
    `.gguf` file's path, size and LFS sha256;
  - `GET <first main file>` with `curl -r 0-262143` — the first 256 KiB of the
    first shard, the GGUF header, parsed for the KV cost per token and the
    trained context (src/model_presets/gguf.rs).
- The plan carries everything the confirmation popup shows and the download
  runs: `repo`, `id`, `quant`, `files[]`, `total_bytes`, `context_length`,
  `architecture`, `dest`, `dest_display`, `already_on_disk`, `section`
  (the bare HF fallback), and `presets[]` (the advised options, see
  specs/model-presets.md).
- The preview shows architecture, the chosen quant and size, and the
  recommended preset.
- When the GGUF header cannot be read, `presets` is empty and the popup falls
  back to the HF recommended context (`c = context_length`).

## File selection

The quant is picked automatically, first match wins:
`UD-Q4_K_M`, `Q4_K_M`, `UD-Q4_K_XL`, `UD-IQ4_XS`, `IQ4_XS`, `UD-Q5_K_M`,
`Q5_K_M`, `Q5_K_S`, `Q6_K`, `Q8_0`, `Q4_K`, `Q4_K_S`, `Q3_K_M`, `IQ3_XS`,
`Q3_K_S`, `Q2_K`, `UD-Q2_K_XL`, `IQ2_XS`, `IQ2_XXS`, `IQ1_S`, `BF16`, `F16`,
`MXFP4`, `Q4_0`.
When the repo offers none of them, the smallest main-file group is taken.
Projectors (`mmproj*`), draft heads (`mtp-*`, `eagle*`, `draft*`) and LoRA
files are never main files. The chosen group's shards are all taken, plus one
projector when the repo has one (prefer `mmproj-F16.gguf`, then
`mmproj-BF16.gguf`, else the first by name).

Destination, following the router's layout rules:

- single main file, no projector → `<models-dir>/<file>.gguf`, id = the file
  stem (the router's top-level rule);
- shards or a projector → `<models-dir>/<id>/`, id =
  `<repo name minus -GGUF>-<quant>` (the router's subdirectory rule).

`<models-dir>` is `$LOS_MODELS_DIR`, else `~/models/llama` on Linux and
`~/models` on macOS.

## Download and registration

- `{"op":"huggingface","action":"download","repo":"...","preset":"..."}`
  starts one download job at a time on a daemon thread and answers at once
  with the job. `preset` names the wizard option to save (`single` |
  `parallel` | `share`); absent, the advisor's recommended option stands. A
  second download while one runs is refused.
- Progress is polled with `{"op":"huggingface","action":"job"}`: `repo`, `id`,
  `phase` (`downloading` | `registering` | `done` | `failed` | `cancelled`),
  `total_bytes`, `done_bytes`, `files_total`, `files_done`, `error`, `started`.
  The TUI shows the percentage in the row's badge. While no job is known to
  run, the same poll discovers one
  started from the CLI or another client.
- Each file is fetched with `curl -L --fail --retry 10 --retry-delay 5
  --retry-all-errors -C -`, resumable; a file already at the expected size is
  skipped.
- `{"op":"huggingface","action":"cancel"}` stops the job.
- After the files land, the job writes, best effort (any failure is reported
  in the job's `error` while the phase stays `done`):
  - the `.provenance` rows in the destination directory (basename, repo,
    remote path, sha256, size) so `verify-models.sh` and `llamacpp-audit`
    can check the bytes;
  - the `[id]` section in the preset ini: the chosen preset written by
    `config::write_preset_section` (replacing an older section and its comment
    run), or — with no preset options — the HF fallback `c = context_length`
    added only when the id has no section yet;
  - a router reload (`GET /v1/models?reload=1`), so the new model is listed
    without a restart.

## Refresh of a downloaded model

The router scans `<models-dir>` on the reload: a top-level `.gguf` appears as
its filename stem, a subdirectory as its directory name. The preset section
gives it its context, slots and KV layout; every other key inherits from `[*]`.

## Tests

`cargo test --features huggingface`: the search and details parsers, the quant
and projector selection, the destination/id rules, the provenance row upsert,
the ini section add, the preset picker popup lines and the model_presets
module's own suite.
