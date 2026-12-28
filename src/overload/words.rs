//! What administrators are told, in plain words.

use super::types::{Culprit, Hold, Kind, Way};
use crate::alerts::rules::human_bytes;

/// `3,804`.
pub fn count(number: u64) -> String {
    let digits = number.to_string();
    let mut text = String::new();
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            text.push(',');
        }
        text.push(digit);
    }
    text
}

/// `node in Terminal`, or `shop` where the program is the service itself.
pub fn who(label: &str, culprit: Option<&Culprit>, apart: bool) -> String {
    match culprit {
        Some(culprit) if apart => format!("{} in {label}", culprit.name),
        _ => label.to_string(),
    }
}

/// The title and the text about a program that is held since a moment ago, or
/// was (`over`) while nobody could be told.
pub fn began(label: &str, hold: &Hold, total: u64, over: bool) -> (String, String) {
    let who = who(label, hold.culprit.as_ref(), hold.apart);
    const WHERE: &str = "Control Panel → Overload protection";
    let of = if total > 0 {
        format!(
            "{} of the server's {}",
            human_bytes(hold.used),
            human_bytes(total)
        )
    } else {
        human_bytes(hold.used)
    };
    let (title, text) = match (hold.kind, hold.way) {
        (Kind::Memory, Way::Paused) => (
            format!("RAST paused {who}"),
            format!(
                "It took {of} of memory and wanted more. The other programs go on as usual. \
                 End it or let it go on in {WHERE}."
            ),
        ),
        (Kind::Memory, _) if hold.apart => (
            format!("RAST limited the memory of {who}"),
            format!(
                "It took {of} and wanted more. It keeps what it has, so that the other \
                 programs go on as usual. End it or let it go on in {WHERE}."
            ),
        ),
        (Kind::Memory, _) => (
            format!("RAST limited the memory of {who}"),
            format!(
                "It took {of} and wanted more. It keeps what it has, so that the other \
                 programs go on as usual. Restarting it often helps: {WHERE}."
            ),
        ),
        (Kind::Disk, _) => (
            format!("RAST slowed {who} down"),
            format!(
                "It kept the disk busy while other programs waited for it. It gets faster \
                 again as soon as they are fine. More in {WHERE}."
            ),
        ),
        (Kind::Processor, _) => (
            format!("{who} lets other programs go first"),
            format!("It keeps the whole processor busy. More in {WHERE}."),
        ),
        (Kind::Processes, Way::Paused) => (
            format!("RAST paused {who}"),
            format!(
                "It had started {} processes and went on. The other programs go on as usual. \
                 End them or let them go on in {WHERE}.",
                count(
                    hold.culprit
                        .as_ref()
                        .map_or(hold.used, |c| c.processes.into())
                )
            ),
        ),
        (Kind::Processes, _) => (
            format!("RAST limited the processes of {who}"),
            format!(
                "It has {} and started more and more. It stays at that number, so that the \
                 other programs go on as usual. More in {WHERE}.",
                count(hold.used)
            ),
        ),
    };
    if over {
        return (title, format!("It is over by now. More in {WHERE}."));
    }
    (title, text)
}

/// The same for the person whose program it is, in their own `app`. The rest
/// is up to an administrator.
pub fn to_owner(app: &str, hold: &Hold, total: u64) -> (String, String) {
    let title = began(&format!("your {app}"), hold, total, false).0;
    let has = human_bytes(hold.used);
    let text = match (hold.kind, hold.way) {
        (Kind::Memory, Way::Paused) => format!(
            "It took {has} of memory and wanted more than the server has left. It goes on by \
             itself when there is room again. Ctrl+C ends it."
        ),
        (Kind::Memory, _) => format!(
            "It has {has} of memory. More is not left on the server: what needs less goes on \
             as usual."
        ),
        (Kind::Disk, _) => "It kept the disk busy while other programs waited for it. It gets \
                            faster again as soon as they are fine."
            .into(),
        (Kind::Processor, _) => "Other programs go first while the processor is busy.".into(),
        (Kind::Processes, _) => "It started more and more processes. An administrator can end \
                                 them or let them go on."
            .into(),
    };
    (title, text)
}

