// End-to-end pairing test: plays Playdown (bridge socket) against the real
// companion binary. Run: cargo build && node tests/e2e-pair.mjs
// Needs Node 22+ (global WebSocket, fetch).
import net from "node:net";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import crypto from "node:crypto";
import { spawn } from "node:child_process";
import { fileURLToPath } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const tmp = fs.mkdtempSync(path.join(os.tmpdir(), "pdr-e2e-"));
const sock = path.join(tmp, "bridge.sock");
const devicesFile = path.join(tmp, "app-devices.json");
const PORT = 7500 + Math.floor(Math.random() * 400);
const base = `http://127.0.0.1:${PORT}`;

let failed = 0;
const ok = (c, m) => { console.log((c ? "  ok   " : "  FAIL ") + m); if (!c) failed++; };
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// ---- play Playdown: a unix socket the companion connects to ----
const inbox = []; // ops the companion sent us
let conn = null;
const waiters = [];
const server = net.createServer((c) => {
  conn = c;
  let buf = "";
  c.on("data", (d) => {
    buf += d;
    let i;
    while ((i = buf.indexOf("\n")) >= 0) {
      const line = buf.slice(0, i); buf = buf.slice(i + 1);
      try { const m = JSON.parse(line); inbox.push(m); waiters.splice(0).forEach((w) => w()); } catch {}
    }
  });
});
server.listen(sock);
const toCompanion = (ev) => conn.write(JSON.stringify(ev) + "\n");
async function next(op, ms = 4000) {
  const t0 = Date.now();
  for (;;) {
    const i = inbox.findIndex((m) => m.op === op);
    if (i >= 0) return inbox.splice(i, 1)[0];
    if (Date.now() - t0 > ms) throw new Error("timeout waiting for op " + op);
    await new Promise((r) => { waiters.push(r); setTimeout(r, 100); });
  }
}

// The newest `devices` list after things settle (several may be queued).
async function latestDevices() {
  await sleep(400);
  const all = inbox.filter((m) => m.op === "devices");
  for (const m of all) inbox.splice(inbox.indexOf(m), 1);
  return all.at(-1);
}

const child = spawn(path.join(root, "target/debug/playdown-remote"), ["--port", String(PORT), "--socket", sock, "--app-devices", devicesFile, "--json"], { stdio: ["ignore", "pipe", "inherit"] });
let runToken = "";
let outBuf = "";
child.stdout.on("data", (d) => {
  outBuf += d;
  let i;
  while ((i = outBuf.indexOf("\n")) >= 0) {
    const l = outBuf.slice(0, i); outBuf = outBuf.slice(i + 1);
    try { const j = JSON.parse(l); const u = j.urls?.[0]?.url; if (u) runToken = u.split("#t=")[1]; } catch {}
  }
});
const cleanup = () => { try { child.kill(); } catch {} server.close(); fs.rmSync(tmp, { recursive: true, force: true }); };

function ws(query) {
  return new Promise((resolve) => {
    const w = new WebSocket(`ws://127.0.0.1:${PORT}/ws?${query}`);
    const msgs = [];
    w.onmessage = (m) => msgs.push(JSON.parse(m.data));
    w.onopen = () => resolve({ w, msgs, closed: () => w.readyState === 3 });
    w.onerror = () => resolve(null);
  });
}

async function pair(code, nonce, name = "Pixel Tablet") {
  const r = await fetch(`${base}/pair`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ code, deviceName: name, platform: "android", nonce }) });
  return { status: r.status, body: await r.json() };
}

