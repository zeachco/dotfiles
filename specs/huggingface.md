# specs/huggingface.md — los huggingface (search and download GGUFs)

A los addon that searches HuggingFace for GGUF models from the model-list
filter, shows the repo's recommended llama.cpp details, and downloads the
picked quant into the router's model directory, ready to load.

The addon follows the addon rules in `llamacpp/los/addons/README.md`: it is a
feature-gated module inside the los crate (`feature = "huggingface"`), compiled
in by default on every box (`build-lib.sh`), with no new crate dependencies.
It shells out to `curl` for the network, the same way the fetch scripts and
`proxy.rs` do. When `curl` is missing or the network is down, the search
returns an error and the rest of los is unaffected.

## Layout

```
llamacpp/los/
  addons/huggingface/
    mod.rs            the module list
    domain.rs         the pure logic: HF API JSON parsing, quant + shard +
                      mmproj selection, destination id, provenance row,
                      models.ini section, fetch-recipe line. No I/O.
    daemon.rs         HuggingFaceAddon (HardwareAddon): the control-API
                      surface (search, details, download, job, cancel) and
                      the download thread. No TUI types.
    view.rs           the TUI side: the control-API client calls and the
                      search/preview/confirm data. No daemon types.
  src/tui.rs          mounts the view behind the feature: the filter query,
                      the remote rows in the list, the download confirmation
  src/daemon.rs       dispatches {"op":"huggingface",...} to the addon
  src/cli.rs          `los huggingface search|details|download|job`
```

## Search

- The TUI triggers a search when the trimmed model-list filter has **more than
  3 characters** (`MIN_QUERY_CHARS = 4`), after a ~300 ms pause in typing.
- API call: `{"op":"huggingface","action":"search","q":"<query>"}`.
- Upstream call: `GET <HF>/api/models?search=<q>&filter=gguf&sort=downloads&direction=-1&limit=20`.
  `<HF>` is `$HF`, default `https://huggingface.co` (same knob as
  `_fetch-lib.sh`). Gated and private repos are skipped.
- Results appear as extra rows **after** the local models: the row id is the
  repo (`owner/name`), the badge reads `huggingface`, and the row is not part
  of marks, load/unload, or any local model action.
- Rows are shown only while the filter still matches the query the results
  were fetched for.

## Details (the recommended llama.cpp context)

- Selecting a HuggingFace row fetches the repo details once and caches them:
  `{"op":"huggingface","action":"details","repo":"<owner/name>"}`.
- Upstream call: `GET <HF>/api/models/<repo>?blobs=true`. The addon reads:
  - `gguf.architecture` and `gguf.context_length` — the model's recommended
    context, from HuggingFace's own GGUF parse;
  - `siblings[]` — every `.gguf` file's path, size and LFS sha256.
- The preview shows architecture, the recommended context length (and its
  per-slot figure under the `[*]` `np`), the chosen quant and size.
- The response's `plan` carries everything the confirmation popup shows and
  the download runs:
  `repo`, `id`, `quant`, `files[]`, `total_bytes`, `context_length`,
  `architecture`, `dest`, `dest_display`, `already_on_disk`, `section`.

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
`~/models` on macOS (the same rule the fetch scripts use).

## Download and registration

- `{"op":"huggingface","action":"download","repo":"..."}` starts one download
  job at a time on a daemon thread and answers at once with the job. A second
  download while one runs is refused.
- Progress is polled with `{"op":"huggingface","action":"job"}`: `repo`, `id`,
  `phase` (`downloading` | `registering` | `done` | `failed` | `cancelled`),
  `total_bytes`, `done_bytes`, `files_total`, `files_done`, `error`, `started`.
  The TUI shows the percentage in the row's badge.
- Each file is fetched with `curl -L --fail --retry 10 --retry-delay 5
  --retry-all-errors -C -`, resumable; a file already at the expected size is
  skipped (the `_fetch-lib.sh` rule).
- `{"op":"huggingface","action":"cancel"}` stops the job.
- After the files land, the job writes, best effort (any failure is reported
  in the job's `error` while the phase stays `done`):
  - the `.provenance` rows in the destination directory (basename, repo,
    remote path, sha256, size) so `verify-models.sh` checks the bytes;
  - a `[id]` section in the preset ini with the recommended context,
    `c = <context_length>`, when the section does not exist yet (an existing
    section is kept);
  - the matching `fetch <repo> <file> <dest>` lines in the box's fetch script
    (before `fetch_verify`), so `llamacpp-audit` keeps reporting clean and a
    re-run of the fetch reproduces the model;
  - a router reload (`GET /v1/models?reload=1`), so the new model is listed
    without a restart.

## Refresh of a downloaded model

The router scans `<models-dir>` on the reload: a top-level `.gguf` appears as
its filename stem, a subdirectory as its directory name. The added section
gives it the recommended context; every other key inherits from `[*]`.

## Tests

`cargo test --features huggingface`: the search and details parsers, the quant
and projector selection, the destination/id rules, the provenance row upsert,
the ini section add and the fetch-recipe insert.
