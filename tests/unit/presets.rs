// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;

#[test]
fn discovers_presets_with_precedence_and_rejects_duplicates() {
    let low = tempfile::tempdir().unwrap();
    let high = tempfile::tempdir().unwrap();
    std::fs::write(
        low.path().join("shared.toml"),
        "name = \"shared\"\ncommand = \"low\"\n",
    )
    .unwrap();
    std::fs::write(
        low.path().join("only_low.toml"),
        "name = \"only_low\"\ncommand = \"low-only\"\n",
    )
    .unwrap();
    std::fs::write(
        high.path().join("shared.toml"),
        "name = \"shared\"\ncommand = \"high\"\n",
    )
    .unwrap();

    let dirs = [low.path().to_path_buf(), high.path().to_path_buf()];
    let catalog = discover_presets(&dirs, "agent", |raw, _path| {
        #[derive(serde::Deserialize)]
        struct File {
            name: String,
            command: String,
        }
        let file: File = toml::from_str(raw)?;
        Ok((file.name, file.command))
    })
    .unwrap();
    // The higher-precedence directory replaces the same-named preset wholesale.
    assert_eq!(catalog["shared"], "high");
    assert_eq!(catalog["only_low"], "low-only");

    // Duplicate name within one directory is an error.
    let dup = tempfile::tempdir().unwrap();
    std::fs::write(dup.path().join("a.toml"), "name = \"dup\"\n").unwrap();
    std::fs::write(dup.path().join("b.toml"), "name = \"dup\"\n").unwrap();
    let err = discover_presets(&[dup.path().to_path_buf()], "agent", |raw, _path| {
        #[derive(serde::Deserialize)]
        struct File {
            name: String,
        }
        let file: File = toml::from_str(raw)?;
        Ok((file.name, ()))
    })
    .unwrap_err();
    assert!(format!("{err:#}").contains("Duplicate agent preset name 'dup'"));

    // Missing `name` field fails to parse.
    let no_name = tempfile::tempdir().unwrap();
    std::fs::write(no_name.path().join("x.toml"), "command = \"x\"\n").unwrap();
    assert!(discover_presets(&[no_name.path().to_path_buf()], "agent", |raw, _path| {
        #[derive(serde::Deserialize)]
        struct File {
            name: String,
        }
        let file: File = toml::from_str(raw)?;
        Ok((file.name, ()))
    })
    .is_err());

    // Invalid preset name is rejected.
    let bad_name = tempfile::tempdir().unwrap();
    std::fs::write(bad_name.path().join("x.toml"), "name = \"-bad\"\n").unwrap();
    assert!(discover_presets(&[bad_name.path().to_path_buf()], "agent", |raw, _path| {
        #[derive(serde::Deserialize)]
        struct File {
            name: String,
        }
        let file: File = toml::from_str(raw)?;
        Ok((file.name, ()))
    })
    .is_err());

    // Non-TOML files are ignored.
    let mixed = tempfile::tempdir().unwrap();
    std::fs::write(mixed.path().join("notes.txt"), "name = \"ignored\"\n").unwrap();
    std::fs::write(mixed.path().join("ok.toml"), "name = \"ok\"\n").unwrap();
    let catalog = discover_presets(&[mixed.path().to_path_buf()], "agent", |raw, _path| {
        #[derive(serde::Deserialize)]
        struct File {
            name: String,
        }
        let file: File = toml::from_str(raw)?;
        Ok((file.name, ()))
    })
    .unwrap();
    assert_eq!(catalog.len(), 1);
    assert!(catalog.contains_key("ok"));
}

#[test]
fn default_preset_dirs_orders_system_before_user() {
    let dirs = default_preset_dirs("agents");
    assert_eq!(dirs[0], PathBuf::from("/usr/share/devacp/agents"));
    if let Some(user) = dirs.get(1) {
        assert!(user.ends_with(".config/devacp/agents") || user.ends_with("devacp/agents"));
    }
}