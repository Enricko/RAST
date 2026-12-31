// API DTO types shared by every RAST app. Keep in sync with docs/API.md.

export type Role = "admin" | "user";

export interface User {
  id: number;
  username: string;
  displayName: string;
  role: Role;
  active: boolean;
  quotaBytes: number;
  usedBytes: number;
  mustChangePassword: boolean;
  twoFactorEnabled?: boolean;
  createdAt: number;
  updatedAt: number;
  lastLoginAt: number | null;
  /** Groups the account belongs to (present once the groups backend lands). */
  groups?: GroupRef[];
  groupIds?: number[];
}

export interface Features {
  docker: boolean;
  apps: boolean;
  backup: boolean;
  monitor: boolean;
  activityLogs: boolean;
  fileStation: boolean;
}

export type TwoFactorPolicy = "off" | "admins" | "all";

export interface MeResponse {
  user: User;
  csrfToken: string;
  sessionExpiresAt: number;
  features: Features;
  serverTime: number;
  requireTwoFactor?: TwoFactorPolicy;
  mustSetupTwoFactor?: boolean;
  /** Present when the groups backend is enabled; absent on older servers. */
  permissions?: Permissions;
  /** A session of an app's window on the server (host API 3). */
  window?: boolean;
  /** The one app a window session opens (host API 8). */
  windowApp?: string;
  /** Somebody else works on this account's desktop here, by this name (docs/API.md, Visits). */
  visit?: { name: string; same?: boolean };
  /** Sign out after this many minutes without input; 0 = never (Control Panel → Security). */
  idleLogoutMinutes?: number;
}

// ---------------------------------------------------------------------------
// Users & Groups / access policy (docs/GROUPS.md)
// ---------------------------------------------------------------------------

export type FolderRule = "inherit" | "none" | "read" | "write";
export type AppRule = "inherit" | "none" | "allow";

export interface GroupRef {
  id: number;
  name: string;
}

export interface GroupMember {
  userId: number;
  username: string;
  displayName: string;
  /** Present on /api/groups/{id}/members and new /api/users payloads. */
  active?: boolean;
}

export interface GroupFolderRule {
  shareName: string;
  /** Stable share id when the server exposes one (rule writes keep the name). */
  shareId?: string;
  rule: FolderRule;
}

export interface GroupAppRule {
  appId: string;
  rule: AppRule;
}

/** One app as the access policy sees it (GET /api/access/apps). */
export interface AppPolicy {
  appId: string;
  label: string;
  description: string;
  /** From App Center; otherwise part of RAST. */
  appCenter: boolean;
  installed: boolean;
  /** Accounts with no rule may open it. */
  defaultAllowed: boolean;
  alwaysAllowed: boolean;
  adminOnly: boolean;
  /** Allow shows status only. */
  allowReadOnly: boolean;
}

export interface GroupSummary {
  id: number;
  name: string;
  description: string;
  memberCount: number;
  folderRuleCount: number;
  appRuleCount: number;
  createdAt: number;
  updatedAt: number;
  /** The group's shared workspace folder, when on. */
  workspace?: GroupWorkspace | null;
}

export interface GroupWorkspace {
  shareId: string;
  shareName: string;
  path: string;
}

export interface GroupDetail extends GroupSummary {
  members: GroupMember[];
  folderRules: GroupFolderRule[];
  appRules: GroupAppRule[];
}

export interface GroupInput {
  name: string;
  description?: string;
  members?: number[];
  folderRules?: GroupFolderRule[];
  appRules?: GroupAppRule[];
  /** Turn the shared workspace on or off (absent: as it is). */
  sharedWorkspace?: boolean;
}

export interface UserGroupsResponse {
  groupIds: number[];
  groups: GroupRef[];
}

export interface AccessRules {
  folderRules: GroupFolderRule[];
  appRules: GroupAppRule[];
}

