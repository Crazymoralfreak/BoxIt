use std::fs;
use std::io::Cursor;
use std::path::Path;

use boxit_codecs::OpenOptions;
use boxit_core::{
    ArchiveFormat, CreateOptions, Entry, EntryKind, EntryMeta, Level, OpContext, Password,
};
use tempfile::TempDir;

use super::{compare, convert, estimate, find, name_matches, ConvertRequest};
use crate::archive::Archive;
use crate::create::{create, CreateRequest, Layout};
use crate::testing::plant;

fn packed(root: &Path, name: &str, format: ArchiveFormat) -> std::path::PathBuf {
    let folder = root.join(format!("src-{name}"));
    plant(
        &folder,
        &[
            ("docs/left.txt", "left"),
            ("docs/right.txt", "right"),
            ("note.txt", "a note"),
        ],
    );
    let destination = root.join(name);
    create(
        &CreateRequest {
            sources: vec![folder],
            destination: destination.clone(),
            options: CreateOptions {
                level: Level::Store,
                ..CreateOptions::new(format)
            },
            overwrite: false,
            layout: Layout::Whole,
        },
        &OpContext::silent(),
    )
    .unwrap();
    destination
}

fn listed(path: &Path) -> Vec<Entry> {
    Archive::open(path, OpenOptions::default())
        .unwrap()
        .entries(&OpContext::silent())
        .unwrap()
}

#[test]
fn an_archive_is_converted_without_a_folder_of_files() {
    let root = TempDir::new().unwrap();
    let zip = packed(root.path(), "notes.zip", ArchiveFormat::Zip);
    let seven = root.path().join("notes.7z");
    let created = convert(
        &ConvertRequest {
            source: zip,
            destination: seven.clone(),
            options: CreateOptions {
                level: Level::Store,
                ..CreateOptions::new(ArchiveFormat::SevenZ)
            },
            overwrite: false,
        },
        OpenOptions::default(),
        &OpContext::silent(),
    )
    .unwrap();
    assert_eq!(created.files, 3);
    let names: Vec<_> = listed(&seven)
        .into_iter()
        .map(|entry| entry.meta.path)
        .filter(|path| !path.ends_with('/'))
        .collect();
    assert!(
        names.iter().any(|name| name.ends_with("note.txt")),
        "{names:?}"
    );
    // The conversion did not leave a folder of unpacked files beside the archive.
    assert!(fs::read_dir(root.path()).unwrap().all(|entry| {
        let path = entry.unwrap().path();
        path.is_file()
            || path
                .file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("src-"))
    }));
}

#[test]
fn two_archives_are_compared_by_name_size_and_crc() {
    let root = TempDir::new().unwrap();
    let left = listed(&packed(root.path(), "a.zip", ArchiveFormat::Zip));
    let mut right = left.clone();
    right.retain(|entry| !entry.meta.path.ends_with("note.txt"));
    let compared = compare(&left, &right);
    assert!(compared
        .only_left
        .iter()
        .any(|path| path.ends_with("note.txt")));
    assert_eq!(compared.only_right, Vec::<String>::new());
    assert_eq!(compared.different, Vec::<super::Different>::new());
    assert!(name_matches("Docs/Left.TXT", "*.txt"));
    assert!(name_matches("note.txt", "re:^note"));
    assert!(name_matches("note.txt", "NOTE"));
    let found = find(&left, "*.txt").unwrap();
    assert!(found.len() >= 3);
    assert_eq!(find(&left, "re:(").unwrap_err().code, "badPattern");
}

#[test]
fn convert_refuses_same_path_unwritable_format_and_empty_archives() {
    let root = TempDir::new().unwrap();
    let zip = packed(root.path(), "notes.zip", ArchiveFormat::Zip);
    let error = convert(
        &ConvertRequest {
            source: zip.clone(),
            destination: zip.clone(),
            options: CreateOptions::new(ArchiveFormat::SevenZ),
            overwrite: false,
        },
        OpenOptions::default(),
        &OpContext::silent(),
    )
    .unwrap_err();
    assert_eq!(error.code, "sameAsSource");

    let error = convert(
        &ConvertRequest {
            source: zip.clone(),
            destination: root.path().join("out.rar"),
            options: CreateOptions::new(ArchiveFormat::Rar),
            overwrite: false,
        },
        OpenOptions::default(),
        &OpContext::silent(),
    )
    .unwrap_err();
    assert_eq!(error.code, "cannotCreate");

    // Overwrite an existing destination.
    let seven = root.path().join("notes.7z");
    fs::write(&seven, b"old").unwrap();
    let created = convert(
        &ConvertRequest {
            source: zip,
            destination: seven.clone(),
            options: CreateOptions {
                level: Level::Store,
                ..CreateOptions::new(ArchiveFormat::SevenZ)
            },
            overwrite: true,
        },
        OpenOptions::default(),
        &OpContext::silent(),
    )
    .unwrap();
    assert_eq!(created.files, 3);
    assert!(fs::metadata(&seven).unwrap().len() > 3);
}