try {
  await next("hello").catch(() => {}); // hello is an op from the companion
  await sleep(300);
  const first = await next("devices");
  ok(Array.isArray(first.devices) && first.devices.length === 0, "companion announces an empty device list on connect");

  let info = await (await fetch(`${base}/info`)).json();
  ok(info.pairing === false && info.proto >= 2 && info.name, "/info: no pairing window yet, has proto + name");

  // ---- open a window ----
  toCompanion({ ev: "pair_open" });
  const pc = await next("pair_code");
  ok(/^[A-Z2-9]{4}-[A-Z2-9]{4}$/.test(pc.code) && pc.ttl === 300, "pair_code: formatted, 5 minutes");
  ok(pc.payload.startsWith("playdown://pair?c=" + pc.code) && pc.qr_svg?.includes("<svg"), "pair_code: deep link + QR svg");
  info = await (await fetch(`${base}/info`)).json();
  ok(info.pairing === true, "/info: pairing is open");

  // ---- wrong code, then the right one ----
  let r = await pair("AAAA-AAAA", "n0");
  ok(r.status === 403 && r.body.error === "invalid_or_expired", "wrong code refused");
  const nonce = crypto.randomUUID();
  const pending = pair(pc.code, nonce);
  const req = await next("pair_request");
  const expectConfirm = (parseInt(crypto.createHash("sha256").update(`${pc.code.replace("-", "")}:${nonce}`).digest().subarray(0, 4).toString("hex"), 16) % 1000000).toString().padStart(6, "0");
  ok(req.confirm === expectConfirm, "pair_request carries the 6-digit confirmation both ends derive (" + req.confirm + ")");
  ok(req.deviceName === "Pixel Tablet" && req.via === "lan" && req.encrypted === false, "pair_request names the device and says the link is not encrypted");
  ok((await pair(pc.code, "again")).status === 403, "the code is burned while the first device waits");
  toCompanion({ ev: "pair_decision", pid: req.pid, approve: true, access: "view" });
  r = await pending;
  ok(r.status === 200 && r.body.token?.length === 64 && r.body.access === "view", "approved: device token (256 bit) + view access");
  const end = await next("pair_end");
  ok(end.reason === "approved", "pair_end: approved");
  const list = await next("devices");
  ok(list.devices.length === 1 && list.devices[0].name === "Pixel Tablet" && !JSON.stringify(list).includes(r.body.token), "devices list names it and never carries the token");
  const stored = fs.readFileSync(devicesFile, "utf8");
  ok(!stored.includes(r.body.token), "the token is not in app-devices.json (hash only)");
  ok((fs.statSync(devicesFile).mode & 0o777) === 0o600, "app-devices.json is 0600");
  ok((await pair(pc.code, "late")).status === 403, "the used code never works again");
  const token = r.body.token, id = r.body.deviceId;

  // ---- the device connects with its token ----
  ok((await ws("dt=" + "0".repeat(64))) === null, "a wrong device token is refused");
  ok((await fetch(`${base}/auth?dt=${"0".repeat(64)}`)).status === 401, "/auth says 401 for it");
  ok((await fetch(`${base}/auth?dt=${token}`)).status === 204, "/auth says 204 for the real one");
  const d = await ws("dt=" + token);
  ok(!!d, "device connects with dt");
  await sleep(300);
  ok(d.msgs.find((m) => m.ev === "hello")?.view_only === true, "hello tells a view-only device it is view-only");
  const online = await next("devices");
  ok(online.devices[0].online === true, "Playdown is told the device is online");

  // view-only: a write rpc is refused by the companion, a read is forwarded with ro
  d.w.send(JSON.stringify({ op: "rpc", rid: 1, cmd: "write_file", args: { path: "/tmp/x", contents: "x" } }));
  await sleep(300);
  ok(d.msgs.find((m) => m.ev === "rpc_result" && m.rid === 1)?.error === "this device is view-only", "view-only device cannot write");
  d.w.send(JSON.stringify({ op: "rpc", rid: 2, cmd: "read_file", args: { path: "/tmp/x" } }));
  await sleep(300);
  const fwd = inbox.find((m) => m.op === "rpc" && m.rid === 2);
  ok(fwd && fwd.ro === true && typeof fwd.cid === "number", "a read is forwarded with ro:true and the companion's cid");
  d.w.send(JSON.stringify({ op: "input", id: "t1", data: "eA==" }));
  await sleep(200);
  ok(!inbox.find((m) => m.op === "input"), "terminal input from a view-only device is dropped");

  // the browser token still works and is full
  const b = await ws("token=" + runToken);
  ok(!!b, "the per-run browser token still connects");
  await sleep(200);
  ok(b.msgs.find((m) => m.ev === "hello")?.view_only === false, "browser session is not view-only");

  // workspaces are replayed to a device that connects later; terminal output
  // only goes to devices that attached that terminal
  toCompanion({ ev: "workspaces", workspaces: [{ ws: "main", root: "/p/a", name: "a", open: true, sessions: 2, blocked: 0 }] });
  await sleep(200);
  const late = await ws("token=" + runToken);
  await sleep(300);
  ok(late.msgs.some((m) => m.ev === "workspaces" && m.workspaces[0].name === "a"), "a device that connects later gets the workspaces replayed");
  late.w.close();
  b.w.send(JSON.stringify({ op: "attach", id: "t1" }));
  await sleep(200);
  toCompanion({ ev: "output", id: "t1", data: "YQ==" });
  toCompanion({ ev: "output", id: "t2", data: "Yg==" });
  await sleep(300);
  ok(b.msgs.some((m) => m.ev === "output" && m.id === "t1"), "an attached terminal's output arrives");
  ok(!b.msgs.some((m) => m.ev === "output" && m.id === "t2"), "output of a terminal the device did not attach does not");
  ok(!d.msgs.some((m) => m.ev === "output"), "a device that attached nothing receives no terminal output");

  // folder watching: allowed for a view-only device too (it only reads); the
  // change notice goes to the device that asked, and Playdown is told when it leaves
  d.w.send(JSON.stringify({ op: "rpc", rid: 7, cmd: "fs_watch", args: { path: "/tmp" } }));
  await sleep(300);
  const wreq = inbox.find((m) => m.op === "rpc" && m.cmd === "fs_watch");
  ok(wreq && wreq.ro === true && typeof wreq.cid === "number", "fs_watch is forwarded with the device's cid");
  toCompanion({ ev: "fs_change", cid: wreq.cid, paths: ["/tmp/a.txt"] });
  await sleep(300);
  ok(d.msgs.some((m) => m.ev === "fs_change" && m.paths[0] === "/tmp/a.txt"), "the device that asked gets fs_change");
  ok(!b.msgs.some((m) => m.ev === "fs_change"), "another device does not");
  d.w.close();
  await sleep(300);
  ok(inbox.some((m) => m.op === "client_gone" && m.cid === wreq.cid), "Playdown is told when the device leaves (client_gone)");

  // control lines never leak to phones
  toCompanion({ ev: "devices_get" });
  await sleep(300);
  ok(!d.msgs.concat(b.msgs).some((m) => m.ev === "devices_get"), "control events are not forwarded to phones");

  // ---- rename, revoke ----
  toCompanion({ ev: "device_rename", id, name: "Work Tablet" });
  const renamed = await latestDevices();
  ok(renamed.devices[0].name === "Work Tablet", "rename shows up");
  toCompanion({ ev: "device_revoke", id });
  await sleep(600);
  ok(d.closed(), "revoking closes the device's open connection at once");
  ok(b.closed() === false, "…and leaves the browser alone");
  ok((await ws("dt=" + token)) === null, "the revoked token cannot connect");
  ok((await fetch(`${base}/auth?dt=${token}`)).status === 401, "/auth says 401 after revoke (the app shows 'Removed')");
  const after = await latestDevices();
  ok(after.devices.length === 0, "list is empty again");
  b.w.close();

  // ---- denied, cancelled, expired-by-cancel, device leaves ----
  inbox.length = 0;
  toCompanion({ ev: "pair_open" });
  let pc2 = await next("pair_code");
  const p2 = pair(pc2.code, "n2");
  const rq2 = await next("pair_request");
  toCompanion({ ev: "pair_decision", pid: rq2.pid, approve: false, access: "full" });
  r = await p2;
  ok(r.status === 403 && r.body.error === "declined", "deny → 'declined'");
  ok((await next("pair_end")).reason === "denied", "pair_end: denied");
  ok((await fetch(`${base}/info`).then((x) => x.json())).pairing === false, "window closed after a decision");

  toCompanion({ ev: "pair_open" });
  pc2 = await next("pair_code");
  toCompanion({ ev: "pair_cancel" });
  ok((await next("pair_end")).reason === "cancelled", "cancel closes the window");
  ok((await pair(pc2.code, "n3")).status === 403, "a cancelled code is dead");

  toCompanion({ ev: "pair_open" });
  pc2 = await next("pair_code");
  for (let i = 0; i < 5; i++) await pair("BBBB-BBBB", "x" + i);
  ok((await pair(pc2.code, "n4")).status === 403, "five wrong codes close the window, even for the right code");

  toCompanion({ ev: "pair_open" });
  pc2 = await next("pair_code");
  const ac = new AbortController();
  const gone = fetch(`${base}/pair`, { method: "POST", signal: ac.signal, headers: { "content-type": "application/json" }, body: JSON.stringify({ code: pc2.code, deviceName: "Flaky", platform: "android", nonce: "n5" }) }).catch(() => {});
  await next("pair_request");
  ac.abort(); await gone;
  const left = await next("pair_end");
  ok(left.reason === "device_left", "a device that gives up while waiting closes the window (" + left.reason + ")");
  ok(fs.readFileSync(devicesFile, "utf8").includes('"devices": []'), "nothing was paired by any of those");
} catch (e) {
  console.error("  ERROR", e.message); failed++;
} finally {
  cleanup();
  console.log(failed ? `\n${failed} FAILED` : "\nall passed");
  process.exit(failed ? 1 : 0);
}