export interface AccessRuleSource {
  type: "direct" | "group";
  groupId?: number | null;
  groupName?: string | null;
  rule: string;
  /** Some backends use `kind` instead of `type`. */
  kind?: "direct" | "group";
}

export type FolderLevel = "none" | "read" | "write" | "admin" | null;

export interface EffectiveFolderAccess {
  shareId?: string;
  shareName: string;
  path?: string;
  /** null/absent means No Access. */
  level: FolderLevel;
  sources: AccessRuleSource[];
  fallback?: string | null;
  /** Server-computed explicit-deny conflict (F13). */
  conflict?: {
    deniedBy: AccessRuleSource[];
    overriddenGrants: AccessRuleSource[];
  } | null;
}

export interface EffectiveAppAccess {
  appId: string;
  label?: string;
  allowed: boolean;
  readOnly: boolean;
  sources: AccessRuleSource[];
  fallback?: string | null;
}

export interface EffectiveAccess {
  user?: User;
  groups?: GroupRef[];
  folders: EffectiveFolderAccess[];
  apps: EffectiveAppAccess[];
  /** Pagination/filter metadata when the server supports F13 query params. */
  foldersTotal?: number;
  page?: number;
  perPage?: number;
}

/** GET /api/groups/{id}/impact — effect of deleting the group (F12). */
export interface GroupImpactChange {
  resource: string;
  kind: "folder" | "app";
  before?: string | boolean | null;
  after?: string | boolean | null;
}

export interface GroupImpactUser {
  userId: number;
  username: string;
  displayName?: string;
  changes?: GroupImpactChange[];
  /** Alternate shape: before/after maps of folder and app decisions. */
  before?: { folders?: Record<string, string>; apps?: Record<string, boolean | null> };
  after?: { folders?: Record<string, string>; apps?: Record<string, boolean | null> };
}

export interface GroupImpact {
  members: number;
  folderRules: number;
  appRules: number;
  users: GroupImpactUser[];
  truncated?: boolean;
}

export interface AppPermission {
  allowed: boolean;
  readOnly: boolean;
  /** False when the app was uninstalled in App Center (closed for everyone). */
  installed?: boolean;
  /** Closed to whoever visits this account's desktop. */
  closed?: boolean;
}

export interface Permissions {
  /** Keys are the fixed app ids; missing keys fall back to role defaults. */
  apps: Record<string, AppPermission>;
  groups?: GroupRef[];
}

export interface Bootstrap {
  product: string;
  description: string;
  version: string;
  setupRequired: boolean;
  setupTokenRequired: boolean;
  registrationEnabled: boolean;
  authenticated?: boolean;
  maxUploadBytes: number;
  sessionTtlHours: number;
  serverTime: number;
}

export interface SetupStatus {
  setupRequired: boolean;
  tokenRequired: boolean;
  version: string;
  product: string;
}

export interface Page<T> {
  items: T[];
  page: number;
  perPage: number;
  total: number;
}

export interface Quota {
  quotaBytes: number;
  usedBytes: number;
  freeBytes: number;
  trashBytes?: number;
}

export interface FileEntry {
  name: string;
  path: string;
  kind: "file" | "dir";
  size: number;
  modifiedAt: number;
  mime: string;
  readable: boolean;
  writable: boolean;
  /** Owner, mode and link of an entry in Server folders. */
  server?: ServerEntryMeta;
}

/** What Server folders show of an entry besides File Station's own fields. */
export interface ServerEntryMeta {
  owner: string;
  group: string;
  /** Permission bits in octal ("644"). */
  mode: string;
  /** A symbolic link's target. */
  link?: string;
  /** "socket", "fifo", "char", "block", or "broken" (a link to nothing). */
  special?: string;
}

export interface Breadcrumb {
  name: string;
  path: string;
}

export interface FileListing extends Page<FileEntry> {
  path: string;
  breadcrumbs: Breadcrumb[];
  quota: Quota;
}

