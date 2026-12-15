#!/usr/bin/env python3
"""Test suite for bin/llamacpp-audit: the local-router filter, the model
directory scan, the preset cascade, the client row builders, the context
maths, and the recipe parsers. Everything runs against temp trees and fake
config files -- no router, no network, no real ~/models needed.

The local-router filter (serves_local_router / local_router_rows) is the part
that matters most: before it, every cloud model in the client configs was
flagged as "missing" and real drift was buried under hundreds of false
positives. These tests pin both halves of that contract: local-router rows
are still checked, cloud and alias rows are never flagged.

Run:  python3 -B tests/audit/test_audit.py
"""
import importlib.machinery
import importlib.util
import json
import os
import socket
import tempfile
import unittest

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
AUDIT = os.path.join(REPO, "bin", "llamacpp-audit")

# The same short name serves_local_router() computes from the host.
HOST_SHORT = socket.gethostname().split(".")[0].lower()


def load_audit():
    """Import bin/llamacpp-audit (no .py suffix) as a fresh module.

    A fresh module per test keeps findings/notes and the path globals clean.
    """
    loader = importlib.machinery.SourceFileLoader("llamacpp_audit", AUDIT)
    spec = importlib.util.spec_from_loader("llamacpp_audit", loader)
    module = importlib.util.module_from_spec(spec)
    loader.exec_module(module)
    return module


class AuditTest(unittest.TestCase):
    """Base: a fresh audit module plus a temp tree to point its globals at."""

    def setUp(self):
        self.audit = load_audit()
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = self.tmp.name
        # Hermetic by default: every path global points inside the temp tree,
        # so a test that forgets to set one reads an empty dir, never the real
        # ~/models or ~/dotfiles configs.
        self.audit.SERVED = os.path.join(self.root, "llama")
        self.audit.MODELS = os.path.join(self.root, "models")
        self.audit.INI = os.path.join(self.root, "models.ini")
        self.audit.OPENCODE = os.path.join(self.root, "opencode.json")
        self.audit.PI_MODELS = os.path.join(self.root, "models.json")
        self.audit.FETCH_SCRIPTS = []

    def write(self, relpath, text):
        path = os.path.join(self.root, relpath)
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w") as fh:
            fh.write(text)
        return path

    def touch(self, relpath):
        return self.write(relpath, "")


class TestServesLocalRouter(AuditTest):
    def test_loopback_and_host_names_on_7070(self):
        for base in ("http://127.0.0.1:7070", "http://localhost:7070",
                     "http://[::1]:7070", f"http://{HOST_SHORT}:7070",
                     f"http://{HOST_SHORT}.local:7070"):
            self.assertTrue(self.audit.serves_local_router(base), base)

    def test_path_and_case_do_not_matter(self):
        self.assertTrue(self.audit.serves_local_router("http://127.0.0.1:7070/v1"))
        self.assertTrue(self.audit.serves_local_router("http://LOCALHOST:7070"))
        self.assertTrue(self.audit.serves_local_router("https://127.0.0.1:7070"))

    def test_other_ports_are_not_the_router(self):
        # :7080 is the auto alias router; it serves aliases, not files.
        self.assertFalse(self.audit.serves_local_router("http://127.0.0.1:7080"))
        self.assertFalse(self.audit.serves_local_router("http://127.0.0.1:7071"))
        self.assertFalse(self.audit.serves_local_router("http://127.0.0.1"))

    def test_cloud_providers_are_never_local(self):
        self.assertFalse(self.audit.serves_local_router("https://openrouter.ai/api/v1"))
        self.assertFalse(self.audit.serves_local_router("https://api.anthropic.com"))

    def test_lan_ip_is_a_missed_check_never_a_false_alarm(self):
        # Documented behaviour: a row pointing at the router by LAN IP is
        # skipped, so the check can miss drift but can never invent it.
        self.assertFalse(self.audit.serves_local_router("http://10.0.0.215:7070"))

    def test_malformed_and_empty(self):
        for base in ("", None, "garbage", "http://127.0.0.1:99999",
                     "http://127.0.0.1:abc"):
            self.assertFalse(self.audit.serves_local_router(base), repr(base))