#[test]
fn convert_refuses_a_wrong_password() {
    let root = TempDir::new().unwrap();
    let folder = root.path().join("secret");
    plant(&folder, &[("note.txt", "secret text")]);
    let zip = root.path().join("secret.zip");
    create(
        &CreateRequest {
            sources: vec![folder],
            destination: zip.clone(),
            options: CreateOptions {
                password: Some(Password::from("secret")),
                level: Level::Store,
                ..CreateOptions::new(ArchiveFormat::Zip)
            },
            overwrite: false,
            layout: Layout::Whole,
        },
        &OpContext::silent(),
    )
    .unwrap();
    let error = convert(
        &ConvertRequest {
            source: zip,
            destination: root.path().join("secret.7z"),
            options: CreateOptions::new(ArchiveFormat::SevenZ),
            overwrite: false,
        },
        OpenOptions {
            password: Some(Password::from("wrong")),
            ..OpenOptions::default()
        },
        &OpContext::silent(),
    )
    .unwrap_err();
    assert_eq!(error.code, "wrongPassword");
}

#[test]
fn a_sample_estimates_the_whole_set() {
    let root = TempDir::new().unwrap();
    let folder = root.path().join("docs");
    plant(
        &folder,
        &[
            ("a.txt", "alpha alpha alpha"),
            ("b.txt", "beta beta beta beta"),
        ],
    );
    let estimate = estimate(
        &[folder],
        &CreateOptions::new(ArchiveFormat::Zip),
        &OpContext::silent(),
    )
    .unwrap();
    assert!(estimate.sample_bytes > 0);
    assert!(estimate.packed > 0);
    assert!(estimate.low <= estimate.packed && estimate.packed <= estimate.high);
}

#[test]
fn comparison_names_a_difference_and_what_is_only_on_the_right() {
    let root = TempDir::new().unwrap();
    let left = listed(&packed(root.path(), "a.zip", ArchiveFormat::Zip));
    let mut right = left.clone();
    let note = right
        .iter_mut()
        .find(|entry| entry.meta.path.ends_with("note.txt"))
        .unwrap();
    note.meta.size = Some(99);
    note.crc32 = Some(1);
    right.push(Entry {
        index: 99,
        meta: EntryMeta::file("extra.txt", 3),
        ..Entry::default()
    });
    let compared = compare(&left, &right);
    assert!(compared
        .different
        .iter()
        .any(|item| item.path.ends_with("note.txt")));
    assert_eq!(compared.only_right, ["extra.txt"]);
    assert!(name_matches("note.txt", ""));
    assert!(!name_matches("note.txt", "re:["));
    assert_eq!(find(&left, "").unwrap().len(), left.len());
    assert_eq!(find(&left, "re:[").unwrap_err().code, "badPattern");
    assert_eq!(find(&left, "*[").unwrap_err().code, "badPattern");
}

#[test]
fn an_empty_set_and_a_small_sample_of_a_large_one_are_estimated() {
    let root = TempDir::new().unwrap();
    let empty = root.path().join("empty");
    fs::create_dir(&empty).unwrap();
    fs::write(empty.join("zero.txt"), b"").unwrap();
    assert_eq!(
        estimate(
            &[empty],
            &CreateOptions::new(ArchiveFormat::Zip),
            &OpContext::silent(),
        )
        .unwrap_err()
        .code,
        "nothingToAdd"
    );

    let folder = root.path().join("docs");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("a.txt"), vec![1; 100]).unwrap();
    fs::write(folder.join("b.bin"), vec![2; 5 * 1024 * 1024]).unwrap();
    let estimate = estimate(
        &[folder],
        &CreateOptions {
            level: Level::Store,
            ..CreateOptions::new(ArchiveFormat::Zip)
        },
        &OpContext::silent(),
    )
    .unwrap();
    assert!(estimate.sample_bytes < estimate.total_bytes);
    assert!(estimate.sample_bytes * 5 < estimate.total_bytes);
    assert!(estimate.low <= estimate.packed && estimate.packed <= estimate.high);
}

