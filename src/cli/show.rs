//! An answer as short text: tab-separated columns, no JSON unless asked for.
//! AI programs pay for every character they read, people like it as well.

use serde_json::Value;

use super::table::{plain, Show};

/// The most rows and characters of one answer; the rest is named, not shown.
const ROWS: usize = 200;
const LIMIT: usize = 60_000;

/// What the person or program reads.
pub fn show(how: &Show, answer: &Value) -> String {
    let text = if let Some(field) = &how.text {
        find(answer, field).map(plain).unwrap_or_default()
    } else if let Some(rows) = how.rows.as_deref() {
        let list = if rows == "." {
            answer.as_array()
        } else {
            find(answer, rows).and_then(Value::as_array)
        };
        table(&how.columns, list.map_or(&[], Vec::as_slice), answer)
    } else if !how.columns.is_empty() {
        how.columns
            .iter()
            .filter_map(|column| {
                let (field, form) = split(column);
                let value = find(answer, field).filter(|value| !value.is_null())?;
                Some(format!("{field}\t{}\n", cell(value, form)))
            })
            .collect()
    } else if let Some(done) = &how.done {
        format!("{done}\n")
    } else {
        outline(answer, 0)
    };
    cut(text)
}

/// No more than anybody reads.
pub fn cut(mut text: String) -> String {
    if text.len() > LIMIT {
        let mut at = LIMIT;
        while !text.is_char_boundary(at) {
            at -= 1;
        }
        let left = text.len() - at;
        text.truncate(at);
        text.push_str(&format!("\n… {left} more bytes\n"));
    } else if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text
}

fn split(column: &str) -> (&str, &str) {
    column.split_once(':').unwrap_or((column, ""))
}

/// `a.b.0` in a value.
pub fn find<'a>(value: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.').try_fold(value, |value, part| match value {
        Value::Object(all) => all.get(part),
        Value::Array(all) => all.get(part.parse::<usize>().ok()?),
        _ => None,
    })
}

fn table(columns: &[String], rows: &[Value], answer: &Value) -> String {
    if rows.is_empty() {
        return "none\n".into();
    }
    let names: Vec<&str> = columns.iter().map(|column| split(column).0).collect();
    let mut text = format!("{}\n", names.join("\t"));
    for row in rows.iter().take(ROWS) {
        let cells: Vec<String> = columns
            .iter()
            .map(|column| {
                let (field, form) = split(column);
                find(row, field).map_or_else(String::new, |value| cell(value, form))
            })
            .collect();
        text.push_str(cells.join("\t").trim_end());
        text.push('\n');
    }
    let shown = rows.len().min(ROWS);
    let total = answer
        .get("total")
        .and_then(Value::as_u64)
        .and_then(|total| usize::try_from(total).ok())
        .unwrap_or(rows.len());
    if total > shown {
        text.push_str(&format!("… {shown} of {total}\n"));
    }
    text
}

/// One value on one line, in the form its column asks for.
fn cell(value: &Value, form: &str) -> String {
    match (form, value) {
        ("size", value) if value.is_number() => size(value.as_f64().unwrap_or(0.0)),
        ("time", value) if value.is_number() => time(value.as_i64().unwrap_or(0)),
        ("percent", value) if value.is_number() => {
            format!("{:.1}%", value.as_f64().unwrap_or(0.0))
        }
        (_, Value::Array(all)) => all.iter().map(plain).collect::<Vec<_>>().join(","),
        (_, value) => plain(value)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" "),
    }
}

fn size(bytes: f64) -> String {
    let mut left = bytes;
    for unit in ["B", "K", "M", "G", "T"] {
        if left.abs() < 1024.0 || unit == "T" {
            return if unit == "B" || left >= 100.0 {
                format!("{left:.0}{unit}")
            } else {
                format!("{left:.1}{unit}")
            };
        }
        left /= 1024.0;
    }
    String::new()
}

/// RAST's times are milliseconds, a few seconds.
fn time(at: i64) -> String {
    let millis = if at.abs() < 100_000_000_000 {
        at.saturating_mul(1000)
    } else {
        at
    };
    chrono::DateTime::from_timestamp_millis(millis).map_or_else(String::new, |time| {
        time.format("%Y-%m-%d %H:%MZ").to_string()
    })
}

/// Any answer without a form of its own: `name: value`, lists as `- …`.
fn outline(value: &Value, depth: usize) -> String {
    let pad = "  ".repeat(depth);
    let small = |value: &Value| !value.is_object() && !value.is_array();
    match value {
        Value::Object(all) if all.is_empty() => String::new(),
        Value::Object(all) => all
            .iter()
            .filter(|(_, value)| !value.is_null())
            .map(|(name, value)| match value {
                value if small(value) => format!("{pad}{name}: {}\n", plain(value)),
                Value::Array(list) if list.iter().all(small) => {
                    format!("{pad}{name}: {}\n", cell(value, ""))
                }
                value => format!("{pad}{name}:\n{}", outline(value, depth + 1)),
            })
            .collect(),
        Value::Array(all) => {
            let mut text: String = all
                .iter()
                .take(ROWS)
                .map(|one| {
                    if small(one) {
                        return format!("{pad}- {}\n", plain(one));
                    }
                    let inner = outline(one, depth + 1);
                    let rest = inner.get(pad.len() + 2..).unwrap_or(&inner);
                    format!("{pad}- {rest}")
                })
                .collect();
            if all.len() > ROWS {
                text.push_str(&format!("{pad}… {ROWS} of {}\n", all.len()));
            }
            text
        }
        value => format!("{pad}{}\n", plain(value)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn how(value: Value) -> Show {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn a_list_is_a_short_table() {
        let answer = json!({"total": 9, "items": [
            {"name": "a b.txt", "size": 1536, "modifiedAt": 1_767_225_600_000_i64, "tags": ["x", "y"]},
            {"name": "two\nlines", "size": 12, "modifiedAt": 1_767_225_600, "tags": []},
        ]});
        let shown = show(
            &how(
                json!({"rows": "items", "columns": ["name", "size:size", "modifiedAt:time", "tags"]}),
            ),
            &answer,
        );
        assert_eq!(
            shown,
            "name\tsize\tmodifiedAt\ttags\n\
             a b.txt\t1.5K\t2026-01-01 00:00Z\tx,y\n\
             two lines\t12B\t2026-01-01 00:00Z\n\
             … 2 of 9\n"
        );
        assert_eq!(
            show(
                &how(json!({"rows": "items", "columns": ["a"]})),
                &json!({"items": []})
            ),
            "none\n"
        );
    }

    #[test]
    fn text_comes_as_it_is_and_other_answers_as_an_outline() {
        assert_eq!(
            show(
                &how(json!({"text": "content"})),
                &json!({"content": "a\n\tb\n"})
            ),
            "a\n\tb\n"
        );
        assert_eq!(
            show(
                &Show::default(),
                &json!({"ok": true, "none": null, "list": [1, 2], "in": {"x": "y"}, "all": [{"p": 1, "q": 2}]})
            ),
            "all:\n  - p: 1\n    q: 2\nin:\n  x: y\nlist: 1,2\nok: true\n"
        );
    }

    #[test]
    fn a_long_answer_ends_with_what_is_left_out() {
        let long = "é".repeat(LIMIT);
        let shown = show(&how(json!({"text": "t"})), &json!({"t": long}));
        assert!(shown.len() < LIMIT + 40);
        assert!(
            shown.ends_with("more bytes\n"),
            "{}",
            &shown[shown.len() - 40..]
        );
    }
}
