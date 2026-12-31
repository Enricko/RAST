# RAST's command line

`rast` in a workspace (VS Code's terminal, and the AI programs that work in
it) reaches what RAST and its apps can do:

```console
$ rast                          # the apps there are, one line each
$ rast docker                   # one app's commands
$ rast docker logs web --tail 50
$ rast files find invoice /Documents
$ rast docker restart web       # waits until the person allows it
$ rast api GET '/api/jobs?perPage=5'
```

An AI program reads about an app when it needs it, so what it does not use
costs it nothing. Answers are short tables (`--json` gives the whole answer).
Paths may be the workspace's (`./a.txt`, `/home/alice/a.txt`) or RAST's
(`/Documents/a.txt`, `/shared/team/a.txt`). `-` stands for what is piped in.

| Exit code | |
| --- | --- |
| 0 | done |
| 1 | RAST could not do it; why is on stderr |
| 2 | the command is not written right |
| 69 | RAST does not answer (it is restarting) |
| 75 | the person has not answered yet: run the same command again to go on waiting |
| 77 | the person said no, or it is closed to the command line |

This `rast` is not the server's own `rast` (`rast backup`, `rast doctor`),
which runs outside of workspaces.

## The person's desktop

`rast desktop` uses the desktop in front of the person, who sees it happen:

```console
$ rast desktop open files /Downloads
w1 files — File Station — /Downloads is open
$ rast desktop look
w1 files — File Station — /Downloads
22 field "Search" = ""
46 item "Report 2026.txt"
$ rast desktop click 46 --double
double-click item “Report 2026.txt” in File Station
in front now: w2 notepad — Report 2026.txt — Notepad
```

A look is text, not a picture: the words of a window, and a number for each
thing that can be used. A number stays with its thing, also when a list draws
itself anew. `rast desktop --help` has the rest: `close`, `left`, `type`,
`key`, `scroll`, `drag`. A web page app (WordCraft) has commands of its own:
`rast window wordcraft ui.inspect`.

- **The person sees it:** a pointer with the program's name goes to each
  thing first, on all of their open pages, and a bar says who uses the desktop.
  **Stop** takes back every permission and keeps the desktop for 30 seconds.
- **They come first:** nothing is done while they type.
- **They are asked:** opening and arranging windows shows itself. Closing,
  looking, clicking and typing need their word, once or for an hour.
- **What a click causes** is marked by the page (`X-RAST-Hand`) and goes
  through the same rules as a command (`src/cli/hand.rs`): what is asked about
  every time, and every deletion, brings its own question with the name of what
  was clicked. The mark ends with the person's own next click or key.
- **Closed:** RAST's questions (they take real clicks only), passwords and
  two-factor codes, Terminal, VS Code, RAST Code, RAST AI, RAST Remote and
  phpMyAdmin. A window that shows the server's own files or a container's
  settings is asked about each time.

It works in the page the person has open; with none open, the other commands
still do. `X-Agent` in the client's request (`claude`, `codex`) gives the
pointer its name and proves nothing.

## Who it speaks for

A workspace has a socket of its own (`<data_dir>/cli/<program>/<account>/`,
mounted read-only at `/run/rast-cli`). RAST knows by the socket whose
workspace it is; the workspace has no session, password or token. A command
becomes a request through RAST's own router as that account
(`api::router_for_accounts`), so roles, app rules and folder rules hold as in
a browser. It is refused when the account is turned off, lost the app the
workspace belongs to, has to choose a new password or set up two-factor
authentication, and while somebody visits the desktop with less than the
account has.

## What the person is asked

A program in a workspace may act on words it read in a web page or a mail, so
the account's rights alone are not enough. `src/cli/gate.rs` looks at the
request that would be made:

- **Runs by itself:** reads of files, containers, the monitor, logs, jobs,
  App Center and the like. Only what is listed there.
- **Asked about:** changes, and every read nobody listed (mail). The person
  may allow the same kind of command for an hour.
- **Asked about every time:** what reaches further. Accounts, settings,
  security, software, new containers, share links, sending mail, deleting,
  the server's own files (`/server`), a backup's download and a container's
  environment.
- **Closed:** sign-ins and passwords, shells and live connections, the
  desktop's own state, RAST AI's approvals, and the questions themselves.

The question is a card on the account's desktop with the command as it was
typed. It takes no keyboard and no click in its first moment. An answer counts
for one run of that very command: same words, folder and piped-in text. A
question is kept for 10 minutes, at most 5 at a time. Everything that was
asked about is in Activity Logs as `cli.run`.

| Route | |
| --- | --- |
| `GET /api/cli/asks` | `{asks:[{id, line, input, cwd, from, kind, about}]}`: what waits for the account's word |
| `POST /api/cli/asks/{id}` | `{answer: "once" \| "awhile" \| "no"}` |
| `DELETE /api/cli/asks` | takes back what was allowed for a while, and every question; `rast desktop` rests for 30 seconds |

The live event `cli.ask` says that the list changed.

## An app package's commands

A package puts `rast-cli.json` into its version folder, beside `ui/`. There is
nothing to declare in the manifest, and a RAST from before the command line
ignores the file.

```json
{
  "name": "notes",
  "about": "Notes with tags",
  "commands": [
    {"name": "ls", "args": "[words] --tag=<tag>", "about": "List notes",
     "do": "GET /api/notes/list", "as": {"words": "q"}, "reads": true,
     "show": {"rows": "items", "columns": ["id", "title", "changedAt:time"]}},
    {"name": "add", "args": "<title> <text>", "about": "Write a note",
     "do": "POST /api/notes/list", "kinds": {"text": "input"}, "show": {"done": "written"}},
    {"name": "open", "args": "<id>", "about": "Show one on the desktop", "window": "notes.open"}
  ]
}
```

- `name`: the word after `rast`; RAST's own words are taken. `about`: one short line.
- `args`: `<needed>`, `[optional]`, `[optional=usual]`, `<several...>`,
  `--switch`, `--option=<value>`.
- `do`: a request to the app's own part of the API (`server.apiPrefix`), with
  `{arg}` for an argument in the path. The other arguments go into the query
  of a `GET` or `DELETE`, or the JSON body of a change. `window` instead: a
  method of the app's open window (`ctx.onRequest`).
- `as`: an argument's name in the request. `set`: what the request always has.
- `kinds`: `path`, `number`, `json` or `input` (`-` is what is piped in);
  `path`, `paths` and `folder` are files without saying so.
- `show`: `rows` and `columns` (`name`, or `name:size`, `:time`, `:percent`),
  one field as `text`, or what to say when it is `done`.
- `job`: the answer has a `jobId`; the command waits for its end.
- `reads`: it changes nothing and shows nothing private, so nobody is asked.

A file with a fault is left out as a whole, with the reason in RAST's log.
