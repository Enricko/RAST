// Where links lead: to RAST's web browser when the account has one that is
// ready, or to the person's own.
import assert from "node:assert/strict";
import test from "node:test";

import type { AppDefinition } from "../src/core/app";
import { addressOf, browserFor } from "../src/core/links";
import { packageAppDefinition, pagesShowAt, type PackageSite, type PackageWindow } from "../src/core/package-apps";
import { addressesIn } from "../src/core/terminal-links";

const RAST = "https://rast.example.com";
const kindOf = (href: string, rast = RAST): string => addressOf(href, `${rast}/`, rast)?.kind ?? "own";

test("websites and this server's programs go to RAST's browser", () => {
  for (const href of ["https://example.org/a?b#c", "http://example.org", "//example.org/x", "https://8.8.8.8/", "http://[2606:4700::1111]/", "https://app.example.com/"]) {
    assert.equal(kindOf(href), "web", href);
  }
  for (const href of ["http://localhost:3000/", "http://LOCALHOST:3000", "http://app.localhost:5173", "http://127.0.0.1:8080/x", "http://[::1]:8080/", "http://localhost./"]) {
    assert.equal(kindOf(href), "localhost", href);
  }
  assert.equal(addressOf("//example.org/x", `${RAST}/`, RAST)?.url, "https://example.org/x");
});

test("pages to sign in and of an account stay with the person's own browser", () => {
  const own = `accounts.google.com/o/oauth2/v2/auth?client_id=x&redirect_uri=y aistudio.google.com/apikey api.together.ai/settings/api-keys
    app.fireworks.ai/settings/users/api-keys auth.openai.com/oauth/authorize auth.openai.com/log-in auth.x.ai/oauth2/authorize claude.ai/oauth/authorize?code=true
    claude.ai/login claude.ai/settings/usage chatgpt.com/codex/settings/usage chat.qwen.ai/device?user_code=QWEN-1234 www.kimi.com/code/authorize_device
    iflow.cn/oauth?x=1 console.groq.com/keys console.mistral.ai/api-keys console.x.ai modelstudio.console.alibabacloud.com openrouter.ai/settings/keys
    platform.claude.com/settings/keys platform.openai.com/api-keys platform.deepseek.com/api_keys platform.kimi.ai/console/api-keys platform.minimax.io
    z.ai/manage-apikey/apikey-list huggingface.co/settings/tokens github.com/login github.com/login/device github.com/login/oauth/authorize?client_id=x
    github.com/settings/applications/new github.com/settings/copilot github.com/acme/shop/settings/keys/new gitlab.com/acme/shop/-/settings/repository
    gitlab.com/users/sign_in dash.cloudflare.com/profile/api-tokens dash.cloudflare.com/?to=/:account/tunnels login.microsoftonline.com/common/oauth2/v2.0/authorize
    microsoft.com/devicelogin vercel.com/oauth/device?user_code=A fly.io/app/auth/cli/1 railway.com/cli-login?d=1 supabase.com/dashboard/cli/login www.npmjs.com/login?next=/x
    app.netlify.com/authorize?ticket=1 dashboard.stripe.com/stripecli/confirm_auth login.tailscale.com/a/1 dashboard.ngrok.com/get-started/your-authtoken
    device.sso.us-east-1.amazonaws.com/?user_code=A cli-auth.heroku.com/auth/cli/browser/1 shop.example/wp-login.php shop.example/en/Sign-In
    sso.example.org/realms/a/protocol/openid-connect/auth shop.example/docs?client_id=1&response_type=code`;
  for (const href of own.trim().split(/\s+/)) assert.equal(kindOf(`https://${href}`), "own", href);
  const web = `github.com/oauth2-proxy/oauth2-proxy github.com/acme/auth github.com/acme/login/issues/2 github.com/acme/shop/blob/main/settings/index.ts huggingface.co/acme/keys
    docs.github.com/en/authentication platform.claude.com/docs/en/api/overview developers.google.com/identity/protocols/oauth2 opencode.ai/docs/console/go/
    supabase.com/docs/guides/auth stackoverflow.com/questions/1/how-to-login id.wikipedia.org/wiki/OAuth en.wikipedia.org/wiki/Login www.npmjs.com/package/login
    www.google.com/search?q=login www.youtube.com/watch?v=device example.org/blog/login dash.org console.dev example.org/devices/keys/1 example.org/device/7
    example.org/how-to-login-with-google example.org/authors/ann example.org/author example.org/?token=1`;
  for (const href of web.trim().split(/\s+/)) assert.equal(kindOf(`https://${href}`), "web", href);
  // A program on this server is out of the own browser's reach, its sign-in page as well.
  assert.equal(kindOf("http://localhost:9000/login"), "localhost");
});

