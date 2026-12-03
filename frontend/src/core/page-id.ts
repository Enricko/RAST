// This page's own id: one per browser tab, new on each load. RAST knows the
// account's open desktop pages by it (`/api/events?page=`), and requests an
// app package sends to the person's own app windows name the page that
// took them (RAST AI working in WordCraft on this desktop).

function newPageId(): string {
  const random =
    typeof crypto !== "undefined" && "randomUUID" in crypto
      ? crypto.randomUUID().replace(/-/g, "").slice(0, 16)
      : Math.random().toString(36).slice(2, 18);
  return `p-${random}`;
}

export const PAGE_ID = newPageId();
