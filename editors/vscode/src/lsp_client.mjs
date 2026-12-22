import { spawn } from "node:child_process";
import { EventEmitter } from "node:events";

/**
 * Zero-dependency Content-Length framed JSON-RPC 2.0 client for `roc-forge lsp --stdio`.
 * Runs inside the Workspace Extension Host (including Coder Remote Linux workspaces).
 */
export class RocForgeLspClient extends EventEmitter {
  constructor(binaryPath, args = ["lsp", "--stdio"], cwd = process.cwd()) {
    super();
    this.binaryPath = binaryPath;
    this.args = args;
    this.cwd = cwd;
    this.proc = null;
    this.nextId = 1;
    this.pending = new Map();
    this.buffer = Buffer.alloc(0);
  }

  start() {
    this.proc = spawn(this.binaryPath, this.args, {
      cwd: this.cwd,
      stdio: ["pipe", "pipe", "pipe"],
      env: process.env,
    });
    this.proc.stdout.on("data", (chunk) => this.#onData(chunk));
    this.proc.stderr.on("data", (chunk) => this.emit("stderr", chunk.toString("utf8")));
    this.proc.on("exit", (code, signal) => {
      for (const [, p] of this.pending) {
        p.reject(new Error(`roc-forge lsp exited (code=${code}, signal=${signal})`));
      }
      this.pending.clear();
      this.emit("exit", { code, signal });
    });
  }

  request(method, params = {}) {
    if (!this.proc) return Promise.reject(new Error("LSP client not started"));
    const id = this.nextId++;
    const payload = JSON.stringify({ jsonrpc: "2.0", id, method, params });
    const frame = `Content-Length: ${Buffer.byteLength(payload, "utf8")}\r\n\r\n${payload}`;
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      this.proc.stdin.write(frame, "utf8");
    });
  }

  notify(method, params = {}) {
    if (!this.proc) return;
    const payload = JSON.stringify({ jsonrpc: "2.0", method, params });
    const frame = `Content-Length: ${Buffer.byteLength(payload, "utf8")}\r\n\r\n${payload}`;
    this.proc.stdin.write(frame, "utf8");
  }

  async stop() {
    if (!this.proc) return;
    try {
      await this.request("shutdown", {});
      this.notify("exit", {});
    } catch {
      /* ignore */
    }
    this.proc.kill();
    this.proc = null;
  }

  #onData(chunk) {
    this.buffer = Buffer.concat([this.buffer, chunk]);
    while (true) {
      const headerEnd = this.buffer.indexOf("\r\n\r\n");
      if (headerEnd === -1) return;
      const headerText = this.buffer.subarray(0, headerEnd).toString("ascii");
      const match = /Content-Length:\s*(\d+)/i.exec(headerText);
      if (!match) {
        this.buffer = this.buffer.subarray(headerEnd + 4);
        continue;
      }
      const len = Number(match[1]);
      const bodyStart = headerEnd + 4;
      if (this.buffer.length < bodyStart + len) return;
      const body = this.buffer.subarray(bodyStart, bodyStart + len).toString("utf8");
      this.buffer = this.buffer.subarray(bodyStart + len);
      try {
        const msg = JSON.parse(body);
        if (msg.id !== undefined && this.pending.has(msg.id)) {
          const { resolve, reject } = this.pending.get(msg.id);
          this.pending.delete(msg.id);
          if (msg.error) reject(new Error(msg.error.message || "LSP error"));
          else resolve(msg.result);
        } else if (msg.method) {
          this.emit("notification", msg);
        }
      } catch (err) {
        this.emit("error", err);
      }
    }
  }
}
