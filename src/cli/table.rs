//! The commands: what an app offers, as data. RAST's own are in
//! `commands.json`; an app package brings its own in `rast-cli.json`, in the
//! same words (docs/CLI.md).
//!
//! A command stands for one request to RAST's API (`"do": "GET /api/files"`)
//! or one question to the app's window (`"window": "engine.execute"`). Its
//! arguments are written the way they are used: `<path>`, `[path=/]`,
//! `<paths...>`, `--all`, `--tail=<lines>`.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::{Map, Value};

/// An app's commands.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Table {
    /// The word after `rast`.
    pub name: String,
    pub about: String,
    /// The app whose access rule says who sees it (RAST's own commands).
    #[serde(default)]
    pub app: Option<String>,
    pub commands: Vec<Command>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Command {
    pub name: String,
    pub about: String,
    #[serde(default)]
    pub args: String,
    /// `GET /api/files`, with `{arg}` for an argument in the path.
    #[serde(default, rename = "do")]
    pub request: Option<String>,
    /// A method of the app's own window.
    #[serde(default)]
    pub window: Option<String>,
    /// An argument's name in the request, where it is not the same.
    #[serde(default, rename = "as")]
    pub names: BTreeMap<String, String>,
    /// What an argument is, where its name does not say it.
    #[serde(default)]
    pub kinds: BTreeMap<String, Kind>,
    /// What the request always has.
    #[serde(default)]
    pub set: Map<String, Value>,
    #[serde(default)]
    pub show: Show,
    /// The answer names a job: its end is what the command waits for.
    #[serde(default)]
    pub job: bool,
    /// It changes nothing, though its request looks as if it did. An app
    /// package may say so of its own requests only.
    #[serde(default)]
    pub reads: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Text,
    /// A file: as it is called in the workspace, or in RAST.
    Path,
    Number,
    Json,
    /// `-` is what is piped in.
    Input,
}

/// What of the answer is shown.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Show {
    /// Where the list is in the answer (`items`; dots go deeper).
    #[serde(default)]
    pub rows: Option<String>,
    /// The fields of a row, `name` or `name:size`, `:time`, `:percent`.
    #[serde(default)]
    pub columns: Vec<String>,
    /// One field alone, as it is.
    #[serde(default)]
    pub text: Option<String>,
    /// What to say when it worked and there is nothing to show.
    #[serde(default)]
    pub done: Option<String>,
}

/// One argument of a command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Arg {
    pub name: String,
    pub shape: Shape,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Shape {
    Needed,
    Optional(Option<String>),
    /// All that follow, at least one.
    Rest,
    /// `--name`
    Switch,
    /// `--name <value>`
    Option,
}

/// The arguments as a command writes them.
pub fn args(written: &str) -> Result<Vec<Arg>, String> {
    let mut all = Vec::new();
    for word in written.split_whitespace() {
        let arg = |name: &str, shape| Arg {
            name: name.to_string(),
            shape,
        };
        let one = if let Some(option) = word.strip_prefix("--") {
            match option.split_once('=') {
                Some((name, _)) => arg(name, Shape::Option),
                None => arg(option, Shape::Switch),
            }
        } else if let Some(name) = inside(word, '<', '>') {
            match name.strip_suffix("...") {
                Some(name) => arg(name, Shape::Rest),
                None => arg(name, Shape::Needed),
            }
        } else if let Some(name) = inside(word, '[', ']') {
            match name.split_once('=') {
                Some((name, usual)) => arg(name, Shape::Optional(Some(usual.to_string()))),
                None => arg(name, Shape::Optional(None)),
            }
        } else {
            return Err(format!("`{word}` is no argument"));
        };
        if !word_like(&one.name) || all.iter().any(|other: &Arg| other.name == one.name) {
            return Err(format!("`{word}` has no name of its own"));
        }
        all.push(one);
    }
    Ok(all)
}

fn inside(word: &str, open: char, close: char) -> Option<&str> {
    word.strip_prefix(open)?.strip_suffix(close)
}

/// A name as commands and arguments have it.
pub fn word_like(name: &str) -> bool {
    (1..=32).contains(&name.len())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && name.as_bytes()[0].is_ascii_alphanumeric()
}

