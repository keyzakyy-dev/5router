#!/usr/bin/env node
// Tiny HTTPS-CONNECT MITM for the Phase 0.5 provider stub spike.
// Acks CONNECT, terminates TLS with the local leaf cert, records the decrypted
// request, and answers with A FIXED body per host. Nothing leaves the machine.
//
//   node mitm.mjs <port> <ca-dir>
//
// Never used against real credentials: the DB fixture holds "stub-key" only.
import http from "node:http";
import https from "node:https";
import net from "node:net";
import fs from "node:fs";
import path from "node:path";

const PORT = Number(process.argv[2] || 20998);
const DIR = process.argv[3] || path.dirname(new URL(import.meta.url).pathname);
const tls = {
  key: fs.readFileSync(path.join(DIR, "leaf-full.pem")),
  cert: fs.readFileSync(path.join(DIR, "leaf.pem")),
};

const seen = [];

function upstreamResponse(host, urlPath) {
  if (host.includes("anthropic")) {
    return {
      status: 200,
      type: "application/json",
      body: JSON.stringify({
        id: "msg_stub", type: "message", role: "assistant", model: "stub-anthropic",
        content: [{ type: "text", text: "pong-anthropic" }],
        stop_reason: "end_turn", stop_sequence: null, usage: { input_tokens: 3, output_tokens: 2 },
      }),
    };
  }
  return {
    status: 200,
    type: "application/json",
    body: JSON.stringify({
      id: "chatcmpl-stub", object: "chat.completion", created: 1764076200, model: "stub-openai",
      choices: [{ index: 0, message: { role: "assistant", content: "pong-openai" }, finish_reason: "stop" }],
      usage: { prompt_tokens: 3, completion_tokens: 2, total_tokens: 5 },
    }),
  };
}

const proxy = http.createServer((req, res) => {
  // Plain-HTTP proxy request (not used by the spike) — record and close.
  seen.push({ scheme: "http", method: req.method, url: req.url });
  res.writeHead(405).end();
});

proxy.on("connect", (req, socket) => {
  socket.write("HTTP/1.1 200 Connection Established\r\n\r\n");
  const server = https.createServer(tls, (decReq, decRes) => {
    const host = (req.url || "").split(":")[0];
    const chunks = [];
    decReq.on("data", (c) => chunks.push(c));
    decReq.on("end", () => {
      const body = Buffer.concat(chunks).toString("utf8");
      seen.push({ scheme: "https", host, method: decReq.method, path: decReq.url, headers: decReq.headers, body });
      fs.writeFileSync(path.join(DIR, "seen.json"), JSON.stringify(seen, null, 1));
      if (decReq.url === "/__seen") {
        decRes.writeHead(200, { "content-type": "application/json" }).end(JSON.stringify(seen));
        return;
      }
      const up = upstreamResponse(host, decReq.url);
      decRes.writeHead(up.status, { "content-type": up.type, "content-length": Buffer.byteLength(up.body) });
      decRes.end(up.body);
    });
  });
  server.on("error", () => socket.destroy());
  socket.on("error", () => server.close());
  server.emit("connection", socket);
});

proxy.listen(PORT, "127.0.0.1", () => console.log(`mitm http://127.0.0.1:${PORT}`));
process.on("SIGTERM", () => proxy.close(() => process.exit(0)));
