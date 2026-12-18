---
name: vision-relay
description: >
  Relayed image reading for non-vision models. Use when the active model
  cannot see images (check $PI_MODEL against the input capabilities in
  ~/.pi/agent/models.json; the current default model may be text-only) and
  the user pasted an image, attached one, or asks about a screenshot/image
  the model cannot view. Spawns the planner subagent (GPT-5.6 Luna
  via OpenAI Codex, vision-capable) that reads the image and returns a
  structured description. If the cloud relay is unavailable (out of tokens or
  credits), fall back to a loaded local vision model (gemma-4 or qwen4) by
  calling the router directly. Do NOT use when $PI_MODEL is a vision-capable
  model (any model with "image" in its input list in ~/.pi/agent/models.json)
  — just use the read tool directly then.
---

# Vision relay

The active model here may be text-only (check $PI_MODEL against the input
capabilities in `~/.pi/agent/models.json`). When text-only, it receives
pasted images as a placeholder (typically "Read image file [image/png]")
with **no file path and no pixels**. This skill gets the image to a vision
model (the `planner` subagent, GPT-5.6 Luna via OpenAI Codex) and brings
the description back.

## When to use

1. Check `$PI_MODEL`.
   - Vision-capable (any model with `"image"` in `input` in
     `~/.pi/agent/models.json`) → **stop, don't use this skill**; use the
     `read` tool on the image file directly.
   - Text-only (no `"image"` in `input` in `~/.pi/agent/models.json`) and the
     user pasted/attached an image or asks about one → continue.
2. The primary reader is the cloud `planner` subagent (step 2): GPT-5.6 Luna
   via OpenAI Codex (`openai-codex/gpt-5.6-luna`), which reads images natively.
   The `planner` agent itself runs on the local `auto` router, which is
   text-only, so the model MUST be passed explicitly. This is the one
   deliberate cloud exception; the user may revoke it at any time.
3. If the cloud reader is unavailable — credits exhausted, usage limit, 429,
   auth failure — fall back to a local vision model (step 2b): gemma-4 or
   qwen4, whichever is loaded. They are kept out of pi's catalog
   (`llamacpp-sync`, `PI_HIDDEN`), so the fallback calls the router over HTTP
   directly, never through a subagent.

## Step 1 — locate the image bytes

- **Explicit path in the user's message** → use it. Skip to step 2.
- **Pasted image (no path visible)** → the image bytes are base64 in the
  current session file. Extract the newest one:

```bash
python3 - <<'EOF'
import base64, glob, json, os, sys, time
path = os.environ.get('PI_SESSION_FILE', '')
if not path:
    cands = glob.glob(os.path.expanduser('~/.pi/agent/sessions/*/*.jsonl'))
    if not cands:
        sys.exit('no session file found')
    path = max(cands, key=os.path.getmtime)  # current session is being written
last_user, last_any = None, None
with open(path) as f:
    for line in f:
        if '"type":"image"' not in line:
            continue
        try:
            obj = json.loads(line)
        except Exception:
            continue
        m = obj.get('message') or {}
        c = m.get('content')
        if not isinstance(c, list) or not any(
            isinstance(x, dict) and x.get('type') == 'image' for x in c
        ):
            continue
        rec = (m.get('role'), c, [x.get('text', '')[:120] for x in c
                                 if isinstance(x, dict) and x.get('type') == 'text'])
        if m.get('role') == 'user':
            last_user = rec
        last_any = rec
rec = last_user or last_any
if rec is None:
    sys.exit('no image found in session file')
role, c, texts = rec
ext = {'image/png': 'png', 'image/jpeg': 'jpg', 'image/webp': 'webp',
       'image/gif': 'gif', 'image/bmp': 'bmp'}.get(
    next(x.get('mimeType') for x in c
         if isinstance(x, dict) and x.get('type') == 'image'), 'bin')
stamp = int(time.time())
for i, x in enumerate(
    x for x in c if isinstance(x, dict) and x.get('type') == 'image'
):
    out = f'/tmp/vision-relay-{stamp}-{i + 1}.{ext}'
    with open(out, 'wb') as fh:
        fh.write(base64.b64decode(x['data']))
    print(out)
print(f'FROM: {role} message, sibling text: {texts}', file=sys.stderr)
EOF
```

The script prints the temp file path(s) to stdout and the source context to
stderr — sanity-check the stderr line: the image should come from the
user's most recent paste (or a `read` tool result of a path the user gave).

- **No image found and no path** → ask the user to save the image to a file
  and share the path. Don't guess.

## Step 2 — spawn the planner subagent