export interface FileRoot {
  name: string;
  path: string;
  /** "server": the server's own folders, read and changed as root. */
  kind: "home" | "share" | "server";
  perms?: "read" | "write" | "admin" | "root";
  /** The group whose shared workspace this folder is. */
  group?: string;
}

export interface TrashEntry {
  id: string;
  originalPath: string;
  sizeBytes: number;
  kind: "file" | "dir";
  deletedAt: number;
}

export interface ShareMember {
  userId: number;
  username: string;
  perms: "read" | "write" | "admin";
}

export interface Share {
  id: string;
  name: string;
  path: string;
  description: string;
  members: ShareMember[];
  /** The groups with a rule for it. */
  groups?: Array<{ id: number; name: string; rule: FolderRule }>;
  createdAt: number;
}

export interface Job {
  id: string;
  kind: string;
  status: "pending" | "running" | "done" | "failed" | "cancelled";
  progress: number;
  total: number;
  message: string;
  userId: number | null;
  username: string;
  createdAt: number;
  startedAt: number | null;
  finishedAt: number | null;
  result?: unknown;
  error?: string | null;
}

/** How memory is split (bytes); `used + cache + free` is the total. */
export interface MonitorMemory {
  used: number;
  cache: number;
  free: number;
  available: number;
  /** From /proc/meminfo; null where it cannot be read. */
  buffers: number | null;
  cached: number | null;
  shared: number | null;
  dirty: number | null;
}

export interface MonitorHost {
  cpuPercent: number;
  cpuCores: number;
  loadAvg: number[];
  memoryUsed: number;
  memoryTotal: number;
  swapUsed: number;
  swapTotal: number;
  uptimeSecs: number;
  /** Newer servers only. */
  cpuModel?: string;
  cpuMhz?: number;
  physicalCores?: number | null;
  cpuPerCore?: number[];
  memory?: MonitorMemory;
  processCount?: number;
  os?: { name?: string | null; kernel?: string | null; arch?: string | null };
}

export interface MonitorDisk {
  mount: string;
  filesystem?: string;
  name?: string;
  totalBytes: number;
  usedBytes: number;
  availableBytes?: number;
  readOnly?: boolean;
  removable?: boolean;
}

/** One block device's I/O (`diskIo`). */
export interface MonitorDiskIo {
  device: string;
  /** What the disk calls itself; empty when it does not. */
  model?: string;
  readBytesPerSec: number;
  writeBytesPerSec: number;
  readTotal: number;
  writeTotal: number;
  busyPercent: number;
}

export interface MonitorInterface {
  name: string;
  rxBytesPerSec: number;
  txBytesPerSec: number;
  rxTotal: number;
  txTotal: number;
  rxErrors?: number;
  txErrors?: number;
  /** Administrators only. */
  addresses?: string[];
}

export interface MonitorNetwork {
  rxBytesPerSec: number;
  txBytesPerSec: number;
  rxTotal: number;
  txTotal: number;
  interfaces?: MonitorInterface[];
}

export interface MonitorSensor {
  label: string;
  celsius: number;
  criticalCelsius?: number | null;
}

/** A busy process (administrators only); CPU is a share of the whole machine. */
export interface MonitorProcess {
  pid: number;
  name: string;
  user?: string | null;
  cpuPercent: number;
  memoryBytes: number;
}

export interface ContainerMetric {
  name: string;
  cpuPercent: number;
  memoryBytes: number;
  id?: string;
  memoryLimitBytes?: number;
  memoryPercent?: number;
  pids?: number;
}

export interface ComponentHealth {
  id: string;
  name: string;
  status: "ok" | "warning" | "error" | "disabled";
  detail: string;
}

export type GpuState = "awake" | "idle" | "asleep" | "unavailable" | "waiting";

export interface GpuEngines {
  render: number | null;
  video: number | null;
  videoEnhance: number | null;
  copy: number | null;
}

