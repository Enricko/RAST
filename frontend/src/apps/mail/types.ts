// Mail's API shapes (see src/api/mail.rs).

export type Folder = "inbox" | "starred" | "sent" | "drafts" | "all" | "spam" | "trash";

export interface Person {
  name: string;
  address: string;
}

export interface MailAddress {
  id: number;
  address: string;
  kind: "personal" | "shared";
  name: string;
  counts: { inbox?: number; spam?: number; drafts?: number };
}

export interface MailOverview {
  domain: string | null;
  addresses: MailAddress[];
  sending: boolean;
  receiving: boolean;
  maxMessage: number;
}

export interface ThreadSummary {
  threadId: number;
  addressId: number;
  latestId: number;
  subject: string;
  snippet: string;
  participants: Array<{ name: string; unread: boolean; draft: boolean }>;
  count: number;
  unread: number;
  starred: boolean;
  hasAttachments: boolean;
  drafts: number;
  failed: boolean;
  folders: string[];
  date: number;
}

export interface ThreadPage {
  threads: ThreadSummary[];
  total: number;
  page: number;
  pageSize: number;
}

export interface Attachment {
  index: number;
  name: string;
  type: string;
  size: number;
}

export interface Upload {
  token: string;
  name: string;
  type: string;
  size: number;
}

/** What the compose window holds (a draft keeps the same). */
export interface ComposeData {
  from: number;
  to: string[];
  cc: string[];
  bcc: string[];
  subject: string;
  text: string;
  html: string;
  attachments: Upload[];
  replyTo?: number | null;
  forwardOf?: number | null;
  draftId?: number | null;
}

export interface MailMessage {
  id: number;
  addressId: number;
  threadId: number;
  direction: "in" | "out";
  folder: string;
  from: Person;
  to: Person[];
  cc: Person[];
  bcc: Person[];
  replyTo: string;
  subject: string;
  snippet: string;
  text: string;
  clipped: boolean;
  hasHtml: boolean;
  attachments: Attachment[];
  size: number;
  date: number;
  seen: boolean;
  starred: boolean;
  status: "" | "sending" | "sent" | "failed";
  statusDetail: string;
  auth: string;
  sentBy: { id: number; me: boolean; name: string } | null;
  draft: ComposeData | null;
}

export interface MailThread {
  threadId: number;
  addressId: number;
  subject: string;
  messages: MailMessage[];
}

/** Where the window is (saved with it). */
export interface MailPlace {
  box: "all" | number;
  folder: Folder;
  q: string;
  page: number;
  thread: number | null;
}
