//! Labels and the choice of commands. Kept free of COM so a test can check
//! them without Explorer.
//!
//! Explorer is the only program that calls these outside the tests, so on
//! other systems the library looks unused.
#![cfg_attr(not(windows), allow(dead_code))]

use std::path::Path;

/// One line of the BoxIt submenu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Open,
    ExtractTo,
    ExtractHere,
    AddDialog,
    AddZip,
    Add7z,
    Email,
}

impl Action {
    /// Argument of `--shell`. None opens the window on the file.
    #[cfg(any(windows, test))]
    pub const fn flag(self) -> Option<&'static str> {
        match self {
            Self::Open => None,
            Self::ExtractTo => Some("extract-to"),
            Self::ExtractHere => Some("extract-here"),
            Self::AddDialog => Some("add-dialog"),
            Self::AddZip => Some("add-zip"),
            Self::Add7z => Some("add-7z"),
            Self::Email => Some("email"),
        }
    }

    const fn key(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::ExtractTo => "extractTo",
            Self::ExtractHere => "extractHere",
            Self::AddDialog => "addDialog",
            Self::AddZip => "addZip",
            Self::Add7z => "add7z",
            Self::Email => "email",
        }
    }

    /// The label from the same dictionary the window uses.
    pub fn title(self, language: &str) -> String {
        let value = serde_json::from_str::<serde_json::Value>(dictionary(language))
            .ok()
            .and_then(|dictionary| {
                dictionary
                    .get("shell")
                    .and_then(|shell| shell.get(self.key()))
                    .and_then(|text| text.as_str().map(str::to_owned))
            });
        value.unwrap_or_else(|| "BoxIt".to_owned())
    }
}

fn dictionary(language: &str) -> &'static str {
    match language {
        "ru" => include_str!("../../../src/i18n/ru.json"),
        "de" => include_str!("../../../src/i18n/de.json"),
        "es" => include_str!("../../../src/i18n/es.json"),
        "fr" => include_str!("../../../src/i18n/fr.json"),
        "pt" => include_str!("../../../src/i18n/pt.json"),
        "pl" => include_str!("../../../src/i18n/pl.json"),
        "tr" => include_str!("../../../src/i18n/tr.json"),
        "zh" => include_str!("../../../src/i18n/zh.json"),
        "ja" => include_str!("../../../src/i18n/ja.json"),
        "ko" => include_str!("../../../src/i18n/ko.json"),
        _ => include_str!("../../../src/i18n/en.json"),
    }
}

/// An archive can also be a source for a new archive.
const ARCHIVE: &[Action] = &[
    Action::Open,
    Action::ExtractTo,
    Action::ExtractHere,
    Action::AddDialog,
    Action::AddZip,
    Action::Add7z,
];

/// Shown for a file or a folder that is not an archive.
const PLAIN: &[Action] = &[
    Action::AddDialog,
    Action::AddZip,
    Action::Add7z,
    Action::Email,
];

/// Extensions of one segment, the same set `ArchiveFormat` publishes.
const EXTENSIONS: &[&str] = &[
    "zip", "zipx", "jar", "war", "ear", "apk", "ipa", "xpi", "epub", "7z", "tar", "gtar", "ustar",
    "tgz", "taz", "tbz2", "tbz", "tb2", "txz", "tzst", "tlz4", "gz", "gzip", "bz2", "bzip2", "xz",
    "zst", "zstd", "lz4", "rar", "cab", "iso", "ar", "a", "deb", "lib", "cpio", "lha", "lzh",
    "wim", "swm", "esd", "boxit",
];

/// Whether the file name is one of the archive types BoxIt opens.
pub fn is_archive(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let name = name.to_lowercase();
    EXTENSIONS.iter().any(|extension| {
        name.strip_suffix(extension)
            .is_some_and(|rest| rest.ends_with('.'))
    })
}