/** One entry of the monitor snapshot's `gpus` (docs/BROWSER-DESIGN.md §16.8). */
export interface MonitorGpu {
  id: string;
  /** Administrators only. */
  pciAddress?: string | null;
  vendor: "nvidia" | "amd" | "intel" | string;
  label: string;
  state: GpuState;
  source?: "nvml" | "pmu" | "sysfs" | null;
  loadPercent: number | null;
  encoderPercent: number | null;
  decoderPercent: number | null;
  engines?: GpuEngines | null;
  memoryUsedBytes: number | null;
  memoryTotalBytes: number | null;
  memoryShared?: boolean;
  temperatureC: number | null;
  powerWatts: number | null;
  clockMhz: number | null;
  /** Administrators only: what the reading needs. */
  needs?: "helper" | "helper-restart" | "unit" | null;
  message?: string | null;
}

export interface MonitorSnapshot {
  ts: number;
  gpus?: MonitorGpu[];
  unavailable?: boolean;
  reason?: string;
  host?: MonitorHost;
  disks?: MonitorDisk[];
  network?: MonitorNetwork;
  containers?: ContainerMetric[];
  components?: ComponentHealth[];
  intervalSecs?: number;
  diskIo?: MonitorDiskIo[];
  temperatures?: MonitorSensor[];
  processes?: MonitorProcess[];
  /** Set for accounts that may not see the process list. */
  processesRestricted?: boolean;
  /** Set for accounts that may not see the container inventory. */
  containersRestricted?: boolean;
}

export interface SessionInfo {
  id: string;
  ip: string;
  userAgent: string;
  createdAt: number;
  lastSeenAt: number;
  expiresAt: number;
  current?: boolean;
}

/** An app the account let open another app's windows as it (host API 8). */
export interface WindowConsent {
  caller: string;
  callerName: string;
  app: string;
  appName: string;
  createdAt: number;
}

/** Control Panel → Profile → Apps that open windows as you. */
export interface WindowConsentView {
  consents: WindowConsent[];
  /** Apps the account may open that could open windows (RAST AI). */
  callers: { id: string; name: string }[];
  /** Apps whose windows they could open: File Station, Mail, Resource Monitor, Activity Logs. */
  apps: { id: string; name: string }[];
}

/** A RAST release on GitHub (Control Panel → Update). */
export interface RastRelease {
  version: string;
  name: string;
  /** Markdown. */
  notes: string;
  url: string;
  publishedAt: string;
}

/** GET /api/system/update. */
export interface UpdateView {
  current: string;
  latest: RastRelease | null;
  checkedAt: number | null;
  checkError: string | null;
  available: boolean;
  running: { runId: string; username: string; from: string; to: string; startedAt: number } | null;
  last: { from: string; to: string; ok: boolean; detail: string; output: string; username: string; finishedAt: number } | null;
  helper: { on: boolean; version?: string; sessions?: number };
  command: string;
  checkEveryHours: number;
}

export interface SystemInfo {
  product: string;
  description: string;
  version: string;
  /** The server's own ID, which a package's license names (see src/server_id.rs). */
  serverId: string;
  host: {
    hostname: string;
    os: string;
    kernel: string;
    arch: string;
    cpuCount: number;
    memoryTotalBytes: number;
    memoryAvailableBytes: number;
    uptimeSecs: number;
  };
  server: Record<string, unknown>;
  counts: { users: number; admins: number; managedApps: number };
  database: { mainBytes: number; walBytes: number; totalBytes: number };
  storage: DiskUsage;
  dataDisk: DiskUsage;
  serverTime: number;
}

export interface DiskUsage {
  available: boolean;
  reason?: string;
  mountPoint?: string;
  filesystem?: string;
  totalBytes?: number;
  usedBytes?: number;
  availableBytes?: number;
}

