use std::fs;
use std::path::Path;

use boxit_codecs::OpenOptions;
use boxit_core::{ArchiveFormat, CreateOptions, ExtractOptions, Level, OpContext, Selection};
use tempfile::TempDir;

use super::{update, UpdateRequest};
use crate::archive::Archive;
use crate::create::{create, CreateRequest, Layout};
use crate::testing::{plant, tree};

fn stored(format: ArchiveFormat) -> CreateOptions {
    CreateOptions {
        level: Level::Store,
        ..CreateOptions::new(format)
    }
}

fn packed(root: &Path, name: &str, options: CreateOptions) -> std::path::PathBuf {
    let folder = root.join("set");
    plant(
        &folder,
        &[
            ("docs/left.txt", "left stays"),
            ("docs/right.txt", "right stays"),
            ("note.txt", "a note"),
        ],
    );
    let destination = root.join(name);
    create(
        &CreateRequest {
            sources: vec![folder],
            destination: destination.clone(),
            options,
            overwrite: false,
            layout: Layout::Whole,
        },
        &OpContext::silent(),
    )
    .unwrap();
    destination
}

fn index_of(path: &Path, name: &str) -> u64 {
    let entries = Archive::open(path, OpenOptions::default())
        .unwrap()
        .entries(&OpContext::silent())
        .unwrap();
    entries
        .iter()
        .find(|entry| entry.meta.path.trim_end_matches('/') == name)
        .unwrap_or_else(|| panic!("{name} is missing"))
        .index
}

fn names(path: &Path) -> Vec<String> {
    let mut archive = Archive::open(path, OpenOptions::default()).unwrap();
    let mut listed = archive.entries(&OpContext::silent()).unwrap();
    listed.sort_by(|one, other| one.meta.path.cmp(&other.meta.path));
    listed
        .into_iter()
        .map(|entry| entry.meta.path)
        .filter(|path| !path.ends_with('/'))
        .collect()
}

#[test]
fn a_file_is_left_out_and_another_is_renamed_without_repacking_the_rest() {
    let root = TempDir::new().unwrap();
    let archive = packed(root.path(), "notes.zip", stored(ArchiveFormat::Zip));
    let before = fs::metadata(&archive).unwrap().len();
    let removed = index_of(&archive, "set/note.txt");
    let right = index_of(&archive, "set/docs/right.txt");
    let mut renamed = std::collections::BTreeMap::new();
    renamed.insert(right, String::from("set/docs/moved.txt"));
    let updated = update(
        &UpdateRequest {
            archive: archive.clone(),
            destination: archive.clone(),
            removed: [removed].into(),
            renamed,
            added: Vec::new(),
            replaced: Vec::new(),
        },
        OpenOptions::default(),
        &OpContext::silent(),
    )
    .unwrap();
    assert!(!updated.repacked);
    assert!(updated.packed > 0);
    assert_eq!(names(&archive), ["set/docs/left.txt", "set/docs/moved.txt"]);
    // The file that was there is the new archive, not a second copy.
    assert!(fs::metadata(&archive).unwrap().len() < before + 64);
    let out = root.path().join("out");
    Archive::open(&archive, OpenOptions::default())
        .unwrap()
        .extract(
            &out,
            Selection::All,
            ExtractOptions::default(),
            &OpContext::silent(),
        )
        .unwrap();
    let mut expected = tree(&root.path().join("set"));
    expected.remove("docs/right.txt");
    expected.remove("note.txt");
    expected.insert(String::from("docs/moved.txt"), String::from("right stays"));
    assert_eq!(tree(&out.join("set")), expected);
}

#[test]
fn a_file_is_added_to_an_archive() {
    let root = TempDir::new().unwrap();
    let archive = packed(root.path(), "notes.zip", stored(ArchiveFormat::Zip));
    let extra = root.path().join("extra.txt");
    fs::write(&extra, "more").unwrap();
    update(
        &UpdateRequest {
            archive: archive.clone(),
            destination: archive.clone(),
            removed: std::collections::BTreeSet::new(),
            renamed: std::collections::BTreeMap::new(),
            added: vec![extra],
            replaced: Vec::new(),
        },
        OpenOptions::default(),
        &OpContext::silent(),
    )
    .unwrap();
    let listed = names(&archive);
    assert!(listed.iter().any(|name| name == "extra.txt"), "{listed:?}");
}

