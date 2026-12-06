// Detection probe: App Center apps (admin) + host packages + .desktop scan.
import { readFileSync, readdirSync, existsSync } from "node:fs";

const BASE = "https://desktop.lufria.tech";
const values = {};
for (const line of readFileSync("/home/lufria/.config/rast-test/creds", "utf8").split("\n")) {
  const t = line.trim();
  if (!t || t.startsWith("#")) continue;
  const i = t.indexOf("=");
  if (i > 0) values[t.slice(0, i).trim()] = t.slice(i + 1).trim();
}
const login = async (user, pass) => {
  const r = await fetch(`${BASE}/api/auth/login`, { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ username: user, password: pass }) });
  return { status: r.status, json: await r.json().catch(() => null), cookies: r.headers.getSetCookie?.() ?? [] };
};
const admin = await login("t-admin", values["t-admin"]);
const cookieStr = admin.cookies.map((r) => r.split(";")[0]).join("; ");
const csrf = admin.json.csrfToken;
const get = async (p) => {
  const r = await fetch(`${BASE}${p}`, { headers: { Cookie: cookieStr, "X-CSRF-Token": csrf } });
  const text = await r.text();
  let json = null; try { json = JSON.parse(text); } catch {}
  return { status: r.status, json, text: text.slice(0, 500) };
};
const apps = await get("/api/linux-apps");
console.log("linux-apps:", apps.status, JSON.stringify((apps.json?.apps ?? []).map((a) => ({ id: a.id, name: a.name, status: a.status, backend: a.backend, visibility: a.visibility, desktopId: a.desktopId, package: a.package, command: a.command })), null, 1));
for (const path of ["/api/packages", "/api/packages/apps", "/api/system/info", "/api/users"]) {
  const r = await get(path);
  console.log(path, r.status, (r.text || "").replace(/\n/g, " ").slice(0, 400));
}
// .desktop scan
for (const dir of ["/usr/share/applications", "/usr/local/share/applications", "/var/lib/flatpak/exports/share/applications", "/home/lufria/.local/share/applications"]) {
  if (!existsSync(dir)) { console.log(dir, "missing"); continue; }
  const files = readdirSync(dir).filter((f) => f.endsWith(".desktop"));
  console.log(`${dir}: ${files.length} desktop files`, files.slice(0, 25).join(", "));
}
// command availability
const { execFileSync } = await import("node:child_process");
for (const cmd of ["google-chrome-stable", "google-chrome", "xterm", "firefox", "libreoffice", "gedit", "gnome-terminal", "xclock", "vlc", "mpv", "gimp", "code"]) {
  try { console.log("installed:", cmd, execFileSync("sh", ["-c", `command -v ${cmd}`], { encoding: "utf8" }).trim()); }
  catch { console.log("not installed:", cmd); }
}
