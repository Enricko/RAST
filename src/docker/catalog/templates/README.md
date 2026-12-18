# App catalog templates

One TOML file per app, listed in `SOURCES` in `../mod.rs` and compiled into
the binary. `cargo test --lib docker::catalog` checks every file; run
`cargo test --lib docker::catalog -- --ignored` with the Docker CLI installed
to validate them with the real `docker compose config` and RAST's sandbox
policy.

```toml
id = "example"            # same as the file name and the SOURCES entry
name = "Example"
category = "Productivity"
summary = "One line for the card."
description = "A few sentences for the install form."
website = "https://example.org"
color = "#336699"          # tile colour
monogram = "Ex"            # two letters on the tile
images = ["example/app:1"] # every image in the Compose file, with a tag
notes = ["Shown before and after install."]

[open]                     # optional "Open" button
port = "HTTP_PORT"         # a port field
path = "/"

[[fields]]
key = "HTTP_PORT"          # read in the Compose file as ${HTTP_PORT}
label = "Web port"
kind = "port"              # port | text | username | password | secret | host | hosts | timezone
default = "8080"
# help = "..."             # hint under the field
# prefill = "hostname"     # or "timezone": filled in by the browser
# format = "hex64"         # secret only: alphanumeric (default) | alphanumeric64 | hex64 | base64-32

[compose]
text = '''
services:
  app:
    image: example/app:1
    ports:
      - "${HTTP_PORT}:80"
    volumes:
      - data:/data
volumes:
  data: {}
'''
```

Rules the tests enforce: every `${KEY}` has a field and every field is used;
`images` matches the `image:` lines; named volumes only (no host paths,
devices, host networking or extra privileges); every visible field except
passwords has a default or a prefill. `secret` fields are generated on the
server (32 letters and digits) and never shown; `password` fields are set by
the user, who sees them in the form.