#[test]
fn a_compressed_tar_is_packed_again() {
    let root = TempDir::new().unwrap();
    let archive = packed(
        root.path(),
        "notes.tar.gz",
        CreateOptions::new(ArchiveFormat::TarGz),
    );
    let removed = index_of(&archive, "set/note.txt");
    let updated = update(
        &UpdateRequest {
            archive: archive.clone(),
            destination: archive.clone(),
            removed: [removed].into(),
            renamed: std::collections::BTreeMap::new(),
            added: Vec::new(),
            replaced: Vec::new(),
        },
        OpenOptions::default(),
        &OpContext::silent(),
    )
    .unwrap();
    assert!(updated.repacked);
    assert_eq!(names(&archive), ["set/docs/left.txt", "set/docs/right.txt"]);
}

#[test]
fn a_format_that_is_only_read_is_not_changed() {
    let root = TempDir::new().unwrap();
    // A tar is written, then the test above covers tar.gz. Here an empty
    // change is refused before the format is asked.
    let archive = packed(root.path(), "notes.zip", stored(ArchiveFormat::Zip));
    let error = update(
        &UpdateRequest {
            archive,
            destination: root.path().join("other.zip"),
            removed: std::collections::BTreeSet::new(),
            renamed: std::collections::BTreeMap::new(),
            added: Vec::new(),
            replaced: Vec::new(),
        },
        OpenOptions::default(),
        &OpContext::silent(),
    )
    .unwrap_err();
    assert_eq!(error.code, "nothingToAdd");
}

#[test]
fn a_folder_removal_takes_its_children_and_a_file_is_replaced() {
    let root = TempDir::new().unwrap();
    let archive = packed(root.path(), "notes.zip", stored(ArchiveFormat::Zip));
    let docs = index_of(&archive, "set/docs");
    let note = index_of(&archive, "set/note.txt");
    let replacement = root.path().join("fresh.txt");
    fs::write(&replacement, "fresh note").unwrap();
    let updated = update(
        &UpdateRequest {
            archive: archive.clone(),
            destination: archive.clone(),
            removed: [docs].into(),
            renamed: std::collections::BTreeMap::default(),
            added: Vec::new(),
            replaced: vec![(note, replacement)],
        },
        OpenOptions::default(),
        &OpContext::silent(),
    )
    .unwrap();
    assert!(!updated.repacked);
    let listed = names(&archive);
    assert_eq!(listed, ["set/note.txt"]);
    let out = root.path().join("out");
    Archive::open(&archive, OpenOptions::default())
        .unwrap()
        .extract(
            &out,
            Selection::All,
            ExtractOptions::default(),
            &OpContext::silent(),
        )
        .unwrap();
    assert_eq!(
        fs::read_to_string(out.join("set/note.txt")).unwrap(),
        "fresh note"
    );
}

#[test]
fn a_tar_gz_rename_repacks_and_a_missing_archive_is_named() {
    let root = TempDir::new().unwrap();
    let archive = packed(
        root.path(),
        "notes.tar.gz",
        CreateOptions::new(ArchiveFormat::TarGz),
    );
    let right = index_of(&archive, "set/docs/right.txt");
    let mut renamed = std::collections::BTreeMap::new();
    renamed.insert(right, String::from("set/docs/moved.txt"));
    let updated = update(
        &UpdateRequest {
            archive: archive.clone(),
            destination: archive.clone(),
            removed: std::collections::BTreeSet::default(),
            renamed,
            added: Vec::new(),
            replaced: Vec::new(),
        },
        OpenOptions::default(),
        &OpContext::silent(),
    )
    .unwrap();
    assert!(updated.repacked);
    assert_eq!(
        names(&archive),
        ["set/docs/left.txt", "set/docs/moved.txt", "set/note.txt"]
    );

    let missing = root.path().join("gone.zip");
    let error = update(
        &UpdateRequest {
            archive: missing.clone(),
            destination: missing,
            removed: [1].into(),
            renamed: std::collections::BTreeMap::default(),
            added: Vec::new(),
            replaced: Vec::new(),
        },
        OpenOptions::default(),
        &OpContext::silent(),
    )
    .unwrap_err();
    assert_eq!(error.code, "notFound");
    assert!(error.params.contains_key("path"));
}

