#!/usr/bin/env node
/**
 * Auroweave 受控 WebSocket 长连接诊断参考服务端（零第三方依赖）
 *
 * 建议部署在反向代理（Nginx / Caddy）之后提供同源 HTTPS + WSS：
 * - GET /health    -> 204 No Content（同源 HTTPS 健康基线）
 * - WS  /ws/echo   -> 原样回显文本/二进制消息，协议级应答 Ping（限单消息 <= 128 KiB）
 * - WS  /ws/silent -> 静默路径：服务端绝不主动发送 Ping 或业务帧，仅在收到客户端消息时原样回显
 *
 * 用法：
 *   PORT=18080 MAX_CONNS=32 node docs/experiments/ws_diag_server.mjs
 */
import http from "node:http";
import crypto from "node:crypto";

const PORT = Number(process.env.PORT || 18080);
const HOST = process.env.HOST || "127.0.0.1";
const MAX_CONNS = Number(process.env.MAX_CONNS || 32);
const MAX_PAYLOAD_BYTES = 128 * 1024;
const MAX_SESSION_MS = 6 * 60 * 1000;
const WS_GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

let activeConns = 0;

function encodeFrame(opcode, payload) {
  const len = payload.length;
  let header;
  if (len < 126) {
    header = Buffer.from([0x80 | opcode, len]);
  } else if (len < 65536) {
    header = Buffer.alloc(4);
    header[0] = 0x80 | opcode;
    header[1] = 126;
    header.writeUInt16BE(len, 2);
  } else {
    header = Buffer.alloc(10);
    header[0] = 0x80 | opcode;
    header[1] = 127;
    header.writeBigUInt64BE(BigInt(len), 2);
  }
  return Buffer.concat([header, payload]);
}

function sendClose(socket, code) {
  const buf = Buffer.alloc(2);
  buf.writeUInt16BE(code, 0);
  try {
    socket.write(encodeFrame(0x8, buf));
  } catch {}
  socket.end();
}

const server = http.createServer((req, res) => {
  const pathname = (req.url || "/").split("?")[0];
  if (pathname === "/health") {
    res.writeHead(204, { Connection: "close" });
    res.end();
    return;
  }
  res.writeHead(404, { "Content-Type": "text/plain; charset=utf-8" });
  res.end("Not Found");
});

server.on("upgrade", (req, socket) => {
  const pathname = (req.url || "/").split("?")[0];
  if (!["/ws/echo", "/ws/silent"].includes(pathname)) {
    socket.write("HTTP/1.1 404 Not Found\r\nConnection: close\r\n\r\n");
    socket.destroy();
    return;
  }
  if (activeConns >= MAX_CONNS) {
    socket.write("HTTP/1.1 429 Too Many Requests\r\nConnection: close\r\n\r\n");
    socket.destroy();
    return;
  }
  const key = req.headers["sec-websocket-key"];
  if (!key || typeof key !== "string") {
    socket.write("HTTP/1.1 400 Bad Request\r\nConnection: close\r\n\r\n");
    socket.destroy();
    return;
  }

  const accept = crypto
    .createHash("sha1")
    .update(key + WS_GUID)
    .digest("base64");

  socket.write(
    "HTTP/1.1 101 Switching Protocols\r\n" +
      "Upgrade: websocket\r\n" +
      "Connection: Upgrade\r\n" +
      `Sec-WebSocket-Accept: ${accept}\r\n\r\n`
  );

  activeConns += 1;
  let buffer = Buffer.alloc(0);
  const maxTimer = setTimeout(() => sendClose(socket, 1000), MAX_SESSION_MS);

  const cleanup = () => {
    clearTimeout(maxTimer);
    activeConns = Math.max(0, activeConns - 1);
  };
  socket.once("close", cleanup);
  socket.once("error", () => socket.destroy());

  socket.on("data", (chunk) => {
    buffer = Buffer.concat([buffer, chunk]);
    while (buffer.length >= 2) {
      const b0 = buffer[0];
      const b1 = buffer[1];
      const opcode = b0 & 0x0f;
      const masked = (b1 & 0x80) !== 0;
      let payloadLen = b1 & 0x7f;
      let offset = 2;

      if (payloadLen === 126) {
        if (buffer.length < 4) return;
        payloadLen = buffer.readUInt16BE(2);
        offset = 4;
      } else if (payloadLen === 127) {
        if (buffer.length < 10) return;
        payloadLen = Number(buffer.readBigUInt64BE(2));
        offset = 10;
      }
      if (payloadLen > MAX_PAYLOAD_BYTES) {
        sendClose(socket, 1009);
        return;
      }
      const maskLen = masked ? 4 : 0;
      if (buffer.length < offset + maskLen + payloadLen) return;

      const mask = masked ? buffer.subarray(offset, offset + 4) : null;
      offset += maskLen;
      const payload = Buffer.from(buffer.subarray(offset, offset + payloadLen));
      buffer = buffer.subarray(offset + payloadLen);

      if (mask) {
        for (let i = 0; i < payload.length; i += 1) {
          payload[i] ^= mask[i & 3];
        }
      }

      if (opcode === 0x8) {
        sendClose(socket, 1000);
        return;
      } else if (opcode === 0x9) {
        socket.write(encodeFrame(0xa, payload));
      } else if (opcode === 0x1 || opcode === 0x2) {
        socket.write(encodeFrame(opcode, payload));
      }
    }
  });
});

server.listen(PORT, HOST, () => {
  console.log(`[ws-diag-server] listening on ${HOST}:${PORT} (/health, /ws/echo, /ws/silent)`);
});
