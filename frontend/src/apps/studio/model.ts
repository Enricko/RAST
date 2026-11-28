export interface RuntimeStatus {
  running: boolean;
  state: string;
  pid: number | null;
  port: number | null;
  startedAt: number | null;
  lastError: string | null;
  detectedKind: string;
}

export interface ProjectView {
  id: string;
  ownerId: number;
  name: string;
  slug: string;
  folder: string;
  mode: "auto" | "static" | "server";
  runtime: string;
  command: string;
  port: number | null;
  publicDir: string;
  visibility: "public" | "auth" | "private";
  deployed: boolean;
  deployedAt: number | null;
  packageId: string | null;
  createdAt: number;
  updatedAt: number;
  status: RuntimeStatus;
  previewUrl: string;
  deployUrl: string;
  detectedKind: string;
  detectedMode: string;
  detectedCommand: string;
}

export type ViewportMode = "desktop" | "tablet" | "mobile";

/** Format the public deploy address for display/copying. */
export function fullDeployUrl(origin: string, deployPath: string): string {
  const cleanOrigin = origin.replace(/\/+$/, "");
  const cleanPath = deployPath.startsWith("/") ? deployPath : `/${deployPath}`;
  return `${cleanOrigin}${cleanPath}`;
}

export const STUDIO_COMMANDS = [
  { id: "project.list", label: "List all Sandbox Studio projects" },
  {
    id: "project.create",
    label: "Register a folder as a Sandbox project",
    params: { name: "string", folder: "string", slug: "string?", mode: "auto|static|server?", command: "string?", publicDir: "string?", visibility: "public|auth|private?" },
  },
  { id: "project.select", label: "Select a project in Sandbox Studio", params: { idOrSlug: "string" } },
  { id: "project.start", label: "Start the sandbox server for a project", params: { idOrSlug: "string?" } },
  { id: "project.stop", label: "Stop the sandbox server for a project", params: { idOrSlug: "string?" } },
  { id: "project.reload", label: "Reload the live preview iframe" },
  { id: "project.viewport", label: "Switch preview viewport (desktop, tablet, mobile)", params: { viewport: "desktop|tablet|mobile" } },
  { id: "project.logs", label: "Read recent stdout/stderr logs for a project", params: { idOrSlug: "string?" } },
  { id: "project.deploy", label: "Deploy project to /app/<slug>", params: { idOrSlug: "string?", slug: "string?", visibility: "public|auth|private?" } },
  { id: "project.undeploy", label: "Unpublish project from /app/<slug>", params: { idOrSlug: "string?" } },
  { id: "project.package", label: "Package & install project as a Custom RAST App", params: { idOrSlug: "string?", version: "string?" } },
];