The subagent is a fresh process that has NOT seen this conversation. Its
task must be self-contained: exact absolute path, the user's intent
verbatim, and the output contract. Use the `planner` agent with the model
pinned explicitly (the planner profile alone is text-only):

```
agent: planner
model: openai-codex/gpt-5.6-luna
task:
  You are describing an image for another model that cannot see.
  1. Use the read tool on: <ABSOLUTE_TEMP_PATH>
     (it is an image file; it will be attached to your context).
  2. What the user is looking for: "<their question or intent, verbatim>"

  Return ONLY a description, in this structure:
  - Overview: what the image shows (1–3 sentences)
  - Visible text: ALL text in the image, transcribed verbatim, in order
    (UI labels, code, error messages, filenames, numbers)
  - Relevant details: the specifics that answer the question above
    (values, states, positions, what changed, what is highlighted)
  - Uncertainties: anything blurry, cut off, or ambiguous

  Use the read tool only; do no other work.
```

For multiple images, pass all paths in step 1 and describe each.

If the call fails on credits, a usage limit, a 429 or auth — or the user says
the cloud model is out of tokens — do NOT retry it. Go to step 2b.

## Step 2b — local vision fallback (cloud unavailable)

Local vision models exist on the router and read images correctly. Verified
2026-12-14 with a test image: `gemma-4-E2B` and `Qwen4-35B-A3B` both answered
image questions through the router. The router attaches each model dir's
mmproj sidecar to the child automatically (see the vision note at the bottom
of `llamacpp/archlinux/models.ini`); no pi config change is needed.

Pick the first LOADED vision model, gemma first (small, dedicated vision
path): `gemma-4-E2B-it-GGUF`, then `Qwen4-35B-A3B-Q8_0`, then
`Qwen4-35B-A3B-Q4_K_M`. Both are thinking models, so the answer lands in
`content` after a reasoning block; the snippet below prints only `content`.

```bash
python3 - "<ABSOLUTE_TEMP_PATH>" "<the user's question, verbatim>" <<'EOF'
import base64, json, os, sys, urllib.request
path, question = sys.argv[1], sys.argv[2]
PRIORITY = ["gemma-4-E2B-it-GGUF", "Qwen4-35B-A3B-Q8_0", "Qwen4-35B-A3B-Q4_K_M"]
loaded = {m["id"] for m in json.load(
    urllib.request.urlopen("http://127.0.0.1:7070/v1/models", timeout=5))["data"]
    if ((m.get("status") or {}).get("value")) == "loaded"}
pick = next((m for m in PRIORITY if m in loaded), None)
if pick is None:
    print("no loaded vision model (candidates: %s)" % ", ".join(PRIORITY),
          file=sys.stderr)
    sys.exit(3)
mime = {".png": "image/png", ".jpg": "image/jpeg", ".jpeg": "image/jpeg",
        ".webp": "image/webp", ".gif": "image/gif",
        ".bmp": "image/bmp"}.get(os.path.splitext(path)[1].lower(), "image/png")
b64 = base64.b64encode(open(path, "rb").read()).decode()
body = {"model": pick, "max_tokens": 4096, "messages": [{"role": "user", "content": [
    {"type": "text", "text": question},
    {"type": "image_url", "image_url": {"url": "data:%s;base64,%s" % (mime, b64)}}]}]}
req = urllib.request.Request("http://127.0.0.1:7070/v1/chat/completions",
    data=json.dumps(body).encode(), headers={"Content-Type": "application/json"})
d = json.load(urllib.request.urlopen(req, timeout=300))
print("MODEL: %s" % pick)
print(d["choices"][0]["message"]["content"])
EOF
```

- Exit 3 means nothing in the list is loaded. Do NOT cold-load one on your
  own: tell the user which models carry vision and give the command
  (`los load gemma-4-E2B-it-GGUF` — ~6 GiB, sleeps again after 10 min idle),
  and offer to run the relay again once it is loaded, or to load it yourself
  only if the user agrees.
- A non-zero exit with any other message means the request failed: report the
  error to the user, do not loop.
- For multiple images, run the snippet once per path.

## Step 3 — verify and relay

- The subagent's reply must be a real description (concrete content
  matching the image kind). If it reports an error or returns nothing
  usable: `ls -la` + `file <path>` the temp file, re-send once, then tell
  the user the relay failed. Trust the output, not the report.
- Relay the description to the user, noting it is a relayed reading (the
  model cannot see the image itself) and, for the step 2b fallback, which
  local model read it (the `MODEL:` line), then continue the original task
  using it.
- Clean up: `rm /tmp/vision-relay-*.{png,jpg,webp,gif,bmp}` when done.