test("a program that listens everywhere is found on localhost", () => {
  assert.deepEqual(addressOf("http://0.0.0.0:8000/docs?x=1", RAST, RAST), { url: "http://localhost:8000/docs?x=1", kind: "localhost" });
  assert.deepEqual(addressOf("http://[::]:8000/", RAST, RAST), { url: "http://localhost:8000/", kind: "localhost" });
});

test("the rest stays with the person's own browser", () => {
  // RAST's own addresses need the sign-in there.
  for (const href of ["/api/files/download?path=/a", "https://rast.example.com/x", "#top", "", "mailto:a@example.org", "javascript:void 0", "blob:https://rast.example.com/1", "data:text/html,x", "ftp://example.org/", "https://", "https://name:word@example.org/"]) {
    assert.equal(kindOf(href), "own", href);
  }
  // The device's own network is out of the server's reach for a browser.
  for (const host of ["192.168.1.1", "10.0.0.2:8080", "172.16.0.1", "172.31.255.1", "169.254.1.1", "100.64.0.1", "127.0.0.2", "[fd00::1]", "[fe80::1]", "nas", "nas:8080", "nas.local", "router.lan", "x.home.arpa", "db.internal"]) {
    assert.equal(kindOf(`http://${host}/`), "own", host);
  }
  for (const host of ["172.15.0.1", "172.32.0.1", "100.63.0.1", "100.128.0.1", "192.169.1.1", "local.example.org", "example.dev"]) {
    assert.equal(kindOf(`http://${host}/`), "web", host);
  }
  // RAST on this computer: its own port is RAST's, another one is a program.
  assert.equal(kindOf("http://localhost:8720/x", "http://localhost:8720"), "own");
  assert.equal(kindOf("http://localhost:3000/x", "http://localhost:8720"), "localhost");
});

const app = (id: string, opens?: string[]): AppDefinition => ({ id, name: id, icon: "", description: "", ...(opens ? { opens } : {}), mount() {} });

test("the first app that opens an address gets it; localhost is for administrators", () => {
  const apps = [app("notepad", ["text"]), app("browser", ["web", "localhost"]), app("other", ["web"])];
  assert.equal(browserFor(apps, "web", false)?.id, "browser");
  assert.equal(browserFor(apps, "localhost", true)?.id, "browser");
  assert.equal(browserFor(apps, "localhost", false), undefined);
  assert.equal(browserFor([app("notepad", ["text"]), app("files")], "web", true), undefined);
});

test("an app with addresses of its own opens links once its pages can show", () => {
  const site = (web: string | null, local: string | null, rast: string | null = RAST): PackageSite => ({
    addresses: [{ name: "web", host: web }, { name: "local", host: local }],
    rast,
  });
  assert.equal(pagesShowAt(RAST, null), true);
  assert.equal(pagesShowAt(RAST, site("b.example.com", "l.example.com")), true);
  assert.equal(pagesShowAt(RAST, site("b.example.com", null)), false);
  assert.equal(pagesShowAt("http://192.168.1.2:8720", site("b.example.com", "l.example.com")), false);
  assert.equal(pagesShowAt("http://localhost:8720", site("b.example.com", "l.example.com", null)), false);
  assert.equal(pagesShowAt("http://localhost:8720", site("b.localhost", "l.localhost", null)), true);

  const window = (chosen: PackageSite | null): PackageWindow => ({
    appId: "browser", packageId: "browser", name: "Browser", description: "", version: "1.0.0", entry: "/x.js", styles: [], sdk: 1,
    opens: ["web", "localhost", ".url"], site: chosen,
  });
  assert.deepEqual(packageAppDefinition(window(null)).opens, ["web", "localhost", ".url"]);
  // What it opens beside addresses is not held back.
  assert.deepEqual(packageAppDefinition(window(site(null, null))).opens, [".url"]);
});

test("addresses in a terminal's text, without the sentence around them", () => {
  const urls = (text: string): string[] => addressesIn(text).map(({ url }) => url);
  assert.deepEqual(addressesIn("  ➜  Local:   http://localhost:5173/"), [{ at: 14, url: "http://localhost:5173/" }]);
  assert.deepEqual(urls("See https://example.org/a, https://example.org/b. (https://example.org/c)!"), ["https://example.org/a", "https://example.org/b", "https://example.org/c"]);
  assert.deepEqual(urls("https://en.wikipedia.org/wiki/Test_(film) [docs](https://example.org/x)"), ["https://en.wikipedia.org/wiki/Test_(film)", "https://example.org/x"]);
  assert.deepEqual(urls(`<https://example.org/q?a=1&b=2#c> "https://example.org/d" 'https://example.org/e'`), ["https://example.org/q?a=1&b=2#c", "https://example.org/d", "https://example.org/e"]);
  assert.deepEqual(urls("https://例え.jp/テスト│ http://[::1]:3000/"), ["https://例え.jp/テスト", "http://[::1]:3000/"]);
  assert.deepEqual(urls("nothing: http:// https://... file:///etc/hosts example.org"), []);
});
