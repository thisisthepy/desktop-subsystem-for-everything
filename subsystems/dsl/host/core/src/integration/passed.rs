//! The variables of the host's that `dsl shell` gives to a shell: those that the user names in `WSLENV`, by the rules
//! that WSL has for it. What the shell's programs pass back to programs of Windows is `dsl-run`'s.

use dsl_integration_protocol::Variable;

/// The variable that names them, with a colon between the names.
pub const CHOSEN: &str = "WSLENV";

/// The most bytes of all of them, which leaves room for the rest of the message.
const MOST: usize = 1 << 20;

/// What a shell gets, and a line for each that it does not get although it was named. `value_of` gives a variable of
/// the host's, and `guest` the place in the distribution of a path of the host's. After a name come letters: with `/p`
/// the value is a path, with `/l` a list of them, and `/w` names one that is passed only to programs of Windows.
pub fn passed(
    value_of: impl Fn(&str) -> Option<String>,
    guest: impl Fn(&str) -> Result<String, String>,
) -> (Vec<Variable>, Vec<String>) {
    let (mut passed, mut wrong) = (Vec::<Variable>::new(), Vec::new());
    let Some(chosen) = value_of(CHOSEN).filter(|chosen| !chosen.is_empty()) else {
        return (passed, wrong);
    };
    let mut room = MOST.saturating_sub(chosen.len());
    for one in chosen.split(':') {
        let (name, letters) = one.split_once('/').unwrap_or((one, ""));
        let has = |letter: char| letters.contains(letter);
        let is_name = !name.is_empty() && !name.contains(['=', '\0']);
        if !is_name || has('w') || name == CHOSEN || passed.iter().any(|known| known.name == name) {
            continue;
        }
        let Some(value) = value_of(name) else {
            continue;
        };
        let paths: Vec<&str> = if has('l') {
            let between = if cfg!(windows) { ';' } else { ':' };
            value
                .split(between)
                .filter(|path| !path.is_empty())
                .collect()
        } else if has('p') && !value.is_empty() {
            vec![&value]
        } else {
            Vec::new()
        };
        let mut places = Vec::new();
        for path in &paths {
            match guest(path) {
                Ok(place) => places.push(place),
                Err(why) => wrong.push(format!("{name} is passed without {path}: {why}")),
            }
        }
        if !paths.is_empty() && places.is_empty() {
            continue;
        }
        let size = name.len() + value.len() + places.iter().map(String::len).sum::<usize>();
        let Some(left) = room.checked_sub(size) else {
            wrong.push(format!("{name} is not passed: it is too long"));
            continue;
        };
        room = left;
        passed.push(Variable {
            name: name.to_owned(),
            value,
            places,
        });
    }
    // The shell's own programs pass them on by it.
    passed.push(Variable {
        name: CHOSEN.to_owned(),
        value: chosen,
        places: Vec::new(),
    });
    (passed, wrong)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn l_fr25_only_the_variables_that_are_named_are_passed_each_by_its_letters() {
        let list = if cfg!(windows) {
            r"C:\a;Z:\b;C:\c"
        } else {
            "C-a:Z-b:C-c"
        };
        let value_of = |name: &str| {
            let value = match name {
                CHOSEN => "PLAIN:DIR/p:LIST/l:FORTH/u:BACK/w:BOTH/pu:GONE/p:MISSING::PLAIN/p:=x",
                "PLAIN" => r"C:\x",
                "DIR" | "BOTH" => r"C:\x y",
                "LIST" => list,
                "GONE" => r"Z:\x",
                "FORTH" | "BACK" | "SECRET" => "word",
                _ => return None,
            };
            Some(value.to_owned())
        };
        let guest = |path: &str| match path.strip_prefix('C') {
            Some(rest) => Ok(format!("/mnt/c{}", rest[1..].replace(['\\', '-'], "/"))),
            None => Err("nobody sees it".to_owned()),
        };
        let (passed, wrong) = passed(value_of, guest);
        let is: Vec<(&str, Vec<&str>)> = (passed.iter())
            .map(|one| {
                (
                    one.name.as_str(),
                    one.places.iter().map(String::as_str).collect(),
                )
            })
            .collect();
        let of_list = if cfg!(windows) {
            vec!["/mnt/c/a", "/mnt/c/c"]
        } else {
            vec!["/mnt/ca", "/mnt/cc"]
        };
        assert_eq!(
            is,
            [
                ("PLAIN", vec![]),
                ("DIR", vec!["/mnt/c/x y"]),
                ("LIST", of_list),
                ("FORTH", vec![]),
                ("BOTH", vec!["/mnt/c/x y"]),
                (CHOSEN, vec![]),
            ]
        );
        assert_eq!(passed[0].value, r"C:\x");
        assert_eq!(wrong.len(), 2, "{wrong:?}");
        let (none, _) = super::passed(|_| None, guest);
        assert!(none.is_empty());
    }
}
