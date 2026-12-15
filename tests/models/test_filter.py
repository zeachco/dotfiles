#!/usr/bin/env python3
"""Test suite for llamacpp/shared/_models.sh: the one reader of the router's
/v1/models that the bash layer shares (los-models, the resident filter behind
los-snapshot / los-restore / los-drain, the los-load listing, the menu's idle
drain, both update.sh scripts and _ai_tools.sh's resolver).

The bash layer carried seven copies of this parse before the partial existed,
and the two update.sh copies normalized only the dict form of `status`: on an
older router that reports a bare string, their parser crashed and the script
then called an alive router unreadable. These tests pin the one shared
contract -- the four modes, BOTH status shapes, the skip of entries without a
string id, and the rc that tells "the router serves no models" (rc 0, no
lines) from "the router said something else" (rc != 0).

No live router needed: bodies go in on stdin, and the fetcher is pointed at a
dead port and at a throwaway local server.

Run:  python3 -B tests/models/test_filter.py
"""
import http.server
import json
import os
import subprocess
import threading
import unittest

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
MODELS_SH = os.path.join(REPO, "llamacpp", "shared", "_models.sh")

# The two router shapes, same models: `status` is a dict on the current router
# and was a bare string on older ones. Every mode must read them the same.
STATES = [("a-loaded", "loaded"), ("b-loading", "loading"),
          ("c-sleeping", "sleeping"), ("d-unloaded", "unloaded")]


def body(shape):
    if shape == "dict":
        data = [{"id": mid, "status": {"value": st}} for mid, st in STATES]
    elif shape == "string":
        data = [{"id": mid, "status": st} for mid, st in STATES]
    return json.dumps({"data": data})


def bash(script, stdin=b""):
    """Run `script` in bash with _models.sh sourced; return (rc, stdout)."""
    p = subprocess.run(["bash", "-c", 'source "$1"; ' + script, "bash", MODELS_SH],
                       input=stdin, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    return p.returncode, p.stdout.decode()


class FilterModesTest(unittest.TestCase):
    """_los_filter_models: stdin body -> ids, per mode, for both status shapes."""

    def check_modes(self, shape):
        for mode, want in [
            (None, ["a-loaded", "b-loading", "c-sleeping", "d-unloaded"]),
            ("all", ["a-loaded", "b-loading", "c-sleeping", "d-unloaded"]),
            ("resident", ["a-loaded", "b-loading", "c-sleeping"]),
            ("loaded", ["a-loaded"]),
            ("status", ["a-loaded\tloaded", "b-loading\tloading",
                        "c-sleeping\tsleeping", "d-unloaded\tunloaded"]),
        ]:
            with self.subTest(shape=shape, mode=mode):
                rc, out = bash('_los_filter_models "%s"' % mode if mode
                               else "_los_filter_models",
                               body(shape).encode())
                self.assertEqual(rc, 0)
                self.assertEqual(out.splitlines(), want)

    def test_dict_status(self):
        self.check_modes("dict")

    def test_string_status(self):
        # The regression the two update.sh copies had: a bare-string status
        # crashed their parser instead of normalizing it.
        self.check_modes("string")

    def test_malformed_body_fails_loud(self):
        rc, out = bash("_los_filter_models all", b"{not json")
        self.assertNotEqual(rc, 0)
        self.assertEqual(out, "")

    def test_empty_list_is_not_a_failure(self):
        # rc 0 with no lines: the router answered and serves no models. A
        # caller must be able to tell this from the malformed body above.
        rc, out = bash("_los_filter_models resident", b'{"data": []}')
        self.assertEqual(rc, 0)
        self.assertEqual(out, "")

    def test_entries_without_a_string_id_are_skipped(self):
        # One malformed entry must not kill the list (the old los-models did
        # the same); a missing status is not resident and shows as "None".
        data = [{"id": 42, "status": "loaded"}, {"id": "ok", "status": "loaded"},
                {"id": "nostatus"}]
        rc, out = bash("_los_filter_models loaded",
                       json.dumps({"data": data}).encode())
        self.assertEqual((rc, out.splitlines()), (0, ["ok"]))
        rc, out = bash("_los_filter_models status",
                       json.dumps({"data": data}).encode())
        self.assertEqual((rc, out.splitlines()), (0, ["ok\tloaded", "nostatus\tNone"]))

    def test_unknown_mode_fails(self):
        rc, out = bash("_los_filter_models bogus", b'{"data": []}')
        self.assertNotEqual(rc, 0)
        self.assertEqual(out, "")


class FetcherTest(unittest.TestCase):
    """_los_model_ids <url> [mode] [timeout]: one GET, one filter, honest rc."""

    def test_dead_port_is_a_failure_not_an_empty_router(self):
        rc, out = bash('_los_model_ids http://127.0.0.1:1 resident')
        self.assertNotEqual(rc, 0)
        self.assertEqual(out, "")

    def test_double_source_is_a_no_op(self):
        # profile.sh pulls the partial in through _llama.sh AND _los_menu.sh.
        rc, out = bash('source "$1"; _los_model_ids http://127.0.0.1:1 all 1 >/dev/null; '
                       'source "$1"; type _los_filter_models >/dev/null && echo alive',
                       b"")
        self.assertEqual((rc, out.strip()), (0, "alive"))

    def test_end_to_end_against_a_local_server(self):
        # The fetcher must append /v1/models to the url and parse the body.
        served = body("dict").encode()

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_GET(self):
                if self.path != "/v1/models":
                    self.send_response(404)
                    self.end_headers()
                    return
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.end_headers()
                self.wfile.write(served)

            def log_message(self, *args):
                pass

        srv = http.server.HTTPServer(("127.0.0.1", 0), Handler)
        port = srv.server_address[1]
        threading.Thread(target=srv.serve_forever, daemon=True).start()
        try:
            rc, out = bash('_los_model_ids http://127.0.0.1:%d resident' % port)
            self.assertEqual((rc, out.splitlines()),
                             (0, ["a-loaded", "b-loading", "c-sleeping"]))
            rc, out = bash('_los_model_ids http://127.0.0.1:%d loaded' % port)
            self.assertEqual((rc, out.splitlines()), (0, ["a-loaded"]))
        finally:
            srv.shutdown()
            srv.server_close()


if __name__ == "__main__":
    unittest.main(verbosity=2)