impl Table {
    /// Read an app package's table. It asks for nothing but its own app's
    /// part of the API (`prefix`), or its own window.
    pub fn of_package(text: &str, prefix: Option<&str>) -> Result<Self, String> {
        let table: Self = serde_json::from_str(text).map_err(|e| e.to_string())?;
        table.check()?;
        for command in &table.commands {
            let Some((_, path)) = command.route() else {
                continue;
            };
            let own = prefix.is_some_and(|prefix| {
                path == prefix
                    || path
                        .strip_prefix(prefix)
                        .is_some_and(|rest| rest.starts_with('/'))
            });
            if !own {
                return Err(format!(
                    "`{}` asks for {path}, which is not the app's own",
                    command.name
                ));
            }
        }
        Ok(table)
    }

    pub fn check(&self) -> Result<(), String> {
        if !word_like(&self.name) || self.about.is_empty() || self.about.len() > 120 {
            return Err("the table needs a name and a short `about`".into());
        }
        if self.commands.is_empty() || self.commands.len() > 60 {
            return Err("a table has 1 to 60 commands".into());
        }
        for (at, command) in self.commands.iter().enumerate() {
            let name = &command.name;
            let fault = |what: &str| Err(format!("`{name}` {what}"));
            if !word_like(name) || self.commands[..at].iter().any(|c| c.name == *name) {
                return fault("needs a name of its own");
            }
            if command.about.is_empty() || command.about.len() > 160 {
                return fault("needs a short `about`");
            }
            let args = args(&command.args).map_err(|e| format!("`{name}`: {e}"))?;
            let known = |arg: &str| args.iter().any(|one| one.name == arg);
            if command
                .names
                .keys()
                .chain(command.kinds.keys())
                .any(|arg| !known(arg))
            {
                return fault("names an argument it does not have");
            }
            match (&command.request, &command.window) {
                (Some(_), None) => {
                    let Some((_, path)) = command.route() else {
                        return fault("needs a request like `GET /api/files`");
                    };
                    if places(path).any(|place| !known(place)) {
                        return fault("has a place in its path that no argument fills");
                    }
                }
                (None, Some(method)) if crate::api::desktop_requests::method_name(method) => {}
                _ => return fault("does one thing: a request (`do`) or a `window` method"),
            }
        }
        Ok(())
    }

    pub fn command(&self, name: &str) -> Option<&Command> {
        self.commands.iter().find(|command| command.name == name)
    }

    /// One line a command: all of the app's help.
    pub fn help(&self) -> String {
        let mut text = format!("{}\n\n", self.about);
        for command in &self.commands {
            text.push_str(&format!(
                "rast {} {}{}{}  # {}\n",
                self.name,
                command.name,
                if command.args.is_empty() { "" } else { " " },
                command.args,
                command.about
            ));
        }
        text
    }
}

/// `{id}` in a path, by name.
fn places(path: &str) -> impl Iterator<Item = &str> {
    path.split('/').filter_map(|part| inside(part, '{', '}'))
}

impl Command {
    pub fn route(&self) -> Option<(&str, &str)> {
        let (method, path) = self.request.as_deref()?.split_once(' ')?;
        let known = matches!(method, "GET" | "POST" | "PUT" | "PATCH" | "DELETE");
        (known && path.starts_with("/api/")).then_some((method, path))
    }

    fn kind(&self, arg: &str) -> Kind {
        self.kinds.get(arg).copied().unwrap_or(match arg {
            "path" | "paths" | "folder" => Kind::Path,
            _ => Kind::Text,
        })
    }
}

/// What a command comes down to.
#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    pub method: String,
    pub path: String,
    pub query: Vec<(String, String)>,
    pub body: Option<Value>,
}

/// Where a command was typed.
#[derive(Debug, Clone, Default)]
pub struct Place {
    /// The home folder in the workspace (`/home/alice`).
    pub home: String,
    pub cwd: String,
    /// What was piped in, for `-`.
    pub input: Option<Vec<u8>>,
}

