//! Resolve guest FileChooser services from portals.conf and installed .portal files.

use std::{collections::BTreeMap, env, fs, path::PathBuf};

const CHOOSER: &str = "org.freedesktop.impl.portal.FileChooser";

fn roots(home: &str, fallback: &str, dirs: &str, defaults: &str, system: &str) -> Vec<PathBuf> {
    let user = env::var_os(home)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| env::home_dir().map(|p| p.join(fallback)));
    let paths = env::var_os(dirs)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| defaults.into());
    let mut roots: Vec<_> = user
        .into_iter()
        .chain(env::split_paths(&paths).filter(|p| p.is_absolute()))
        .collect();
    let system = PathBuf::from(system);
    if !roots.contains(&system) {
        roots.push(system);
    }
    roots
}

pub(super) fn candidates() -> Vec<String> {
    let mut config = roots(
        "XDG_CONFIG_HOME",
        ".config",
        "XDG_CONFIG_DIRS",
        "/etc/xdg",
        "/etc/xdg",
    );
    config.push("/etc".into());
    let data = roots(
        "XDG_DATA_HOME",
        ".local/share",
        "XDG_DATA_DIRS",
        "/usr/local/share:/usr/share",
        "/run/current-system/sw/share",
    );
    resolve(
        &config,
        &data,
        &env::var("XDG_CURRENT_DESKTOP").unwrap_or_default(),
    )
}

fn group<'a>(file: &'a str, section: &str) -> BTreeMap<&'a str, &'a str> {
    let mut active = false;
    let mut values = BTreeMap::new();
    for line in file.lines().map(str::trim) {
        if line.starts_with('[') {
            active = line == section;
        } else if active && let Some((key, value)) = line.split_once('=') {
            values.insert(key.trim(), value.trim());
        }
    }
    values
}

fn service(file: &str) -> Option<String> {
    let portal = group(file, "[portal]");
    let name = *portal.get("DBusName")?;
    if name.starts_with(':') || name.contains('\0') || dbus::strings::BusName::new(name).is_err() {
        return None;
    }
    portal
        .get("Interfaces")?
        .split(';')
        .any(|i| i.trim() == CHOOSER)
        .then(|| name.to_owned())
}

fn resolve(config: &[PathBuf], data: &[PathBuf], desktop: &str) -> Vec<String> {
    // Directory precedence beats desktop specificity. Only one file applies.
    let mut files: Vec<_> = desktop
        .split(':')
        .filter(|d| !d.is_empty() && !d.contains('/'))
        .map(|d| format!("{}-portals.conf", d.to_ascii_lowercase()))
        .collect();
    files.push("portals.conf".into());
    let file = config
        .iter()
        .chain(data)
        .find_map(|root| {
            let dir = root.join("xdg-desktop-portal");
            files
                .iter()
                .find_map(|name| fs::read_to_string(dir.join(name)).ok())
        })
        .unwrap_or_default();
    let preferred = group(&file, "[preferred]");
    let order = preferred
        .get(CHOOSER)
        .or_else(|| preferred.get("default"))
        .copied()
        .unwrap_or("*");

    let mut installed = BTreeMap::new();
    for root in data {
        let Ok(entries) = fs::read_dir(root.join("xdg-desktop-portal/portals")) else {
            continue;
        };
        for entry in entries.flatten() {
            let filename = entry.file_name();
            if let Some(id) = filename.to_str().and_then(|s| s.strip_suffix(".portal")) {
                installed.entry(id.to_owned()).or_insert_with(|| {
                    fs::read_to_string(entry.path())
                        .ok()
                        .and_then(|s| service(&s))
                });
            }
        }
    }
    let mut result = Vec::new();
    let mut add = |name: &String| {
        if !result.contains(name) {
            result.push(name.clone());
        }
    };
    for id in order.split(';').map(str::trim) {
        match id {
            "none" => break,
            "*" => installed.values().flatten().for_each(&mut add),
            _ => {
                if let Some(Some(name)) = installed.get(id) {
                    add(name);
                }
            }
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guest_preferences() {
        let temp = tempfile::tempdir().unwrap();
        let data = [temp.path().join("share")];
        let config = [temp.path().join("config")];
        let portals = data[0].join("xdg-desktop-portal/portals");
        let dir = config[0].join("xdg-desktop-portal");
        fs::create_dir_all(&portals).unwrap();
        fs::create_dir_all(&dir).unwrap();
        for (id, name) in [("gtk", "org.example.Z"), ("luciole", "org.example.A")] {
            fs::write(
                portals.join(format!("{id}.portal")),
                format!("[portal]\nDBusName={name}\nInterfaces=org.example.Other;{CHOOSER};"),
            )
            .unwrap();
        }
        fs::write(
            portals.join("other.portal"),
            format!("[portal]\nDBusName=org.example.Other\nInterfaces={CHOOSER}Extra;"),
        )
        .unwrap();
        let choose = || resolve(&config, &data, "Budgie:GNOME");
        assert_eq!(choose(), ["org.example.Z", "org.example.A"]);
        fs::write(
            data[0].join("xdg-desktop-portal/budgie-portals.conf"),
            "[preferred]\ndefault=none",
        )
        .unwrap();
        assert!(choose().is_empty());
        fs::write(dir.join("portals.conf"), "[preferred]\ndefault=gtk").unwrap();
        assert_eq!(choose(), ["org.example.Z"]);
        fs::write(
            dir.join("gnome-portals.conf"),
            format!("[preferred]\ndefault=gtk\n{CHOOSER}=missing;luciole;gtk;luciole;"),
        )
        .unwrap();
        assert_eq!(choose(), ["org.example.A", "org.example.Z"]);
        fs::write(
            dir.join("budgie-portals.conf"),
            format!("[preferred]\ndefault=*\n{CHOOSER}=none"),
        )
        .unwrap();
        assert!(choose().is_empty());
    }
}