export interface Settings {
  siteName: string;
  loginMessage: string;
  auditRetentionDays: number;
  trashRetentionDays: number;
  defaultQuotaBytes: number;
  requireTwoFactor?: TwoFactorPolicy;
  config: {
    bind: string;
    publicUrl: string | null;
    dataDir: string;
    storageDir: string;
    sessionTtlHours: number;
    monitorIntervalSecs: number;
    maxUploadBytes: number;
    dockerEnabled: boolean;
    secureCookies: boolean;
    registrationEnabled: boolean;
    readOnly: string[];
  };
}

export interface LogEntry {
  id: number;
  createdAt: number;
  userId: number | null;
  username: string;
  action: string;
  objectType: string;
  objectId: string;
  objectPath: string;
  result: "success" | "failure" | "denied" | string;
  detail: string;
  ip: string;
}

export interface AppEnvVar {
  key: string;
  value: string;
  secret?: boolean;
}

export interface ManagedApp {
  id: string;
  name: string;
  slug: string;
  status: "running" | "stopped" | "partial" | "error" | "deploying" | "unknown";
  lastError: string;
  createdAt: number;
  updatedAt: number;
  containers?: Array<{
    name: string;
    state: string;
    image: string;
    ports?: string[];
  }>;
  ports?: string[];
  volumes?: string[];
  env?: AppEnvVar[];
}

export interface DockerStatus {
  enabled: boolean;
  available: boolean;
  version?: string;
  reason?: string;
  /** RAST version of the Docker helper (null before 0.9.1). */
  workerVersion?: string | null;
  /** The helper still runs another RAST binary and needs a restart. */
  workerOutdated?: boolean;
}

export interface ContainerInfo {
  id: string;
  name: string;
  image: string;
  state: string;
  managed: boolean;
}

export interface Backup {
  id: string;
  fileName: string;
  sizeBytes: number;
  sha256: string;
  scope: string[];
  status: "running" | "done" | "failed" | string;
  note: string;
  createdAt: number;
  finishedAt: number | null;
  error: string;
}

export interface BackupRemoteConfig {
  enabled: boolean;
  provider: "r2" | "s3" | "b2" | "minio" | "custom" | string;
  endpoint: string;
  region: string;
  bucket: string;
  prefix: string;
  accessKeyId: string;
  hasSecretKey: boolean;
  autoUpload: boolean;
  pruneRemote: boolean;
  lastUploadAt: number | null;
  lastError: string | null;
}

export interface BackupSchedule {
  enabled: boolean;
  frequency: "hourly" | "daily" | "weekly";
  timeOfDay: string;
  weekday: number;
  retentionCount: number;
  retentionDays?: number;
  scopes: string[];
  lastRunAt: number | null;
  nextRunAt: number;
}

/** POST /api/auth/login response (note: features arrive via /api/auth/me). */
export interface LoginSuccessResponse {
  twoFactorRequired?: false;
  user: User;
  csrfToken: string;
  expiresAt: number;
}

export interface LoginTwoFactorChallengeResponse {
  twoFactorRequired: true;
  challengeToken: string;
  expiresAt: number;
}

export type LoginResponse = LoginSuccessResponse | LoginTwoFactorChallengeResponse;

export interface TwoFactorStatus {
  enabled: boolean;
  confirmedAt: number | null;
  recoveryCodesRemaining: number;
  required?: boolean;
  policy?: TwoFactorPolicy;
}

export interface TwoFactorSetupResponse {
  secret: string;
  otpauthUrl: string;
  qrSvg: string;
  issuer: string;
  account: string;
}

/** GET /api/system/summary (read-only basic info for non-admin accounts) */
export interface SystemSummary {
  product: string;
  description: string;
  version: string;
  host: {
    os: string;
    arch: string;
    cpuCount: number;
    uptimeSecs: number;
  };
  server: {
    startedAt: number;
    dockerEnabled: boolean;
  };
  serverTime: number;
}

/** GET /api/system/components */
export interface ComponentStatusResponse {
  components: ComponentHealth[];
  jobsRunning: number;
  serverTime: number;
}