/// Memory is short, and several programs share it.
pub fn crowded(biggest: &[(String, u64)], total: u64) -> (String, String) {
    let names: Vec<String> = biggest
        .iter()
        .map(|(label, bytes)| format!("{label} ({})", human_bytes(*bytes)))
        .collect();
    let list = match names.as_slice() {
        [] => String::new(),
        [one] => format!(" The biggest is {one}."),
        [most @ .., last] => format!(" The biggest are {} and {last}.", most.join(", ")),
    };
    (
        "The server's memory is full".into(),
        format!(
            "Several programs share its {} and wait for each other.{list} \
             Ending one of them helps, or more memory.",
            human_bytes(total)
        ),
    )
}

/// The kernel ended a program at its limit.
pub fn killed(label: &str, hold: &Hold) -> (String, String) {
    (
        format!("{label} was ended at its memory limit"),
        format!(
            "It went on growing past {}. A service that is set up to restart is back by \
             itself. More in Control Panel → Overload protection.",
            human_bytes(hold.limit)
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hold(kind: Kind, way: Way) -> Hold {
        Hold {
            id: 1,
            path: "system.slice/rast-terminal.service".into(),
            kind,
            way,
            since: 0,
            culprit: Some(Culprit {
                name: "node".into(),
                pid: 1,
                processes: 3804,
            }),
            apart: true,
            used: 24_300_000_000,
            limit: 25_000_000_000,
            ending: false,
        }
    }

    #[test]
    fn big_numbers_have_commas() {
        assert_eq!(
            [count(7), count(999), count(3804), count(1_234_567)],
            ["7", "999", "3,804", "1,234,567"]
        );
    }

    #[test]
    fn a_program_and_a_service_are_told_apart() {
        let (title, text) = began(
            "Terminal",
            &hold(Kind::Memory, Way::Paused),
            33_000_000_000,
            false,
        );
        assert_eq!(title, "RAST paused node in Terminal");
        assert!(text.starts_with("It took 24.3 GB of the server's 33.0 GB of memory"));
        let alone = Hold {
            apart: false,
            ..hold(Kind::Memory, Way::Ceiling)
        };
        let (title, _) = began("shop", &alone, 33_000_000_000, false);
        assert_eq!(title, "RAST limited the memory of shop");
        let (_, text) = began("Terminal", &hold(Kind::Processes, Way::Paused), 0, false);
        assert!(text.contains("3,804 processes"), "{text}");
        for way in [Way::Slowed, Way::Yields, Way::Counted] {
            for kind in [Kind::Disk, Kind::Processor, Kind::Processes] {
                let (title, text) = began("shop", &hold(kind, way), 0, false);
                assert!(!title.is_empty() && text.ends_with('.'));
            }
        }
    }

    #[test]
    fn what_is_over_offers_nothing_to_do() {
        let paused = hold(Kind::Memory, Way::Paused);
        let (title, text) = began("Terminal", &paused, 33_000_000_000, true);
        assert_eq!(title, "RAST paused node in Terminal");
        assert!(text.starts_with("It is over by now."), "{text}");
    }

    #[test]
    fn the_person_at_the_program_hears_what_they_can_do() {
        let paused = hold(Kind::Memory, Way::Paused);
        let (title, text) = to_owner("Terminal", &paused, 33_000_000_000);
        assert_eq!(title, "RAST paused node in your Terminal");
        assert!(text.contains("Ctrl+C") && !text.contains("Control Panel"));
        let (title, _) = to_owner("VS Code", &hold(Kind::Disk, Way::Slowed), 0);
        assert_eq!(title, "RAST slowed node in your VS Code down");
    }

    #[test]
    fn a_full_memory_names_the_biggest() {
        let biggest = [
            ("mysql".to_string(), 8_200_000_000),
            ("shop".to_string(), 6_100_000_000),
            ("game".to_string(), 900_000_000),
        ];
        let (_, text) = crowded(&biggest, 16_000_000_000);
        assert!(
            text.contains("mysql (8.2 GB), shop (6.1 GB) and game (900 MB)"),
            "{text}"
        );
        assert!(crowded(&biggest[..1], 1).1.contains("The biggest is mysql"));
        assert!(!crowded(&[], 1).1.contains("biggest"));
    }
}
