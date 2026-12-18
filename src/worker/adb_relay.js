// adb's forwards, where VS Code is.
//
// The phone's adb server runs in the Android Emulator's container and listens
// on a socket file in the person's home folder (ADB_SERVER_SOCKET), which
// VS Code's `adb` talks to. `adb forward tcp:X …` (`flutter run`, a debugger)
// makes that server listen on 127.0.0.1:X in the emulator's container, while
// what connects to it runs here, in VS Code's. This listens on each such port
// here too and takes each connection to the phone through the same socket
// file, as adb's server does: `host:transport:<serial>`, then the forward's
// other end (`tcp:40177`, `jdwp:1234`).
//
// RAST starts it with code-server's own Node, before code-server.
"use strict";
const net = require("net");

const SOCKET = (process.env.ADB_SERVER_SOCKET || "").replace(/^localfilesystem:/, "");
/** How often adb's forwards are looked at, and when no adb server answers. */
const LOOK_MS = 500;
const IDLE_LOOK_MS = 2000;
/** A port that is in use here is tried again after this long. */
const RETRY_MS = 10000;
const ANSWER_MS = 5000;

if (!SOCKET.startsWith("/")) process.exit(0);
process.title = "rast-adb-relay";

/** An adb request: its length in four hex digits, then the request. */
function request(service) {
  const body = Buffer.from(service, "utf8");
  return Buffer.concat([Buffer.from(body.length.toString(16).padStart(4, "0")), body]);
}

/** A connection to adb's server. */
function open() {
  return new Promise((resolve, reject) => {
    const socket = net.connect(SOCKET);
    socket.once("connect", () => {
      socket.off("error", reject);
      socket.on("error", () => {});
      resolve(socket);
    });
    socket.once("error", reject);
  });
}

/** Reads exact counts of bytes from a socket; `rest` hands over what is left. */
function reader(socket) {
  let buffered = Buffer.alloc(0);
  let waiting = null;
  let ended = false;
  const pump = () => {
    if (!waiting) return;
    if (buffered.length >= waiting.count) {
      const out = buffered.subarray(0, waiting.count);
      buffered = buffered.subarray(waiting.count);
      const done = waiting.resolve;
      waiting = null;
      done(out);
    } else if (ended) {
      const done = waiting.resolve;
      waiting = null;
      done(null);
    }
  };
  const onData = (chunk) => {
    buffered = Buffer.concat([buffered, chunk]);
    pump();
  };
  const onEnd = () => {
    ended = true;
    pump();
  };
  socket.on("data", onData);
  socket.on("end", onEnd);
  socket.on("close", onEnd);
  return {
    read: (count) =>
      new Promise((resolve) => {
        waiting = { count, resolve };
        pump();
      }),
    rest: () => {
      socket.pause();
      socket.off("data", onData);
      socket.off("end", onEnd);
      socket.off("close", onEnd);
      return buffered;
    },
  };
}

/** adb's answer: OKAY, or FAIL and why. */
async function okay(read) {
  const word = await read.read(4);
  if (!word) throw new Error("adb closed the connection");
  if (word.toString() === "OKAY") return;
  const size = await read.read(4);
  const why = size && (await read.read(parseInt(size.toString(), 16) || 0));
  throw new Error(why ? why.toString() : `adb answered ${word}`);
}

/** adb's forwards to local TCP ports: port → { serial, remote }. */
async function forwards() {
  const socket = await open();
  socket.setTimeout(ANSWER_MS, () => socket.destroy());
  try {
    const read = reader(socket);
    socket.write(request("host:list-forward"));
    await okay(read);
    const size = await read.read(4);
    const list = size && (await read.read(parseInt(size.toString(), 16) || 0));
    if (!list) throw new Error("adb closed the connection");
    const found = new Map();
    for (const line of list.toString().split("\n")) {
      const [serial, local, remote] = line.trim().split(/\s+/);
      const port = /^tcp:(\d+)$/.exec(local || "");
      if (serial && remote && port) found.set(Number(port[1]), { serial, remote });
    }
    return found;
  } finally {
    socket.destroy();
  }
}

/** One connection to a forwarded port, taken to the phone. */
async function relay(client, target) {
  client.pause();
  client.on("error", () => {});
  let phone = null;
  try {
    phone = await open();
    const read = reader(phone);
    phone.write(request(`host:transport:${target.serial}`));
    await okay(read);
    phone.write(request(target.remote));
    await okay(read);
    const rest = read.rest();
    if (rest.length) client.write(rest);
  } catch {
    if (phone) phone.destroy();
    client.destroy();
    return;
  }
  const close = () => {
    client.destroy();
    phone.destroy();
  };
  client.on("close", close);
  phone.on("close", close);
  client.pipe(phone);
  phone.pipe(client);
}

/** Port → { server, target } for each port listened on here. */
const listening = new Map();
/** Port → when it was found in use here. */
const inUse = new Map();

function follow(wanted) {
  for (const [port, entry] of listening) {
    const now = wanted.get(port);
    if (now) entry.target = now;
    else {
      entry.server.close();
      listening.delete(port);
    }
  }
  for (const [port, target] of wanted) {
    if (listening.has(port)) continue;
    const since = inUse.get(port);
    if (since !== undefined && Date.now() - since < RETRY_MS) continue;
    const entry = { target, server: null };
    entry.server = net.createServer((client) => void relay(client, entry.target));
    entry.server.on("error", (error) => {
      if (listening.get(port) === entry) listening.delete(port);
      if (!inUse.has(port)) console.error(`RAST: adb forwards port ${port}, which is in use in VS Code (${error.code})`);
      inUse.set(port, Date.now());
    });
    entry.server.on("listening", () => inUse.delete(port));
    listening.set(port, entry);
    entry.server.listen({ host: "127.0.0.1", port, exclusive: true });
  }
  for (const port of inUse.keys()) if (!wanted.has(port)) inUse.delete(port);
}

async function look() {
  let wanted = new Map();
  let reached = false;
  try {
    wanted = await forwards();
    reached = true;
  } catch {
    // No phone running: nothing is forwarded.
  }
  try {
    follow(wanted);
  } catch (error) {
    console.error(`RAST: adb relay: ${error.message}`);
  }
  setTimeout(look, reached ? LOOK_MS : IDLE_LOOK_MS);
}

process.on("uncaughtException", (error) => console.error(`RAST: adb relay: ${error.message}`));
process.on("unhandledRejection", () => {});
void look();
