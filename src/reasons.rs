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
        if i > 3 || fields.len() < i + 3 || fields[i + 1].parse::<u16>().is_err() {
            continue;
        }
        let flags = fields[..i].join("");
        if flags.chars().any(|c| !"EPU".contains(c)) {
            continue;
        }
        let code = format!("{}:{}", fields[i], fields[i + 1]);
        let title = fields[i + 2..].join(" ");
        if flags.contains('P') {
            options.insert(format!("p:{code}"), format!("{title} · Planned"));
        }
        if flags.is_empty() || flags.contains('E') || flags.contains('U') {
            options.insert(
                if flags.contains('U') {
                    format!("u:{code}")
                } else {
                    code
                },
                format!("{title} · Unplanned"),
            );
        }
    }
    options
}

#[test]
fn registered_reasons() {
    let list = parse("E P 0 0 Other\n  6 11 Power supply\n P 2 4 Upgrade\n U 64 1 Custom");
    for key in ["0:0", "p:0:0", "6:11", "p:2:4", "u:64:1"] {
        assert!(list.contains_key(key));
    }
}