impl Place {
    /// A file as RAST calls it: `/home/alice/a.txt` and, from that folder,
    /// `a.txt` are both `/a.txt`; `/shared/…` and `/server/…` are the same
    /// everywhere.
    pub fn file(&self, written: &str) -> String {
        let whole = if written.starts_with('/') {
            written.to_string()
        } else {
            let written = written.strip_prefix("~/").map_or_else(
                || match written {
                    "~" => self.home.clone(),
                    _ => format!("{}/{written}", self.cwd),
                },
                |rest| format!("{}/{rest}", self.home),
            );
            written
        };
        let mut parts: Vec<&str> = Vec::new();
        for part in whole.split('/') {
            match part {
                "" | "." => {}
                ".." => drop(parts.pop()),
                part => parts.push(part),
            }
        }
        let plain = format!("/{}", parts.join("/"));
        match plain.strip_prefix(&self.home) {
            Some("") => "/".to_string(),
            Some(rest) if rest.starts_with('/') && !self.home.is_empty() => rest.to_string(),
            _ => plain,
        }
    }

    fn input(&self) -> Result<String, String> {
        let bytes = self
            .input
            .as_ref()
            .ok_or("nothing was piped in for `-`")?
            .clone();
        String::from_utf8(bytes).map_err(|_| "what was piped in is not text".to_string())
    }

    fn value(&self, kind: Kind, name: &str, written: &str) -> Result<Value, String> {
        Ok(match kind {
            Kind::Path => Value::String(self.file(written)),
            Kind::Number => written
                .parse::<i64>()
                .map(Value::from)
                .map_err(|_| format!("<{name}> is a number, not `{written}`"))?,
            Kind::Json => {
                let text = match written {
                    "-" => self.input()?,
                    text => text.to_string(),
                };
                serde_json::from_str(&text).map_err(|e| format!("<{name}> is no JSON: {e}"))?
            }
            Kind::Input if written == "-" => Value::String(self.input()?),
            Kind::Text | Kind::Input => Value::String(written.to_string()),
        })
    }
}

impl Command {
    /// The arguments as typed, each under its name in the request.
    pub fn values(&self, typed: &[String], place: &Place) -> Result<Map<String, Value>, String> {
        let args = args(&self.args)?;
        let mut values = Map::new();
        let mut plain: Vec<&String> = Vec::new();
        let mut words = typed.iter();
        let mut options = true;
        while let Some(word) = words.next() {
            let Some(name) = word.strip_prefix("--").filter(|_| options) else {
                plain.push(word);
                continue;
            };
            if name.is_empty() {
                options = false;
                continue;
            }
            let (name, given) = match name.split_once('=') {
                Some((name, value)) => (name, Some(value.to_string())),
                None => (name, None),
            };
            let arg = args
                .iter()
                .find(|arg| arg.name == name && matches!(arg.shape, Shape::Switch | Shape::Option))
                .ok_or_else(|| format!("there is no --{name} here"))?;
            let value = if arg.shape == Shape::Switch {
                Value::Bool(true)
            } else {
                let given = match given {
                    Some(given) => given,
                    None => words
                        .next()
                        .ok_or_else(|| format!("--{name} needs a value"))?
                        .clone(),
                };
                place.value(self.kind(name), name, &given)?
            };
            values.insert(self.called(name), value);
        }
        let mut plain = plain.into_iter();
        for arg in &args {
            match &arg.shape {
                Shape::Switch | Shape::Option => {}
                Shape::Needed => {
                    let word = plain
                        .next()
                        .ok_or_else(|| format!("<{}> is missing", arg.name))?;
                    let value = place.value(self.kind(&arg.name), &arg.name, word)?;
                    values.insert(self.called(&arg.name), value);
                }
                Shape::Optional(usual) => {
                    let value = match (plain.next(), usual) {
                        (Some(word), _) => place.value(self.kind(&arg.name), &arg.name, word)?,
                        // As written: `/` is RAST's Home, wherever one is.
                        (None, Some(usual)) if self.kind(&arg.name) == Kind::Number => {
                            place.value(Kind::Number, &arg.name, usual)?
                        }
                        (None, Some(usual)) => Value::String(usual.clone()),
                        (None, None) => continue,
                    };
                    values.insert(self.called(&arg.name), value);
                }
                Shape::Rest => {
                    let all = plain
                        .by_ref()
                        .map(|word| place.value(self.kind(&arg.name), &arg.name, word))
                        .collect::<Result<Vec<_>, _>>()?;
                    if all.is_empty() {
                        return Err(format!("<{}> is missing", arg.name));
                    }
                    values.insert(self.called(&arg.name), Value::Array(all));
                }
            }
        }
        if let Some(word) = plain.next() {
            return Err(format!("`{word}` is one too many"));
        }
        for (name, value) in &self.set {
            values.insert(name.clone(), value.clone());
        }
        Ok(values)
    }

