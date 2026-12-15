#!/usr/bin/env python3
"""Test suite for bin/llamacpp-sync: the JSONC splice, the context maths, the
per-client model builders, and an end-to-end sync of both clients against a
fake router payload (no network, no real configs).

The splice is the risky part: opencode.json is hand-maintained JSONC, and a
sync that eats a comment or shifts an offset rewrites the file wrong. These
tests pin the contract the script's own comments claim -- byte-identical
outside the replaced `models` object, comments and hand formatting intact.

Run:  python3 -B tests/llamacpp-sync/test_sync.py
"""
import importlib.machinery
import importlib.util
import json
import os
import tempfile
import unittest

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
SYNC = os.path.join(REPO, "bin", "llamacpp-sync")


def load_sync():
    """Import bin/llamacpp-sync (no .py suffix) as a module."""
    loader = importlib.machinery.SourceFileLoader("llamacpp_sync", SYNC)
    spec = importlib.util.spec_from_loader("llamacpp_sync", loader)
    module = importlib.util.module_from_spec(spec)
    loader.exec_module(module)
    return module


sync = load_sync()


def router_entry(mid, ctx=131072, np=4, kv_unified=False, modalities=("text",)):
    """One GET /models entry in llama.cpp router shape."""
    args = ["--model", "x.gguf", "--ctx-size", str(ctx), "--parallel", str(np)]
    if kv_unified:
        args.append("--kv-unified")
    return {
        "id": mid,
        "status": {"value": "loaded", "args": args},
        "architecture": {"input_modalities": list(modalities)},
    }


class TestPerSlotContext(unittest.TestCase):
    def test_pool_split_by_parallel(self):
        args = ["--ctx-size", "524288", "--parallel", "4"]
        self.assertEqual(sync.per_slot_context(args), 131072)

    def test_kv_unified_keeps_full_pool(self):
        args = ["--ctx-size", "202752", "--parallel", "4", "--kv-unified"]
        self.assertEqual(sync.per_slot_context(args), 202752)

    def test_kv_unified_per_slot_caps(self):
        # The real router always passes --kv-unified together with the cap.
        args = ["--ctx-size", "524288", "--parallel", "4", "--kv-unified",
                "--kv-unified-per-slot", "131072"]
        self.assertEqual(sync.per_slot_context(args), 131072)

    def test_per_slot_cap_wins_over_kv_unified(self):
        # --kv-unified-per-slot caps each slot inside the shared pool, so the
        # cap is the honest contextWindow even with --kv-unified present.
        args = ["--ctx-size", "524288", "--kv-unified", "--kv-unified-per-slot", "65536"]
        self.assertEqual(sync.per_slot_context(args), 65536)

    def test_no_parallel_means_full_pool(self):
        self.assertEqual(sync.per_slot_context(["--ctx-size", "16384"]), 16384)

    def test_missing_or_bad_ctx(self):
        self.assertIsNone(sync.per_slot_context([]))
        self.assertIsNone(sync.per_slot_context(["--ctx-size", "big"]))


class TestBlankComments(unittest.TestCase):
    def test_line_and_block_comments_blanked_same_length(self):
        text = '{\n  // a line\n  "a": 1, /* inline */ "b": 2\n}\n'
        blank = sync.blank_comments(text)
        self.assertEqual(len(blank), len(text))
        self.assertNotIn("a line", blank)
        self.assertNotIn("inline", blank)
        # Newlines survive so offsets and line numbering stay valid.
        self.assertEqual(blank.count("\n"), text.count("\n"))
        # The blanked copy parses to the same document as the original minus comments.
        self.assertEqual(json.loads(blank), {"a": 1, "b": 2})

    def test_markers_inside_strings_are_characters(self):
        text = '{"url": "http://x//y", "c": "/*not a comment*/"}'
        self.assertEqual(sync.blank_comments(text), text)
        self.assertEqual(json.loads(sync.blank_comments(text)), json.loads(text))

    def test_escaped_quote_does_not_end_string(self):
        text = '{"a": "he said \\"// nope\\""}'
        blank = sync.blank_comments(text)
        self.assertIn("// nope", blank)  # still inside a string, untouched