class TestLocalRouterRows(AuditTest):
    ROWS = [
        ("pi", "llamacpp", "http://127.0.0.1:7070", "qwen3.8", 16384),
        ("pi", "llamacpp-auto", "http://127.0.0.1:7080", "auto", 16384),
        ("opencode", "openrouter", "https://openrouter.ai/api/v1", "gpt-5", None),
        ("opencode", "llamacpp", "http://127.0.0.1:7070/v1", "glm-4.7", 8192),
    ]

    def test_only_local_router_rows_survive(self):
        kept = self.audit.local_router_rows(self.ROWS)
        self.assertEqual([r[3] for r in kept], ["qwen3.8", "glm-4.7"])

    def test_empty_rows(self):
        self.assertEqual(self.audit.local_router_rows([]), [])


class TestServedModels(AuditTest):
    def test_top_level_gguf_id_is_the_stem(self):
        self.touch("llama/single.gguf")
        self.assertEqual(list(self.audit.served_models()), ["single"])

    def test_mmproj_at_top_level_is_not_a_model(self):
        self.touch("llama/mmproj-F16.gguf")
        self.assertEqual(self.audit.served_models(), {})

    def test_subdirectory_id_is_the_directory_name(self):
        self.touch("llama/qwen3.8/main.gguf")
        out = self.audit.served_models()
        self.assertEqual(list(out), ["qwen3.8"])
        self.assertTrue(out["qwen3.8"].endswith("main.gguf"))

    def test_split_model_any_shard_represents_it(self):
        self.touch("llama/split/a-00001-of-00002.gguf")
        self.touch("llama/split/a-00002-of-00002.gguf")
        self.touch("llama/split/mmproj-F16.gguf")
        out = self.audit.served_models()
        self.assertEqual(list(out), ["split"])
        # The first non-mmproj shard in sort order stands for the model.
        self.assertTrue(out["split"].endswith("a-00001-of-00002.gguf"))

    def test_directory_with_only_mmproj_is_not_a_model(self):
        self.touch("llama/orphan/mmproj-F16.gguf")
        self.assertEqual(self.audit.served_models(), {})

    def test_missing_directory(self):
        self.audit.SERVED = os.path.join(self.root, "nope")
        self.assertEqual(self.audit.served_models(), {})

    def test_real_home_is_never_read(self):
        # Guard against a future refactor that recomputes the globals from ~
        # inside a function instead of reading the module attribute.
        self.touch("llama/single.gguf")
        self.assertNotIn("qwen3.8", self.audit.served_models())


class TestAllGgufs(AuditTest):
    def test_parked_and_tier_dirs_are_skipped(self):
        for rel in ("models/a.gguf", "models/sub/b.gguf",
                    "models/archive/c.gguf", "models/retired/d.gguf",
                    "models/light/e.gguf", "models/heavy/f.gguf",
                    "models/cheap/g.gguf"):
            self.touch(rel)
        self.audit.MODELS = os.path.join(self.root, "models")
        found = sorted(os.path.basename(p) for p in self.audit.all_ggufs())
        self.assertEqual(found, ["a.gguf", "b.gguf"])


class TestReadJsonLenient(AuditTest):
    def test_full_line_comments_are_stripped(self):
        path = self.write("cfg.jsonc",
                          "// leading comment\n"
                          '{\n'
                          '  // inner comment\n'
                          '  "a": 1\n'
                          '}\n')
        self.assertEqual(self.audit.read_json_lenient(path), {"a": 1})

    def test_double_slash_inside_a_string_is_kept(self):
        path = self.write("cfg.jsonc",
                          '{"url": "http://example.com/x"}\n')
        self.assertEqual(self.audit.read_json_lenient(path),
                         {"url": "http://example.com/x"})


