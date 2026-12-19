# Web App Catalog templates (RAST Deploy / App Engine)

One TOML file per template, listed in `SOURCES` in `../mod.rs` and compiled
into the binary. `cargo test --lib studio::catalog` checks every file.

Templates run inside RAST's sandboxed Web Apps engine (`src/worker/webapps.rs`):
non-root (`--user <uid>:<gid>`), `--cap-drop ALL`, `--security-opt
no-new-privileges`, a single exposed port (`>= 1024`) proxied by RAST on
`/app/<slug>/`, `<slug>.<base>` and custom domains, persistent storage mounted
at `/data` (`$DATA_DIR`), and optional RAST-managed MySQL mounted read-only at
`/run/mysqld/mysqld.sock` (`$DB_SOCKET`).

```toml
id = "example"                  # same as the file name and SOURCES entry
name = "Example"
category = "Websites"
summary = "One line for the card."
description = "A few sentences for the setup form."
website = "https://example.org"
color = "#336699"
monogram = "Ex"
image = "example/app:1"         # must match the Dockerfile's FROM line
# database = "mysql"            # optional: request RAST-managed MySQL
memoryMb = 512                  # recommended memory limit in MiB
healthPath = "/"                # empty = any HTTP response at /
openPath = "/"                  # appended to the app URL for "Open"
notes = ["Shown before and after deploy."]

[[fields]]
key = "ADMIN_PASSWORD"
label = "Admin password"
kind = "password"               # text | email | username | password | secret | timezone
# default = "..."
# help = "..."
# prefill = "timezone"
# format = "alphanumeric64"     # secret only: alphanumeric | alphanumeric64 | hex64 | base64-32

[env]
# Supports ${FIELD_KEY}, {{BASE_URL}}, {{BASE_HOST}}, {{BASE_SCHEME}},
# {{BASE_PATH}}, {{APP_SLUG}}, and (when database = "mysql") ${DB_DATABASE},
# ${DB_USERNAME}, ${DB_PASSWORD}, ${DB_SOCKET}, ${DB_HOST}.
APP_URL = "{{BASE_URL}}"
ADMIN_PASSWORD = "${ADMIN_PASSWORD}"

[dockerfile]
text = '''
FROM example/app:1
EXPOSE 8080
'''

# Optional helper files copied into the release alongside Dockerfile.
[[files]]
path = "entrypoint.sh"
executable = true
content = '''
#!/bin/sh
exec "$@"
'''
```

Rules enforced by the tests:
- `image` has a tag and matches `FROM` in `dockerfile`;
- `dockerfile` declares exactly one `EXPOSE` port `>= 1024` (unprivileged);
- every `[env]` key passes `containers::valid_env_name` (never `PORT`, `HOST`,
  `DATA_DIR`, `HOME`, `PATH`, `USER`, `RAST_*`, etc. — RAST sets those);
- every `[[fields]]` key is used in `[env]`, and every `${KEY}` in `[env]` is
  either a declared field or (when `database = "mysql"`) a MySQL engine key;
- every `[[files]]` path is relative and referenced by `dockerfile`.
- no `chmod -R a+rX` over an image's own files: it copies every file into a new
  layer, which takes minutes for a large app. Change only the files that need
  it, with `find … -exec chmod a+rX {} +` as `9router.toml` does.