/** GET /api/settings/storage */
export interface StorageSettings {
  dataDir: string;
  storageDir: string;
  homesDir: string;
  sharedDir: string;
  trashDir: string;
  homes: string[];
  sharedFolders: string[];
  usedBytes: number;
  filesystem: DiskUsage;
}

/** GET /api/users/{id}/sessions */
export interface UserSessionList {
  items: SessionInfo[];
}

/** POST/PATCH /api/shares body. */
export interface ShareInput {
  name?: string;
  description?: string;
  members?: Array<{ userId: number; perms: ShareMember["perms"] }>;
}

// ---- Hardware (Control Panel → Hardware; docs/BROWSER-DESIGN.md §17.3) ----

export type HardwareCodec = "h264" | "hevc" | "av1";
export type HardwareApi = "nvenc" | "vaapi" | "v4l2" | "software";
export type HardwareKind = "gpu" | "v4l2" | "cpu";

/** A device as `GET /api/hardware/leases` lists it. */
export interface HardwareDevice {
  /** The PCI address of a GPU, the node name, or `cpu`. */
  key: string;
  /** What packages call it: `gpu0`, `video11`, `cpu`. */
  id: string;
  kind: HardwareKind;
  vendor: string | null;
  label: string;
  apis: string[];
  codecs: string[];
  available: boolean;
  /** Why it encodes nothing. */
  message: string | null;
  state: GpuState | null;
  encoderPercent: number | null;
  slots: number;
  slotsDefault: number;
  used: number;
  apps: number;
}

export interface HardwareLease {
  leaseId: string;
  app: { id: string; name: string };
  user: { id: number; username: string; displayName: string };
  kind: string;
  codec: string;
  width: number;
  height: number;
  fps: number;
  api: string;
  element: string;
  /** The device's key. */
  device: string;
  slots: number;
  startedAt: number;
}

export interface HardwareLeases {
  revision: number;
  devices: HardwareDevice[];
  leases: HardwareLease[];
}

export interface HardwareGrantDevice {
  key: string;
  id: string;
  kind: HardwareKind;
  label: string;
  present: boolean;
}

export interface HardwareGrantApp {
  appId: string;
  packageId: string;
  name: string;
  running: boolean;
  /** Keys of the devices the app may use. */
  devices: string[];
  leases: number;
  /** Browser sessions: null when the app declares none (no switch), else whether an administrator allowed them. */
  sessions: boolean | null;
  /** Web apps (host API 14): null when the app does not ask for them (no switch), else whether an administrator allowed them. */
  webApps: boolean | null;
  /** Run web apps (the app engine, host API 16): null when the app does not ask for it (no switch), else whether an administrator allowed it. */
  engine: boolean | null;
}

export interface HardwareGrants {
  devices: HardwareGrantDevice[];
  apps: HardwareGrantApp[];
}

/** One test encode of the probe (`video[]` of `GET /api/hardware`). */
export interface HardwareVideoRow {
  device: string;
  pciAddress: string | null;
  api: string;
  codec: string;
  direction: string;
  element: string | null;
  confirmed: boolean;
  kept: boolean;
  failure: string | null;
  error: string | null;
  hint: string | null;
  /** The package the Install button adds for this row; absent from a helper that was not restarted. */
  install: HardwareInstallPackage | null;
}

/** A repository a package needs, from `install[].repository`. */
export interface HardwareRepository {
  id: string;
  name: string;
  enabled: boolean;
  /** The official how-to for turning it on. */
  url: string | null;
}

/** Where an install comes from: the system's package tool, or NVIDIA's own download. */
export type HardwareInstallSource = "distro" | "nvidia";

/**
 * What a missing encoder needs (`video[].install` and `install[]`). `package`
 * is null when this system has nothing RAST installs (the page then names the
 * upstream project). `NVIDIA` libraries carry the loaded driver's version.
 */