    fn called(&self, arg: &str) -> String {
        self.names
            .get(arg)
            .cloned()
            .unwrap_or_else(|| arg.to_string())
    }

    /// The request of a command with these values: those with a place in the
    /// path go there, the rest into the query of a read or a removal, or the
    /// body of a change.
    pub fn call(&self, mut values: Map<String, Value>) -> Result<Call, String> {
        let (method, path) = self.route().ok_or("this command asks for nothing")?;
        let mut filled = Vec::new();
        for part in path.split('/') {
            let Some(place) = inside(part, '{', '}') else {
                filled.push(part.to_string());
                continue;
            };
            let value = values
                .remove(&self.called(place))
                .ok_or_else(|| format!("<{place}> is missing"))?;
            filled.push(segment(&plain(&value))?);
        }
        let path = filled.join("/");
        let asks = matches!(method, "GET" | "DELETE");
        let mut query = Vec::new();
        if asks {
            for (name, value) in &values {
                match value {
                    Value::Array(all) => {
                        query.extend(all.iter().map(|one| (name.clone(), plain(one))));
                    }
                    value => query.push((name.clone(), plain(value))),
                }
            }
        }
        Ok(Call {
            method: method.to_string(),
            path,
            query,
            body: (!asks).then_some(Value::Object(values)),
        })
    }
}

/// A value as a part of a path.
fn segment(value: &str) -> Result<String, String> {
    if value.is_empty() || value == "." || value == ".." {
        return Err(format!("`{value}` names nothing"));
    }
    const KEPT: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
        .remove(b'-')
        .remove(b'.')
        .remove(b'_')
        .remove(b'~');
    if value.contains(['/', '\\', '%']) || value.chars().any(char::is_control) {
        return Err(format!("`{value}` is no name"));
    }
    Ok(percent_encoding::utf8_percent_encode(value, KEPT).to_string())
}

