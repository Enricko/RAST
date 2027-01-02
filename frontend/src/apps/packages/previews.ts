// The pictures App Center shows of each app, tool and server component: real
// windows with sample content. The files are in previews/, made as
// docs/APP-CENTER-PICTURES.md says; tests/app-center-previews.test.ts checks
// that each one is there.

export interface Preview {
  /** previews/<file>.webp, and previews/<file>-s.webp for cards and rows of pictures. */
  file: string;
  /** What it shows: the line under it, and its text for screen readers. */
  text: string;
}

const SECURITY: Preview = { file: "controlpanel-security", text: "Control Panel → Security: what needs a look, and what is safe" };
const PROCESSOR: Preview = { file: "monitor-cpu", text: "Resource Monitor: the processor's load and details" };

/** By package id, by app id for what comes with RAST, and as `component:<id>` for parts of the server. */
export const PREVIEWS: Record<string, Preview[]> = {
  // Apps
  "ai-agent": [{ file: "ai-agent", text: "A chat: a backup script, written and explained" }],
  "android-emulator": [
    { file: "android-emulator", text: "An app of your own on the phone" },
    { file: "android-emulator-device", text: "The phone's model, memory and processor cores" },
  ],
  "code-server": [{ file: "code-server", text: "A Node.js project in the editor" }],
  mysql: [{ file: "mysql", text: "Your server, and how your programs connect to it" }],
  pdfcraft: [{ file: "pdfcraft", text: "An offer, with the tools to edit, sign and convert it" }],
  phpmyadmin: [{ file: "phpmyadmin", text: "The orders of a shop, ready to sort and edit" }],
  "rast-code": [{ file: "rast-code", text: "A project, its files and a terminal in one window" }],
  "rast-db": [{ file: "rast-db", text: "The orders of a shop, with filters and its structure" }],
  "rast-deploy": [{ file: "rast-deploy", text: "A website online, with its address and deployments" }],
  "rast-pro": [{ file: "rast-pro", text: "What RAST Pro brings, each app with its own page" }],
  "rast-remote": [
    { file: "rast-remote", text: "A colleague works on your desktop: you see their pointer live" },
    { file: "rast-remote-invite", text: "An invitation: a link and a password to send" },
  ],
  "web-browser": [{ file: "web-browser", text: "A website in a RAST window" }],
  wordcraft: [{ file: "wordcraft", text: "A plan with headings, lists and a table" }],

  // Developer tools: a file in Notepad, and the tool at work in Terminal
  bun: [{ file: "bun", text: "Tests in TypeScript, run with bun test" }],
  clang: [{ file: "clang", text: "C++23 code, compiled and run" }],
  cmake: [{ file: "cmake", text: "A project configured, built and tested" }],
  composer: [{ file: "composer", text: "A project's composer.json, checked, and its packages" }],
  deno: [{ file: "deno", text: "TypeScript, checked and run directly" }],
  dotnet: [{ file: "dotnet", text: "A C# file, run with dotnet run" }],
  flutter: [{ file: "flutter", text: "A Dart program and what it prints" }],
  go: [{ file: "go", text: "Goroutines at work, and go vet" }],
  gradle: [{ file: "gradle", text: "A build in Kotlin, with a task of its own" }],
  java: [{ file: "java", text: "A single Java file, run directly" }],
  kotlin: [{ file: "kotlin", text: "Kotlin compiled to a jar, and run" }],
  maven: [{ file: "maven", text: "A pom.xml, packaged into a jar" }],
  nodejs: [{ file: "nodejs", text: "A small web server and its answers" }],
  php: [{ file: "php", text: "An enum in PHP, and what the program prints" }],
  postgresql: [{ file: "postgresql", text: "A table and a report, made with psql" }],
  python: [{ file: "python", text: "Orders counted by city" }],
  rust: [{ file: "rust", text: "Words counted, compiled with rustc" }],
  zig: [{ file: "zig", text: "A function with its test, run with zig test" }],

  // What comes with RAST
  applications: [
    { file: "applications", text: "Your containers, their load and their ports" },
    { file: "applications-catalog", text: "Ready-made apps, such as Nextcloud and WordPress" },
  ],
  backup: [{ file: "backup", text: "Automatic backups, and every copy so far" }],
  controlpanel: [{ file: "controlpanel", text: "Every setting, by group" }, SECURITY, { file: "controlpanel-users", text: "Accounts, their roles and their space" }],
  files: [
    { file: "files", text: "Photos, with a preview and their details" },
    { file: "files-menu", text: "What you can do with a file" },
  ],
  launcher: [{ file: "launcher", text: "All your apps in one place" }],
  logs: [{ file: "logs", text: "Who did what, and when" }],
  mail: [
    { file: "mail", text: "Several mailboxes in one inbox" },
    { file: "mail-message", text: "A message, ready to answer" },
  ],
  monitor: [
    { file: "monitor", text: "The whole server at a glance" },
    PROCESSOR,
    { file: "monitor-programs", text: "What each program uses right now" },
  ],
  notepad: [{ file: "notepad", text: "A file open in a tab" }],
  packages: [
    { file: "packages", text: "Apps, developer tools and server components" },
    { file: "packages-page", text: "The page of an app, with its pictures" },
  ],
  terminal: [{ file: "terminal", text: "Commands on the server itself" }],

  // Parts of the server: where RAST shows what they do
  "component:docker": [
    { file: "applications", text: "Docker runs the containers you see in RAST's Docker app" },
    { file: "applications-catalog", text: "Ready-made apps to run with it" },
  ],
  "component:libreoffice": [{ file: "ai-agent", text: "RAST AI reads Word, Excel and PowerPoint files with it" }],
  "component:fail2ban": [SECURITY],
  "component:ufw": [SECURITY],
  "component:unattended-upgrades": [SECURITY],
  "component:intel-microcode": [PROCESSOR],
  "component:amd64-microcode": [PROCESSOR],
};

/** A RAST app's pictures under its package's id as well, and the other way round. */
const SAME: Record<string, string> = { agent: "ai-agent" };

export function previewsOf(id: string | null | undefined): Preview[] {
  if (!id) return [];
  return PREVIEWS[id] ?? PREVIEWS[SAME[id] ?? ""] ?? [];
}