#[test]
fn a_link_is_converted_without_being_read_as_a_file() {
    let root = TempDir::new().unwrap();
    let folder = root.path().join("src");
    plant(&folder, &[("note.txt", "a note")]);
    if crate::fsx::symlink("note.txt", &folder.join("link.txt"), false).is_err() {
        let linked = folder.join("linked");
        fs::create_dir(&linked).unwrap();
        if !crate::fsx::plant_test_link(&linked, &folder.join("link"), true) {
            return;
        }
    }
    let source = root.path().join("notes.tar");
    create(
        &CreateRequest {
            sources: vec![folder],
            destination: source.clone(),
            options: CreateOptions {
                level: Level::Store,
                ..CreateOptions::new(ArchiveFormat::Tar)
            },
            overwrite: false,
            layout: Layout::Whole,
        },
        &OpContext::silent(),
    )
    .unwrap();
    assert!(listed(&source)
        .iter()
        .any(|entry| entry.meta.kind == EntryKind::Symlink));
    let destination = root.path().join("notes.zip");
    let created = convert(
        &ConvertRequest {
            source,
            destination,
            options: CreateOptions {
                level: Level::Store,
                ..CreateOptions::new(ArchiveFormat::Zip)
            },
            overwrite: false,
        },
        OpenOptions::default(),
        &OpContext::silent(),
    )
    .unwrap();
    assert!(created.files >= 1);
}

#[test]
fn an_empty_archive_and_a_tar_of_links_are_converted() {
    let root = TempDir::new().unwrap();
    let zip = root.path().join("empty.zip");
    // An empty ZIP: the end-of-central-directory record and nothing else.
    let mut empty = b"PK\x05\x06".to_vec();
    empty.extend([0; 18]);
    fs::write(&zip, empty).unwrap();
    let error = convert(
        &ConvertRequest {
            source: zip,
            destination: root.path().join("empty.7z"),
            options: CreateOptions::new(ArchiveFormat::SevenZ),
            overwrite: false,
        },
        OpenOptions::default(),
        &OpContext::silent(),
    )
    .unwrap_err();
    assert_eq!(error.code, "nothingToAdd");

    let source = root.path().join("links.tar");
    let mut packed = Cursor::new(Vec::new());
    {
        let options = CreateOptions {
            level: Level::Store,
            ..CreateOptions::new(ArchiveFormat::Tar)
        };
        let mut writer =
            boxit_codecs::create(&mut packed, &options, boxit_core::Budget::default()).unwrap();
        writer
            .add(
                &EntryMeta::file("note.txt", 6),
                &mut &b"a note"[..],
                &OpContext::silent(),
            )
            .unwrap();
        writer
            .add(
                &EntryMeta::symlink("link.txt", "note.txt"),
                &mut &[][..],
                &OpContext::silent(),
            )
            .unwrap();
        writer.finish().unwrap();
    }
    fs::write(&source, packed.into_inner()).unwrap();
    let destination = root.path().join("links.zip");
    let created = convert(
        &ConvertRequest {
            source,
            destination: destination.clone(),
            options: CreateOptions {
                level: Level::Store,
                ..CreateOptions::new(ArchiveFormat::Zip)
            },
            overwrite: false,
        },
        OpenOptions::default(),
        &OpContext::silent(),
    )
    .unwrap();
    assert!(created.files >= 1);
    assert!(listed(&destination)
        .iter()
        .any(|entry| entry.meta.path.ends_with("note.txt")));
}

#[test]
fn folders_alone_are_not_enough_to_estimate() {
    let root = TempDir::new().unwrap();
    let folder = root.path().join("only-folder");
    fs::create_dir(&folder).unwrap();
    fs::create_dir(folder.join("nested")).unwrap();
    assert_eq!(
        estimate(
            &[folder],
            &CreateOptions::new(ArchiveFormat::Zip),
            &OpContext::silent(),
        )
        .unwrap_err()
        .code,
        "nothingToAdd"
    );
}