class TestPresetCascade(AuditTest):
    INI = """\
version = 1

[*]
ctx-size = 4096
kv-unified = true

[qwen3.8]
model = ~/models/llama/qwen3.8/main.gguf

[split]
parallel = 4
kv-unified = false
"""

    def test_missing_ini(self):
        self.audit.INI = os.path.join(self.root, "nope.ini")
        self.assertIsNone(self.audit.read_ini())
        self.assertEqual(self.audit.base_section(), {})
        self.assertEqual(self.audit.preset_sections(), {})

    def test_base_section_is_the_star_block(self):
        self.audit.INI = self.write("models.ini", self.INI)
        self.assertEqual(self.audit.base_section(),
                         {"ctx-size": "4096", "kv-unified": "true"})

    def test_sections_cascade_the_base(self):
        self.audit.INI = self.write("models.ini", self.INI)
        secs = self.audit.preset_sections()
        self.assertEqual(set(secs), {"qwen3.8", "split"})
        # Inherited from [*] ...
        self.assertEqual(secs["qwen3.8"]["ctx-size"], "4096")
        self.assertEqual(secs["qwen3.8"]["kv-unified"], "true")
        # ... overridden by the section.
        self.assertEqual(secs["split"]["kv-unified"], "false")
        self.assertEqual(secs["split"]["parallel"], "4")


class TestClientModels(AuditTest):
    OPENCODE = """\
// full-line comment, the JSONC shape opencode.json actually has
{
  "provider": {
    "llamacpp": {
      "options": {"baseURL": "http://127.0.0.1:7070"},
      "models": {"qwen3.8": {"limit": {"context": 16384}}}
    },
    "openrouter": {
      "options": {"baseURL": "https://openrouter.ai/api/v1"},
      "models": {"gpt-5": {}}
    }
  },
  "agent": {"helper": {"model": "llamacpp/ghost"}},
  "model": "llamacpp/qwen3.8",
  "small_model": "llamacpp/ghost2"
}
"""
    PI_MODELS = {
        "providers": {
            "llamacpp": {
                "baseUrl": "http://127.0.0.1:7070",
                "models": [{"id": "qwen3.8", "contextWindow": 16384}],
            }
        }
    }

    def setUp(self):
        super().setUp()
        self.audit.OPENCODE = self.write("opencode.json", self.OPENCODE)
        self.audit.PI_MODELS = self.write("models.json", json.dumps(self.PI_MODELS))

    def test_rows_from_both_clients(self):
        rows = self.audit.client_models()
        self.assertIn(("pi", "llamacpp", "http://127.0.0.1:7070", "qwen3.8", 16384), rows)
        self.assertIn(("opencode", "llamacpp", "http://127.0.0.1:7070", "qwen3.8", 16384), rows)
        self.assertIn(("opencode", "openrouter", "https://openrouter.ai/api/v1", "gpt-5", None), rows)

    def test_undeclared_references_are_flagged(self):
        self.audit.client_models()
        text = "\n".join(self.audit.findings)
        self.assertIn("llamacpp/ghost", text)   # agent
        self.assertIn("llamacpp/ghost2", text)  # small_model
        # The declared model is not.
        self.assertNotIn("llamacpp/qwen3.8 is not declared", text)

    def test_missing_files_yield_no_rows(self):
        self.audit.OPENCODE = os.path.join(self.root, "no.json")
        self.audit.PI_MODELS = os.path.join(self.root, "no2.json")
        self.assertEqual(self.audit.client_models(), [])


class TestCheckClients(AuditTest):
    """The regression the local-router filter exists for: cloud rows must
    never be flagged, local rows with a missing model must be."""

    def setUp(self):
        super().setUp()
        self.touch("llama/qwen3.8/main.gguf")
        self.audit.SERVED = os.path.join(self.root, "llama")

    def rows(self):
        return [
            ("pi", "llamacpp", "http://127.0.0.1:7070", "qwen3.8", 16384),
            ("pi", "llamacpp", "http://127.0.0.1:7070", "gone-model", 16384),
            ("pi", "llamacpp-auto", "http://127.0.0.1:7080", "auto", 16384),
            ("opencode", "openrouter", "https://openrouter.ai/api/v1", "gpt-5", None),
        ]

    def test_missing_local_model_is_flagged(self):
        self.audit.check_clients(self.rows())
        self.assertEqual(len(self.audit.findings), 1)
        self.assertIn("gone-model", self.audit.findings[0])

    def test_cloud_and_alias_rows_are_never_flagged(self):
        self.audit.check_clients(self.rows())
        text = "\n".join(self.audit.findings)
        self.assertNotIn("gpt-5", text)
        self.assertNotIn("auto", text)

    def test_present_model_is_clean(self):
        self.audit.check_clients([r for r in self.rows() if r[3] == "qwen3.8"])
        self.assertEqual(self.audit.findings, [])


