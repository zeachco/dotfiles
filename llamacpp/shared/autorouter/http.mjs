// HTTP plumbing: body reading, response shaping, and the upstream forwarder
// (JSON + SSE `model`-field rewriting for aliased requests).

import { Readable, Transform } from "node:stream";
import { UPSTREAM, REQUEST_TIMEOUT_MS } from "./config.mjs";
import { HttpError } from "./core.mjs";

export function readBody(req) {
  return new Promise((resolve, reject) => {
    const chunks = [];
    let size = 0;
    req.on("data", (c) => {
      size += c.length;
      if (size > 256 * 1024 * 1024) {
        reject(new HttpError(413, "request body too large"));
        req.destroy();
        return;
      }
      chunks.push(c);
    });
    req.on("end", () => resolve(Buffer.concat(chunks)));
    req.on("error", reject);
  });
}

export function json(res, status, obj) {
  const body = JSON.stringify(obj);
  res.writeHead(status, { "content-type": "application/json", "content-length": Buffer.byteLength(body) });
  res.end(body);
}

export function fail(res, err) {
  if (res.headersSent) { res.end(); return; }
  json(res, err.status || 502, { error: { message: err.message, type: "auto_router_error", ...(err.code ? { code: err.code } : {}) } });
}

/** The error shape above, plus the live slot view a client needs to explain itself. */
export function jsonSlotsError(res, err) {
  json(res, err.status || 502, {
    error: { message: err.message, type: "auto_router_error", code: err.code ?? "error" },
    slots: err.view ?? null,
  });
}

export async function parseJsonBody(req) {
  const raw = (await readBody(req)).toString("utf8");
  if (!raw.trim()) return {};
  try {
    return JSON.parse(raw);
  } catch {
    throw new HttpError(400, "request body is not JSON");
  }
}

/** Rewrite the `model` field of one SSE line (non-data lines pass through). */
function rewriteSseLine(line, alias) {
  if (!line.startsWith("data:")) return line;
  const payload = line.slice(5).trimStart();
  if (payload === "[DONE]") return line;
  try {
    const obj = JSON.parse(payload);
    if (obj && typeof obj === "object") {
      obj.model = alias;
      return "data: " + JSON.stringify(obj);
    }
  } catch {
    // not JSON (should not happen); pass the line through untouched
  }
  return line;
}

/** Pipe an upstream body into `res`, rewriting `model` in SSE data lines when `alias` is set. */
function pipeUpstream(res, upstream, alias) {
  if (alias) {
    const t = new Transform({
      transform(chunk, _enc, cb) {
        try {
          this.buf += chunk.toString("utf8");
          let idx;
          while ((idx = this.buf.indexOf("\n")) >= 0) {
            const line = this.buf.slice(0, idx);
            this.buf = this.buf.slice(idx + 1);
            this.push(rewriteSseLine(line, alias) + "\n");
          }
        } catch (err) {
          cb(err);
          return;
        }
        cb();
      },
      flush(cb) {
        try {
          if (this.buf.length > 0) {
            this.push(rewriteSseLine(this.buf, alias));
            this.buf = "";
          }
        } catch (err) {
          cb(err);
          return;
        }
        cb();
      },
    });
    t.buf = "";
    Readable.fromWeb(upstream.body).pipe(t).pipe(res);
    res.on("close", () => upstream.body?.cancel().catch(() => {}));
    return;
  }
  Readable.fromWeb(upstream.body).pipe(res);
}

/**
 * @param {null | {alias: string, target: string}} rewrite
 *   alias  -- value written into the response's `model` field ("auto")
 *   target -- the model that actually answered (response header, logs)
 */
export async function forward(req, res, path, body, rewrite) {
  const upstream = await fetch(`${UPSTREAM}${path}`, {
    method: req.method,
    headers: {
      "content-type": req.headers["content-type"] || "application/json",
      accept: req.headers["accept"] || "application/json",
      ...(req.headers["authorization"] ? { authorization: req.headers["authorization"] } : {}),
    },
    body: body === undefined ? undefined : body,
    signal: AbortSignal.timeout(REQUEST_TIMEOUT_MS),
  });
  res.writeHead(upstream.status, {
    "content-type": upstream.headers.get("content-type") || "application/octet-stream",
    ...(rewrite ? { "x-autorouter-target": rewrite.target } : {}),
  });
  // alias: null means "header only, leave the body alone" (concrete passthrough)
  if (rewrite?.alias && /text\/event-stream/i.test(upstream.headers.get("content-type") || "")) {
    pipeUpstream(res, upstream, rewrite.alias);
    return;
  }
  if (rewrite?.alias && upstream.status === 200) {
    // non-stream JSON: rewrite the model field once
    const text = await upstream.text();
    try {
      const obj = JSON.parse(text);
      if (obj && typeof obj === "object" && !Array.isArray(obj)) obj.model = rewrite.alias;
      res.end(JSON.stringify(obj));
      return;
    } catch {
      res.end(text);
      return;
    }
  }
  if (upstream.body) {
    Readable.fromWeb(upstream.body).pipe(res);
  } else {
    res.end();
  }
}