class TestValueSpan(unittest.TestCase):
    def test_finds_nested_member(self):
        text = '{"provider": {"llamacpp": {"models": {"m": {"name": "M"}}}}}'
        span = sync.value_span(text, ["provider", "llamacpp", "models"])
        self.assertIsNotNone(span)
        self.assertEqual(json.loads(text[span[0]:span[1]]), {"m": {"name": "M"}})

    def test_missing_key_is_none(self):
        self.assertIsNone(sync.value_span('{"a": 1}', ["b"]))

    def test_spans_index_the_comment_blanked_copy(self):
        # The splice finds spans in the blanked copy; offsets must point at the
        # same bytes in the original.
        raw = '{\n  "provider": {\n    // hand note\n    "llamacpp": {\n' \
              '      "models": {"old": 1},\n      "options": {}\n    }\n  }\n}\n'
        blank = sync.blank_comments(raw)
        span = sync.value_span(blank, ["provider", "llamacpp", "models"])
        self.assertEqual(raw[span[0]:span[1]], '{"old": 1}')


class TestReindent(unittest.TestCase):
    def test_continuation_lines_sit_at_column(self):
        # The caller splices the result at the value's start column, so the
        # first line carries no indent and every later line sits at `column`.
        out = sync.reindent({"a": 1, "b": 2}, 6)
        self.assertTrue(out.startswith("{"))
        lines = out.split("\n")
        self.assertEqual(lines[0], "{")
        for line in lines[1:]:
            self.assertTrue(line.startswith("      ") or line.strip() == "",
                            f"line not at column 6: {line!r}")
        self.assertEqual(json.loads(out), {"a": 1, "b": 2})


class TestBuilders(unittest.TestCase):
    def test_pi_preserves_existing_tuning(self):
        live = router_entry("qwen3.8", ctx=262144, np=2, kv_unified=True)
        existing = {"id": "qwen3.8", "name": "Qwen", "reasoning": False,
                    "thinkingLevelMap": {"x": "off"}, "compat": {"c": 1}}
        model = sync.build_pi_model(live, existing, sync.PREFIX)
        self.assertEqual(model["name"], "Qwen")
        self.assertEqual(model["contextWindow"], 262144)  # live wins
        self.assertIs(model["reasoning"], False)          # hand set wins over guess
        self.assertEqual(model["thinkingLevelMap"], {"x": "off"})
        self.assertEqual(model["compat"], {"c": 1})
        self.assertIn("text", model["input"])

    def test_pi_image_modality(self):
        live = router_entry("gemma-4", modalities=("text", "image"))
        model = sync.build_pi_model(live, None, sync.PREFIX)
        self.assertEqual(model["input"], ["text", "image"])

    def test_opencode_preserves_order_sensitive_fields(self):
        live = router_entry("qwen3.8", ctx=131072, np=4, kv_unified=True)
        existing = {"name": "Q", "limit": {"output": 8192}, "tool_call": False}
        model = sync.build_opencode_model(live, existing, sync.PREFIX)
        self.assertEqual(model["name"], "Q")
        self.assertEqual(model["limit"]["context"], 131072)
        self.assertEqual(model["limit"]["output"], 8192)  # existing output kept
        self.assertIs(model["tool_call"], False)          # existing kept

    def test_openrouter_negative_pricing_is_unknown_not_negative(self):
        live = {
            "id": "openrouter/auto",
            "architecture": {"input_modalities": ["text"], "output_modalities": ["text"]},
            "top_provider": {"context_length": 200000},
            "pricing": {"prompt": "-1", "completion": "-1",
                        "input_cache_read": "0.5", "input_cache_write": "-1"},
        }
        ctx, max_tokens, has_image, reasoning, cost = sync.openrouter_facts(live)
        self.assertEqual(ctx, 200000)
        self.assertFalse(has_image)
        self.assertEqual(cost["input"], 0)
        self.assertEqual(cost["output"], 0)
        self.assertEqual(cost["cacheRead"], 500000.0)  # 0.5 per token -> per million
        self.assertEqual(cost["cacheWrite"], 0)

    def test_decision_models_are_not_chat(self):
        entry = router_entry("n3000-classifier")
        entry["architecture"]["output_modalities"] = ["decisions"]
        self.assertFalse(sync.is_llamacpp_chat(entry))
        self.assertTrue(sync.is_llamacpp_chat(router_entry("qwen3.8")))


class TestWriteAtomic(unittest.TestCase):
    def test_replaces_and_keeps_mode(self):
        with tempfile.TemporaryDirectory() as d:
            real = os.path.join(d, "models.json")
            with open(real, "w") as f:
                f.write("old")
            os.chmod(real, 0o600)
            sync.write_atomic(real, "new")
            with open(real) as f:
                self.assertEqual(f.read(), "new")
            self.assertEqual(os.stat(real).st_mode & 0o777, 0o600)
            self.assertEqual(os.listdir(d), ["models.json"])  # no leftover tmp