export interface HardwareInstallPackage {
  package: string | null;
  version: string | null;
  /** The neutral need, such as `intel-va-driver`. */
  need: string | null;
  /** "Intel VA-API driver". */
  label: string | null;
  /** "Intel media-driver": the project that makes it. */
  upstream: string | null;
  /** `apt`, `dnf`, `zypper` or `pacman`; null for NVIDIA's download or no package tool. */
  manager: string | null;
  source: HardwareInstallSource | null;
  /** `nvidia` when NVIDIA's download takes over if the package tool has no match. */
  fallback: "nvidia" | null;
  repository: HardwareRepository | null;
  /** NVIDIA's license for the download. */
  licenseUrl: string | null;
  /** Software with a page of its own instead of a package (Google Chrome on Ubuntu); https on a known host. */
  manual: { name: string; url: string } | null;
}

/** One suggested package of `GET /api/hardware` (`install[]`). */
export interface HardwareInstall extends HardwareInstallPackage {
  package: string;
  /** What the entry serves: video encoding or browser sessions. */
  for: "video" | "sessions";
  /** The needs it serves, with their plain names. */
  needs: string[];
  labels: string[];
  /** PCI addresses (or `cpu`) and codecs it fixes. */
  fixes: Array<{ device: string; pciAddress: string | null; api: string; codec: string; direction: string }>;
  installing: boolean;
  jobId: string | null;
}

/** The `system` block of `GET /api/hardware`. */
export interface HardwareSystem {
  /** "Ubuntu 26.04 LTS". */
  name: string;
  id: string | null;
  versionId: string | null;
  family: string | null;
  flavor: string | null;
  /** The package tool RAST uses here; null on an unknown or image-based system. */
  manager: string | null;
  immutable: boolean;
  nvidiaDownload: boolean;
}

/** The parts of `GET /api/hardware` the Hardware page reads. */
export interface HardwareReport {
  scannedAt: number | null;
  scanning: boolean;
  system: HardwareSystem | null;
  gpus: Array<{
    pciAddress: string;
    name: string | null;
    vendor: string;
    driver: string | null;
    renderNode: string | null;
    available: boolean;
    problem: string | null;
    nvidiaDriver: string | null;
  }>;
  video: HardwareVideoRow[];
  install: HardwareInstall[];
  /** Needs of browser sessions that have a page instead of a package (`install[]` with no package). */
  sessionManual: Array<HardwareInstallPackage & { needs: string[] }>;
  probe: { state: string; message: string | null; skipping: string[]; kept: number };
}

// ---- Browser sessions (docs/BROWSER-DESIGN.md §18.3) ----

/** One running session of `GET /api/hardware/sessions`. */
export interface HardwareSession {
  sessionId: string;
  app: { id: string; name: string };
  user: { id: number; username: string; displayName: string };
  kind: string;
  /** "Google Chrome 158". */
  browser: string;
  /** "GeForce GTX 1660 Ti (nvenc)". */
  encoder: string;
  width: number;
  height: number;
  audio: boolean;
  startedAt: number;
}

export type SessionRequirementKey = "browser" | "network" | "display" | "media" | "audio" | "users";

/** One part a browser session needs (`requirements.<key>`). */
export interface SessionRequirement {
  key: SessionRequirementKey;
  state: "ok" | "missing" | "unknown";
  /** The neutral need id of a missing part (`pasta`, `xvfb`), when RAST can install it. */
  need: string | null;
  message: string | null;
  /** "Google Chrome 158" for a browser that is ready. */
  detail: string | null;
}

export interface SessionRequirements {
  ready: boolean;
  /** `ok`, `old` (rast-terminal.service needs a restart) or `off`. */
  helper: "ok" | "old" | "off" | "unknown";
  rows: SessionRequirement[];
}

export interface HardwareSessions {
  revision: number;
  limits: { perServer: number; running: number };
  requirements: SessionRequirements;
  sessions: HardwareSession[];
}
