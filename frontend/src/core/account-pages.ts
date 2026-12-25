// Pages that want to know who somebody is: to sign in, to let an app use an
// account (OAuth, a device's code), or to manage the account (keys, tokens,
// settings). The person is signed in to them in their own browser, where
// their passkeys and saved passwords work, too.
//
// It goes by the address alone, so it is a guess. Where it is wrong a page
// opens in the other browser and works there as well.

/** Hosts that are there for it: `accounts.google.com`, `dash.cloudflare.com`. */
const HOST = /^(accounts?|login|signin|sso|auth|oauth2?|idp|console|dash|dashboard|platform)\.[^.]+\..|\.console\./;

/** Pages about it, to read: a manual, an article, a file of somebody's program. */
const READING_HOST = /^(docs?|developers?|help|support|learn|blog|wiki)\.|(^|\.)wikipedia\.org$/;
const READING = /^(docs?|documentation|manual|help|support|learn|guides?|blog|articles?|wiki|questions|packages?|blob|tree|raw|issues|pull|discussions|releases)$/;

/** Hosts whose addresses begin with an owner and the name of a project, which may be any word. */
const PROJECTS = /^(www\.)?(github\.com|codeberg\.org|huggingface\.co)$/;
const PROJECTS_OWN = /^(login|join|signup|sessions|settings)$/;

/** A part of a path that says so, alone or beside one other word: `login`, `cli-login`, `authorize_device`, `wp-login.php`. */
const PART =
  /^([a-z0-9]+[-_.])?(log[-_]?(in|on)|sign[-_]?(in|up)|sso|saml2?|oauth2?|openid[-_]connect|auth(ori[sz]e|enticate)?|device[-_]?login|api[-_]?keys?|(access|api)[-_]?tokens?|authtoken|magic[-_]link)([-_.][a-z0-9]+)?$/;
/** Those that say it only at the end of a path, and those that say it as they are. */
const LAST = /^(device|activate|keys|tokens)$/;
const WHOLE = /^settings$/;

/** Whether a website's page is one to sign in, or of the person's own account there. */
export function isAccountPage(url: URL): boolean {
  const query = url.searchParams;
  // What asks for an account on behalf of an app says so by the same names everywhere.
  if (query.has("client_id") && ["redirect_uri", "response_type", "scope"].some((name) => query.has(name))) return true;
  if (query.has("user_code") || query.has("SAMLRequest")) return true;

  const host = url.hostname;
  const parts = url.pathname.toLowerCase().split("/").filter(Boolean);
  if (READING_HOST.test(host) || parts.some((part) => READING.test(part))) return false;
  if (HOST.test(host)) return true;
  const named = PROJECTS.test(host) ? 2 : 0;
  if (named && PROJECTS_OWN.test(parts[0] ?? "")) return true;
  return parts.some((part, at) => at >= named && (PART.test(part) || WHOLE.test(part) || (at === parts.length - 1 && LAST.test(part))));
}