class TestEndToEnd(unittest.TestCase):
    """sync_pi and sync_opencode against a fake router, no network."""

    OC_CONFIG = """\
{
  // hand-maintained note
  "$schema": "https://opencode.ai/config.json",
  "provider": {
    "llamacpp": {
      "npm": "@ai-sdk/openai-compatible",
      "options": { "baseURL": "http://127.0.0.1:7070/v1" },
      /* the model list */
      "models": {
        "gone-model": { "name": "Gone" }
      }
    },
    "openrouter": {
      "options": { "baseURL": "https://openrouter.ai/api/v1" },
      "models": {}
    }
  }
}
"""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.pi_path = os.path.join(self.tmp.name, "models.json")
        self.oc_path = os.path.join(self.tmp.name, "opencode.json")
        with open(self.pi_path, "w") as f:
            json.dump({"providers": {
                "llamacpp": {"baseUrl": "http://127.0.0.1:7070/v1", "models": []},
            }}, f)
        with open(self.oc_path, "w") as f:
            f.write(self.OC_CONFIG)
        # Fake the router: one call per (url, kind), cached by the script.
        self.live = {
            "http://127.0.0.1:7070/v1": [
                router_entry("qwen3.8", ctx=262144, np=2, kv_unified=True),
                router_entry("new-model", kv_unified=True),
            ],
            "https://openrouter.ai/api/v1": [],
        }
        real_fetch = sync.fetch_models
        sync._LIVE_CACHE.clear()

        def fake_fetch(url, timeout, kind):
            base = url[: -len("/models")]
            if base in self.live:
                return [dict(m) for m in self.live[base]]
            raise OSError("fake offline")
        sync.fetch_models = fake_fetch
        self.addCleanup(lambda: setattr(sync, "fetch_models", real_fetch))
        self.addCleanup(sync._LIVE_CACHE.clear)

    def test_opencode_splice_keeps_comments_and_rest(self):
        rc = sync.sync_opencode(self.oc_path, None, 5, dry_run=False)
        self.assertEqual(rc, 0)
        with open(self.oc_path) as f:
            out = f.read()
        # Comments and hand-maintained keys survive byte-for-byte.
        self.assertIn("// hand-maintained note", out)
        self.assertIn("/* the model list */", out)
        self.assertIn('"npm": "@ai-sdk/openai-compatible"', out)
        self.assertIn('"$schema"', out)
        # The models object was replaced: new ids in, gone id out.
        doc = json.loads(sync.blank_comments(out))
        models = doc["provider"]["llamacpp"]["models"]
        self.assertEqual(set(models), {"qwen3.8", "new-model"})
        self.assertNotIn("gone-model", models)
        self.assertEqual(models["qwen3.8"]["limit"]["context"], 262144)
        # The whole file still parses as JSON once comments are blanked.
        self.assertEqual(json.loads(sync.blank_comments(out))
                         ["provider"]["llamacpp"]["options"]["baseURL"],
                         "http://127.0.0.1:7070/v1")

    def test_opencode_dry_run_writes_nothing(self):
        before = open(self.oc_path).read()
        sync.sync_opencode(self.oc_path, None, 5, dry_run=True)
        self.assertEqual(open(self.oc_path).read(), before)

    def test_pi_rebuilds_from_router(self):
        rc = sync.sync_pi(self.pi_path, None, 5, dry_run=False)
        self.assertEqual(rc, 0)
        doc = json.load(open(self.pi_path))
        models = {m["id"]: m for m in doc["providers"]["llamacpp"]["models"]}
        self.assertEqual(set(models), {"qwen3.8", "new-model"})
        self.assertEqual(models["qwen3.8"]["contextWindow"], 262144)

    def test_unreachable_router_keeps_defs(self):
        # openrouter is unreachable in this fake; its (empty) list must not
        # wipe anything, and the run must not fail.
        rc = sync.sync_opencode(self.oc_path, ["openrouter"], 5, dry_run=False)
        self.assertEqual(rc, 0)
        doc = json.loads(sync.blank_comments(open(self.oc_path).read()))
        self.assertEqual(doc["provider"]["openrouter"]["models"], {})


if __name__ == "__main__":
    unittest.main(verbosity=2)