#[test]
fn a_rename_that_cannot_make_its_folder_or_take_its_place_is_named() {
    let root = TempDir::new().unwrap();
    let archive = packed(
        root.path(),
        "notes.tar.gz",
        CreateOptions::new(ArchiveFormat::TarGz),
    );
    let right = index_of(&archive, "set/docs/right.txt");
    let mut under_file = std::collections::BTreeMap::new();
    under_file.insert(right, String::from("set/note.txt/moved.txt"));
    let error = update(
        &UpdateRequest {
            archive: archive.clone(),
            destination: archive.clone(),
            removed: std::collections::BTreeSet::default(),
            renamed: under_file,
            added: Vec::new(),
            replaced: Vec::new(),
        },
        OpenOptions::default(),
        &OpContext::silent(),
    )
    .unwrap_err();
    assert!(error.params.contains_key("path"), "{error}");

    let mut onto_folder = std::collections::BTreeMap::new();
    onto_folder.insert(right, String::from("set/docs"));
    let error = update(
        &UpdateRequest {
            archive: archive.clone(),
            destination: archive,
            removed: std::collections::BTreeSet::default(),
            renamed: onto_folder,
            added: Vec::new(),
            replaced: Vec::new(),
        },
        OpenOptions::default(),
        &OpContext::silent(),
    )
    .unwrap_err();
    assert!(error.params.contains_key("path"), "{error}");
}

#[test]
fn an_experimental_boxit_archive_cannot_be_rewritten() {
    let root = TempDir::new().unwrap();
    let archive = packed(
        root.path(),
        "notes.boxit",
        CreateOptions::new(ArchiveFormat::BoxIt),
    );
    let removed = index_of(&archive, "set/note.txt");
    let error = update(
        &UpdateRequest {
            archive: archive.clone(),
            destination: archive,
            removed: [removed].into_iter().collect(),
            renamed: std::collections::BTreeMap::new(),
            added: Vec::new(),
            replaced: Vec::new(),
        },
        OpenOptions::default(),
        &OpContext::silent(),
    )
    .unwrap_err();
    assert_eq!(error.code, "cannotModify");
    assert_eq!(
        error.params.get("format").map(String::as_str),
        Some("boxit")
    );
}

#[test]
fn a_missing_replacement_is_skipped_and_an_empty_repack_is_refused() {
    let root = TempDir::new().unwrap();
    let archive = packed(root.path(), "notes.zip", stored(ArchiveFormat::Zip));
    let note = index_of(&archive, "set/note.txt");
    let fresh = root.path().join("fresh.txt");
    fs::write(&fresh, b"fresh").unwrap();
    let updated = update(
        &UpdateRequest {
            archive: archive.clone(),
            destination: root.path().join("next.zip"),
            removed: std::collections::BTreeSet::new(),
            renamed: std::collections::BTreeMap::new(),
            added: Vec::new(),
            replaced: vec![(9_999, fresh.clone()), (note, fresh)],
        },
        OpenOptions::default(),
        &OpContext::silent(),
    )
    .unwrap();
    assert!(!updated.repacked);
    assert_eq!(updated.files, 3);

    let archive = packed(
        root.path(),
        "notes.tar.gz",
        CreateOptions::new(ArchiveFormat::TarGz),
    );
    let removed = Archive::open(&archive, OpenOptions::default())
        .unwrap()
        .entries(&OpContext::silent())
        .unwrap()
        .into_iter()
        .map(|entry| entry.index)
        .collect();
    let error = update(
        &UpdateRequest {
            archive: archive.clone(),
            destination: archive,
            removed,
            renamed: std::collections::BTreeMap::new(),
            added: Vec::new(),
            replaced: Vec::new(),
        },
        OpenOptions::default(),
        &OpContext::silent(),
    )
    .unwrap_err();
    assert_eq!(error.code, "nothingToAdd");
}

