// shutdown.exe lists the registered reasons for this machine, including custom codes.
use std::{collections::BTreeMap, sync::OnceLock};
type Choices = BTreeMap<String, String>;
pub fn choices() -> &'static Choices {
    static LIST: OnceLock<Choices> = OnceLock::new();
    LIST.get_or_init(|| {
        #[cfg(windows)]
        if let Some(root) = std::env::var_os("SystemRoot") {
            use std::os::windows::process::CommandExt;
            if let Ok(out) = std::process::Command::new(
                std::path::PathBuf::from(root).join("System32/shutdown.exe"),
            )
            .creation_flags(0x08000000)
            .arg("/?")
            .output()
            {
                return parse(&String::from_utf8_lossy(&out.stdout));
            }
        }
        Choices::new()
    })
}

#[cfg(any(windows, test))]
fn parse(help: &str) -> Choices {
    let mut options = Choices::new();
    for line in help.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        let Some(i) = fields.iter().position(|s| s.parse::<u16>().is_ok()) else {
            continue;
        };
        if i > 4 || fields.len() < i + 3 || fields[i + 1].parse::<u16>().is_err() {
            continue;
        }
        let flags = fields[..i].join("");
        if flags.chars().any(|c| !"EPUC".contains(c)) {
            continue;
        }
        let code = format!("{}:{}", fields[i], fields[i + 1]);
        let title = fields[i + 2..].join(" ");
        // E and U describe event tracker context. Only C selects a
        // user-defined reason. Expected/unexpected rows can share a code.
        let prefix = match (flags.contains('C'), flags.contains('P')) {
            (true, true) => "pu:",
            (true, false) => "u:",
            (false, true) => "p:",
            (false, false) => "",
        };
        options.insert(format!("{prefix}{code}"), title);
    }
    options
}

#[test]
fn registered_reasons() {
    let list = parse(
        "U 0 0 Other (Unplanned)
E 0 0 Other (Unplanned)
E P 0 0 Other (Planned)
U 6 11 Power Failure: Cord Unplugged
E P 4 2 Application: Installation (Planned)
  2 17 Hot fix (Unplanned)
P 2 4 Upgrade
C 64 1 Custom",
    );
    assert_eq!(list.len(), 7);
    assert_eq!(list["0:0"], "Other (Unplanned)");
    for key in ["p:0:0", "6:11", "p:4:2", "2:17", "p:2:4", "u:64:1"] {
        assert!(list.contains_key(key));
    }
}