/// Commands for this selection. An empty selection is treated as an archive
/// so a menu built before the selection arrives still has the unpack lines.
pub fn actions_for(files: &[std::path::PathBuf]) -> &'static [Action] {
    if files.iter().all(|path| is_archive(path) && !path.is_dir()) {
        ARCHIVE
    } else {
        PLAIN
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extensions_match_the_formats() {
        let mut ours: Vec<&str> = EXTENSIONS.to_vec();
        ours.sort_unstable();
        ours.dedup();
        let mut formats: Vec<&str> = boxit_core::ArchiveFormat::ALL
            .into_iter()
            .flat_map(|format| format.extensions().iter().copied())
            .filter(|extension| !extension.contains('.'))
            .collect();
        formats.sort_unstable();
        formats.dedup();
        assert_eq!(ours, formats);
    }

    #[test]
    fn titles_and_flags_match_the_shell_commands() {
        let russian: serde_json::Value =
            serde_json::from_str(include_str!("../../../src/i18n/ru.json")).expect("ru");
        let english: serde_json::Value =
            serde_json::from_str(include_str!("../../../src/i18n/en.json")).expect("en");
        for (action, key, flag) in [
            (Action::Open, "open", None),
            (Action::ExtractTo, "extractTo", Some("extract-to")),
            (Action::ExtractHere, "extractHere", Some("extract-here")),
            (Action::AddDialog, "addDialog", Some("add-dialog")),
            (Action::AddZip, "addZip", Some("add-zip")),
            (Action::Add7z, "add7z", Some("add-7z")),
            (Action::Email, "email", Some("email")),
        ] {
            assert_eq!(action.flag(), flag);
            assert_eq!(action.key(), key);
            for (language, dictionary) in [("ru", &russian), ("en", &english)] {
                let title = dictionary["shell"][key].as_str().expect(key);
                assert_ne!(title.trim(), "");
                assert_eq!(action.title(language), title);
            }
        }
    }

    #[test]
    fn archives_offer_open_unpack_and_packing() {
        let expected = [
            Action::Open,
            Action::ExtractTo,
            Action::ExtractHere,
            Action::AddDialog,
            Action::AddZip,
            Action::Add7z,
        ];
        assert_eq!(actions_for(&[]), expected);
        assert_eq!(actions_for(&["a.RAR".into()]), expected);
        assert_eq!(actions_for(&["проект.BOXIT".into()]), expected);
        assert_eq!(
            actions_for(&["a.zip".into(), "notes.tar.gz".into()]),
            expected
        );
    }

    #[test]
    fn files_folders_and_mixed_selections_offer_packing_and_email() {
        let expected = [
            Action::AddDialog,
            Action::AddZip,
            Action::Add7z,
            Action::Email,
        ];
        assert_eq!(actions_for(&["notes.txt".into()]), expected);
        assert_eq!(actions_for(&[".".into()]), expected);
        assert_eq!(actions_for(&["a.7z".into(), "notes.txt".into()]), expected);
    }

    #[test]
    fn every_bundled_language_has_the_shell_titles() {
        for language in [
            "ru", "de", "es", "fr", "pt", "pl", "tr", "zh", "ja", "ko", "en", "xx",
        ] {
            for action in [
                Action::Open,
                Action::ExtractTo,
                Action::ExtractHere,
                Action::AddDialog,
                Action::AddZip,
                Action::Add7z,
                Action::Email,
            ] {
                let title = action.title(language);
                assert!(!title.trim().is_empty(), "{language}/{action:?}");
                assert_ne!(title, action.key());
            }
            let open = Action::Open.title(language);
            let expected = if language == "xx" {
                Action::Open.title("en")
            } else {
                serde_json::from_str::<serde_json::Value>(dictionary(language)).unwrap()["shell"]
                    ["open"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            };
            assert_eq!(open, expected, "{language}");
        }
        assert!(!is_archive(Path::new("notes.txt")));
        assert!(is_archive(Path::new("архив.boxit")));
    }
}