/// A value as text.
pub fn plain(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        value => value.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn place() -> Place {
        Place {
            home: "/home/alice".into(),
            cwd: "/home/alice/work".into(),
            input: Some(b"piped in\n".to_vec()),
        }
    }
    fn words(line: &str) -> Vec<String> {
        line.split(' ')
            .filter(|w| !w.is_empty())
            .map(String::from)
            .collect()
    }
    fn command(value: Value) -> Command {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn a_file_has_one_name_in_the_workspace_and_in_rast() {
        let place = place();
        for (written, meant) in [
            ("a.txt", "/work/a.txt"),
            ("./b/../a.txt", "/work/a.txt"),
            ("/home/alice/a.txt", "/a.txt"),
            ("/home/alice", "/"),
            ("~", "/"),
            ("~/x", "/x"),
            ("..", "/"),
            ("/Documents", "/Documents"),
            ("/shared/team/x", "/shared/team/x"),
            ("/home/alicex/a", "/home/alicex/a"),
            // One cannot climb out of what the paths mean.
            ("../../../server/etc", "/server/etc"),
        ] {
            assert_eq!(place.file(written), meant, "{written}");
        }
    }

    #[test]
    fn arguments_go_where_the_request_has_them() {
        let list = command(json!({
            "name": "ls", "about": "x", "args": "[path=/] --page=<n>",
            "do": "GET /api/files", "kinds": {"page": "number"}
        }));
        let call = |typed: &str| list.call(list.values(&words(typed), &place())?);
        assert_eq!(
            call("").unwrap().query,
            [("path".to_string(), "/".to_string())]
        );
        assert_eq!(
            call("sub --page 2").unwrap().query,
            [
                ("page".to_string(), "2".to_string()),
                ("path".to_string(), "/work/sub".to_string())
            ]
        );
        assert!(call("--page two").unwrap_err().contains("number"));
        assert!(call("a b").unwrap_err().contains("too many"));
        assert!(call("--nope").unwrap_err().contains("--nope"));

        let copy = command(json!({
            "name": "cp", "about": "x", "args": "<paths...> --to=<folder>",
            "do": "POST /api/files/copy", "as": {"to": "destDir"},
            "kinds": {"to": "path"}, "set": {"onConflict": "fail"}
        }));
        let made = copy
            .call(
                copy.values(&words("a /shared/t/b --to=~/c"), &place())
                    .unwrap(),
            )
            .unwrap();
        assert_eq!(
            made.body.unwrap(),
            json!({"paths": ["/work/a", "/shared/t/b"], "destDir": "/c", "onConflict": "fail"})
        );
        assert!(copy
            .values(&words("--to x"), &place())
            .unwrap_err()
            .contains("<paths> is missing"));

        let restart = command(json!({
            "name": "restart", "about": "x", "args": "<name>",
            "do": "POST /api/docker/containers/{name}/restart"
        }));
        let made = |typed: &str| {
            restart
                .values(&words(typed), &place())
                .and_then(|values| restart.call(values))
                .map(|call| (call.path, call.body))
        };
        assert_eq!(made("web 1").unwrap_err(), "`1` is one too many");
        assert_eq!(
            made("web").unwrap(),
            (
                "/api/docker/containers/web/restart".to_string(),
                Some(json!({}))
            )
        );
    }

    #[test]
    fn a_name_in_a_path_stays_one_part_of_it() {
        let one = command(json!({
            "name": "x", "about": "x", "args": "<id>", "do": "DELETE /api/links/{id}"
        }));
        let path = |id: &str| {
            one.call(one.values(&[id.to_string()], &place()).unwrap())
                .map(|call| call.path)
        };
        assert_eq!(path("a b").unwrap(), "/api/links/a%20b");
        for bad in [
            "..",
            ".",
            "",
            "a/b",
            "../cli/asks",
            "%2e%2e",
            "a\\b",
            "a\nb",
        ] {
            assert!(path(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_package_offers_its_own_app_only() {
        let table = |request: &str| {
            json!({"name": "db", "about": "x", "commands":
                [{"name": "go", "about": "x", "do": request}]})
            .to_string()
        };
        assert!(Table::of_package(&table("GET /api/db/list"), Some("/api/db")).is_ok());
        for foreign in ["GET /api/files", "GET /api/dbx", "POST /api/cli/asks"] {
            assert!(Table::of_package(&table(foreign), Some("/api/db")).is_err());
        }
        assert!(Table::of_package(&table("GET /api/db/list"), None).is_err());
        // Faults are found when it is read, not when somebody types it.
        for wrong in [
            json!({"name": "a b", "about": "x", "commands": [{"name": "go", "about": "x", "window": "a.b"}]}),
            json!({"name": "a", "about": "x", "commands": []}),
            json!({"name": "a", "about": "x", "commands": [{"name": "go", "about": "x"}]}),
            json!({"name": "a", "about": "x", "commands": [{"name": "go", "about": "x", "do": "GET /api/a/{id}"}]}),
            json!({"name": "a", "about": "x", "commands": [{"name": "go", "about": "x", "window": "nodot"}]}),
            json!({"name": "a", "about": "x", "commands": [{"name": "go", "about": "x", "window": "a.b", "other": 1}]}),
        ] {
            assert!(
                Table::of_package(&wrong.to_string(), Some("/api/a")).is_err(),
                "{wrong}"
            );
        }
    }

    #[test]
    fn what_is_piped_in_stands_for_a_dash() {
        let write = command(json!({
            "name": "w", "about": "x", "args": "<path> <content>",
            "do": "POST /api/x", "kinds": {"content": "input"}
        }));
        let values = write.values(&words("a.txt -"), &place()).unwrap();
        assert_eq!(values["content"], "piped in\n");
        let mut dry = place();
        dry.input = None;
        assert!(write.values(&words("a.txt -"), &dry).is_err());
        // After `--` a word is a word.
        let values = write.values(&words("-- a.txt --x"), &place()).unwrap();
        assert_eq!(values["content"], "--x");
    }
}
