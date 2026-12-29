---
name: vision-relay
description: >
  Relays image reading to local vision models with isolated no-thinking requests.
  Use when the user pastes or attaches many images, or one large-resolution image,
  or asks about an image the active model cannot see. A single small image on a
  vision-capable model is cheap in tokens: use the read tool directly and skip this
  skill. Check the router first (GET http://127.0.0.1:7080/v1/models, the routing
  target of auto): if that target has "image" in input_modalities and there is only
  one small image, stop. Otherwise read with a loaded local vision model (Qwen4 or
  gemma-4), one no-thinking request per image, in parallel. Cloud readers are
  opt-in only.
---

# Vision relay

Local models carry vision now. `Qwen4-35B-A3B` and `gemma-4-E2B` run with an mmproj
sidecar, and the router attaches it automatically (see the vision note at the bottom
of `llamacpp/archlinux/models.ini`). No pi config change is needed.

The `auto` alias resolves per request, so "can the session model see images" depends
on what the router resolved to at that moment. Do not trust the static catalog alone.
This skill reads images through isolated no-thinking requests and brings the text
reading back, so the session context stays small.

## Cost rule

- One small image and a vision-capable target: use the `read` tool on the file
  directly. Do not use this skill. A small image costs a few dozen tokens, once.
- Many images, one large image, or a text-only target: use this skill. Isolated
  requests pay tokens once and never stay in the session context.

## Step 0 — check the router

```bash
python3 - <<'EOF'
import json, urllib.request
data = json.load(urllib.request.urlopen("http://127.0.0.1:7080/v1/models", timeout=5))["data"]
auto = next((m for m in data if m["id"] == "auto"), None)
target = (auto or {}).get("routing", {}).get("target")
entry = next((m for m in data if m["id"] == target), None)
mods = (entry or {}).get("architecture", {}).get("input_modalities", [])
print("target:", target, "| modalities:", mods)
print("vision-capable" if "image" in mods else "text-only")
EOF
```

- vision-capable and one small image → stop, use the `read` tool.
- vision-capable but many or large images → continue to step 1, then step 2.
- text-only → continue, whatever the image size.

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

## Step 2 — read with a local vision model (parallel, no thinking)

One request per image, run in parallel, thinking off. Thinking models spend
completion tokens on a reasoning block and can return an empty `content` when
`max_tokens` is small. With thinking off the answer lands in `content` directly.
Measured on 2026-12-29: a 236x57 image cost 51 prompt + 8 completion tokens this way.

```bash
python3 - "<the user's question, verbatim>" <ABSOLUTE_PATH_1> [<ABSOLUTE_PATH_2> ...] <<'EOF'
import base64, json, os, sys, urllib.request
from concurrent.futures import ThreadPoolExecutor

question = sys.argv[1]
paths = sys.argv[2:]
PRIORITY = ["Qwen4-35B-A3B-Q4_K_M", "Qwen4-35B-A3B-Q8_0", "gemma-4-E2B-it-GGUF"]
loaded = {m["id"] for m in json.load(
    urllib.request.urlopen("http://127.0.0.1:7080/v1/models", timeout=5))["data"]
    if ((m.get("status") or {}).get("value")) == "loaded"}
pick = next((m for m in PRIORITY if m in loaded), None)
if pick is None:
    print("no loaded vision model (candidates: %s)" % ", ".join(PRIORITY),
          file=sys.stderr)
    sys.exit(3)
mime = {".png": "image/png", ".jpg": "image/jpeg", ".jpeg": "image/jpeg",
        ".webp": "image/webp", ".gif": "image/gif", ".bmp": "image/bmp"}

def read(path):
    ext = os.path.splitext(path)[1].lower()
    b64 = base64.b64encode(open(path, "rb").read()).decode()
    body = {"model": pick, "max_tokens": 1024,
            "chat_template_kwargs": {"enable_thinking": False},
            "messages": [{"role": "user", "content": [
                {"type": "text", "text": question},
                {"type": "image_url",
                 "image_url": {"url": "data:%s;base64,%s"
                               % (mime.get(ext, "image/png"), b64)}}]}]}
    req = urllib.request.Request("http://127.0.0.1:7080/v1/chat/completions",
        data=json.dumps(body).encode(), headers={"Content-Type": "application/json"})
    d = json.load(urllib.request.urlopen(req, timeout=300))
    return d["choices"][0]["message"]["content"]

print("MODEL: %s" % pick)
with ThreadPoolExecutor(max_workers=min(4, len(paths))) as ex:
    for path, content in zip(paths, ex.map(read, paths)):
        print("=== %s ===" % path)
        print(content)
EOF
```

- The pool is capped at 4 workers: llama.cpp queues requests past its slots, and
  more parallelism only adds latency.
- Exit 3 means nothing in the list is loaded. Do NOT cold-load one on your own:
  tell the user which models carry vision and give the command
  (`los load Qwen4-35B-A3B-Q4_K_M`), and offer to run the relay again once it is
  loaded, or to load it yourself only if the user agrees.
- A non-zero exit with any other message means the request failed: report the error
  to the user, do not loop.

## Cloud reader (opt-in only)

Never use cloud by default. Only when the user explicitly asks for a cloud reading,
spawn the `planner` subagent with `model: openrouter/auto` pinned explicitly, and give
it the same contract: the absolute temp path, the user's intent verbatim, and a
description with Overview / Visible text / Relevant details / Uncertainties. If the
cloud call fails on credits, a usage limit, a 429 or auth, do not retry it; go to
step 2 instead.

## Step 3 — verify and relay

- The reply must be a real reading (concrete content matching the image kind). If it
  reports an error or returns nothing usable: `ls -la` + `file <path>` the temp file,
  re-send once, then tell the user the relay failed. Trust the output, not the report.
- Relay the reading to the user, noting which model read it (the `MODEL:` line), then
  continue the original task using it.
- Clean up: `rm /tmp/vision-relay-*.{png,jpg,webp,gif,bmp}` when done.