class TestCheckContext(AuditTest):
    INI = """\
version = 1

[*]
ctx-size = 4096

[split]
parallel = 4
kv-unified = false

[uni]
ctx-size = 8192
kv-unified = true

[capped]
ctx-size = 8192
kv-unified = true
kv-unified-per-slot = 2048
"""

    def setUp(self):
        super().setUp()
        self.audit.INI = self.write("models.ini", self.INI)
        self.touch("llama/autodetected/main.gguf")  # no section: inherits [*]
        self.audit.SERVED = os.path.join(self.root, "llama")

    def row(self, mid, ctx, base="http://127.0.0.1:7070"):
        return [("pi", "llamacpp", base, mid, ctx)]

    def test_pool_split_by_parallel(self):
        # [*] ctx-size 4096, parallel 4 -> 1024 per slot.
        self.audit.check_context(self.row("split", 1024))
        self.assertEqual(self.audit.findings, [])
        self.audit.check_context(self.row("split", 2048))
        self.assertEqual(len(self.audit.findings), 1)
        self.assertIn("1024 per slot", self.audit.findings[0])

    def test_kv_unified_keeps_the_full_pool(self):
        self.audit.check_context(self.row("uni", 8192))
        self.assertEqual(self.audit.findings, [])
        self.audit.check_context(self.row("uni", 8193))
        self.assertEqual(len(self.audit.findings), 1)

    def test_kv_unified_per_slot_caps(self):
        self.audit.check_context(self.row("capped", 2048))
        self.assertEqual(self.audit.findings, [])
        self.audit.check_context(self.row("capped", 2049))
        self.assertEqual(len(self.audit.findings), 1)

    def test_autodetected_model_inherits_the_star_block(self):
        # No [autodetected] section: it inherits [*] ctx-size 4096, np 1.
        self.audit.check_context(self.row("autodetected", 4096))
        self.assertEqual(self.audit.findings, [])
        self.audit.check_context(self.row("autodetected", 4097))
        self.assertEqual(len(self.audit.findings), 1)

    def test_cloud_rows_are_skipped(self):
        self.audit.check_context(self.row("split", 10 ** 9,
                                          base="https://openrouter.ai/api/v1"))
        self.assertEqual(self.audit.findings, [])

    def test_client_without_context_is_skipped(self):
        self.audit.check_context(self.row("split", None))
        self.assertEqual(self.audit.findings, [])


class TestCheckPresets(AuditTest):
    def setUp(self):
        super().setUp()
        self.touch("llama/present/main.gguf")
        self.audit.SERVED = os.path.join(self.root, "llama")
        self.audit.FETCH_SCRIPTS = [self.write("fetch.sh",
                                               "fetch some/repo declared-model.gguf "
                                               '"$HOME/models/llama"\n')]

    def test_missing_explicit_model_path(self):
        self.audit.INI = self.write("models.ini",
                                    "[gone]\nmodel = /nonexistent/x.gguf\n")
        self.audit.check_presets()
        self.assertEqual(len(self.audit.findings), 1)
        self.assertIn("does not exist", self.audit.findings[0])

    def test_declared_but_absent_with_recipe_is_a_note(self):
        self.audit.INI = self.write("models.ini", "[declared-model]\nctx-size = 1\n")
        self.audit.check_presets()
        self.assertEqual(self.audit.findings, [])
        self.assertTrue(any("declared-model" in n for n in self.audit.notes))

    def test_absent_without_recipe_is_a_finding(self):
        self.audit.INI = self.write("models.ini", "[orphan]\nctx-size = 1\n")
        self.audit.check_presets()
        self.assertEqual(len(self.audit.findings), 1)
        self.assertIn("orphan", self.audit.findings[0])

    def test_present_sectionless_model_is_clean(self):
        self.audit.INI = self.write("models.ini", "[*]\nctx-size = 1\n")
        self.audit.check_presets()
        self.assertEqual(self.audit.findings, [])