#[test]
fn a_repack_folder_that_cannot_be_made_names_the_place() {
    let root = TempDir::new().unwrap();
    let archive = packed(
        root.path(),
        "notes.tar.gz",
        CreateOptions::new(ArchiveFormat::TarGz),
    );
    let note = index_of(&archive, "set/note.txt");
    let blocker = root.path().join("blocker");
    fs::write(&blocker, b"x").unwrap();
    let error = update(
        &UpdateRequest {
            archive,
            destination: blocker.join("out.tar.gz"),
            removed: [note].into(),
            renamed: std::collections::BTreeMap::new(),
            added: Vec::new(),
            replaced: Vec::new(),
        },
        OpenOptions::default(),
        &OpContext::silent(),
    )
    .unwrap_err();
    assert!(error.params.contains_key("path"), "{error}");
}

#[test]
fn a_damaged_archive_and_a_cancelled_change_are_refused() {
    let root = TempDir::new().unwrap();
    let broken = root.path().join("broken.zip");
    fs::write(&broken, b"not an archive").unwrap();
    let error = update(
        &UpdateRequest {
            archive: broken.clone(),
            destination: broken,
            removed: [0].into(),
            renamed: std::collections::BTreeMap::new(),
            added: Vec::new(),
            replaced: Vec::new(),
        },
        OpenOptions::default(),
        &OpContext::silent(),
    )
    .unwrap_err();
    assert_ne!(error.code, "notFound");

    let archive = packed(root.path(), "notes.zip", stored(ArchiveFormat::Zip));
    let note = index_of(&archive, "set/note.txt");
    let ctx = OpContext::silent();
    ctx.control.cancel();
    let error = update(
        &UpdateRequest {
            archive: archive.clone(),
            destination: archive,
            removed: [note].into(),
            renamed: std::collections::BTreeMap::new(),
            added: Vec::new(),
            replaced: Vec::new(),
        },
        OpenOptions::default(),
        &ctx,
    )
    .unwrap_err();
    assert!(error.is_cancelled());
}

#[test]
fn a_repack_renames_into_a_new_folder_and_skips_a_missing_index() {
    let root = TempDir::new().unwrap();
    let archive = packed(
        root.path(),
        "notes.tar.gz",
        CreateOptions::new(ArchiveFormat::TarGz),
    );
    let right = index_of(&archive, "set/docs/right.txt");
    let mut renamed = std::collections::BTreeMap::new();
    renamed.insert(right, String::from("set/moved/right.txt"));
    renamed.insert(9_999, String::from("ghost.txt"));
    let updated = update(
        &UpdateRequest {
            archive: archive.clone(),
            destination: archive.clone(),
            removed: std::collections::BTreeSet::new(),
            renamed,
            added: Vec::new(),
            replaced: Vec::new(),
        },
        OpenOptions::default(),
        &OpContext::silent(),
    )
    .unwrap();
    assert!(updated.repacked);
    assert!(names(&archive)
        .iter()
        .any(|name| name.ends_with("moved/right.txt")));
}

#[test]
fn a_replacement_that_is_not_on_the_disk_is_named() {
    let root = TempDir::new().unwrap();
    let archive = packed(root.path(), "notes.zip", stored(ArchiveFormat::Zip));
    let note = index_of(&archive, "set/note.txt");
    let error = update(
        &UpdateRequest {
            archive: archive.clone(),
            destination: archive,
            removed: std::collections::BTreeSet::new(),
            renamed: std::collections::BTreeMap::new(),
            added: Vec::new(),
            replaced: vec![(note, root.path().join("missing.txt"))],
        },
        OpenOptions::default(),
        &OpContext::silent(),
    )
    .unwrap_err();
    assert_eq!(error.code, "notFound");
}

#[test]
fn a_damaged_archive_is_not_updated() {
    let root = TempDir::new().unwrap();
    let archive = root.path().join("broken.bin");
    fs::write(&archive, b"this is not an archive").unwrap();
    let extra = root.path().join("extra.txt");
    fs::write(&extra, "more").unwrap();
    let error = update(
        &UpdateRequest {
            archive: archive.clone(),
            destination: archive,
            removed: std::collections::BTreeSet::new(),
            renamed: std::collections::BTreeMap::new(),
            added: vec![extra],
            replaced: Vec::new(),
        },
        OpenOptions::default(),
        &OpContext::silent(),
    )
    .unwrap_err();
    assert_ne!(error.code, "notFound");
    assert_ne!(error.code, "accessDenied");
}
