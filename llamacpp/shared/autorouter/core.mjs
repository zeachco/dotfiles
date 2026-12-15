// Small shared primitives: the error type, sleep, and the one log line format.

export class HttpError extends Error {
  constructor(status, message) {
    super(message);
    this.status = status;
  }
}

export const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

export function log(method, path, extra) {
  console.error(`auto-router ${method} ${path} ${extra}`.trimEnd());
}