class TestCheckRecipes(AuditTest):
    def setUp(self):
        super().setUp()
        self.audit.MODELS = os.path.join(self.root, "models")

    def test_gguf_without_recipe_is_a_finding(self):
        self.touch("models/uncovered.gguf")
        self.audit.FETCH_SCRIPTS = [self.write("fetch.sh", "fetch r other.gguf d\n")]
        self.audit.check_recipes()
        self.assertEqual(len(self.audit.findings), 1)
        self.assertIn("uncovered.gguf", self.audit.findings[0])

    def test_directory_covered_by_a_dir_recipe_is_a_note(self):
        self.touch("models/dirmod/y-quant.gguf")
        self.audit.FETCH_SCRIPTS = [self.write("fetch.sh",
                                               'fetch_dir_model r "$HOME/models/llama/dirmod" \\\n'
                                               "  y-other.gguf\n")]
        self.audit.check_recipes()
        self.assertEqual(self.audit.findings, [])
        self.assertTrue(any("dirmod" in n and "directory" in n for n in self.audit.notes))

    def test_symlink_is_a_note_not_a_finding(self):
        target = self.touch("models/real.gguf")
        self.audit.FETCH_SCRIPTS = [self.write("fetch.sh", "fetch r real.gguf d\n")]
        os.symlink(target, os.path.join(self.root, "models", "link.gguf"))
        self.audit.check_recipes()
        self.assertTrue(any("symlink" in n for n in self.audit.notes))
        self.assertFalse(any("link.gguf" in f for f in self.audit.findings))


class TestRecipeMap(AuditTest):
    SCRIPT = """\
# fetch commented/repo ignored.gguf "$HOME/models/llama"
fetch unsloth/GLM-4.7-Flash-GGUF GLM-4.7-Flash-UD-Q4_K_XL.gguf "$HOME/models/llama"
fetch_dir_model unsloth/Qwen3.8-27B-GGUF "$HOME/models/llama/qwen3.8" \\
  Qwen3.8-27B-UD-Q4_K_M.gguf \\
  mmproj-F16.gguf
"""

    def test_both_forms_keyed_by_directory_and_basename(self):
        fake_home = os.path.join(self.root, "home")
        old = os.environ.get("HOME")
        os.environ["HOME"] = fake_home

        def restore_home():
            if old is None:
                os.environ.pop("HOME", None)
            else:
                os.environ["HOME"] = old

        self.addCleanup(restore_home)
        self.audit.FETCH_SCRIPTS = [self.write("fetch.sh", self.SCRIPT)]
        m = self.audit.recipe_map()
        # Commented lines are skipped.
        self.assertFalse(any(b == "ignored.gguf" for (_d, b) in m))
        # Single-file form: (dest dir, basename) -> (repo, remote path).
        self.assertEqual(m[(os.path.join(fake_home, "models/llama"),
                            "GLM-4.7-Flash-UD-Q4_K_XL.gguf")],
                         ("unsloth/GLM-4.7-Flash-GGUF", "GLM-4.7-Flash-UD-Q4_K_XL.gguf"))
        # Dir form: continuations joined, every file keyed under the dest dir.
        d = os.path.join(fake_home, "models/llama/qwen3.8")
        self.assertEqual(m[(d, "Qwen3.8-27B-UD-Q4_K_M.gguf")],
                         ("unsloth/Qwen3.8-27B-GGUF", "Qwen3.8-27B-UD-Q4_K_M.gguf"))
        self.assertEqual(m[(d, "mmproj-F16.gguf")],
                         ("unsloth/Qwen3.8-27B-GGUF", "mmproj-F16.gguf"))


if __name__ == "__main__":
    unittest.main(verbosity=2)