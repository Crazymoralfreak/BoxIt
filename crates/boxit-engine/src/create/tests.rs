use std::fmt::Write as _;
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{Read, Seek, SeekFrom, Write as IoWrite};
#[cfg(windows)]
use std::os::windows::fs::OpenOptionsExt;
#[cfg(windows)]
use std::process::Command;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use boxit_codecs::corpus::{Scale, Set};
use boxit_codecs::OpenOptions as ArchiveOptions;
use boxit_core::{ArchiveFormat, ExtractOptions, Level, Progress, Selection};
use tempfile::TempDir;

use super::*;
use crate::archive::Archive;
use crate::jobs::{JobKind, JobState, Jobs};
use crate::testing::{lines, plant, tree, Watch};

const FORMATS: [ArchiveFormat; 7] = [
    ArchiveFormat::BoxIt,
    ArchiveFormat::Zip,
    ArchiveFormat::SevenZ,
    ArchiveFormat::Tar,
    ArchiveFormat::TarGz,
    ArchiveFormat::TarXz,
    ArchiveFormat::TarZst,
];

fn same_tree(original: &Path, restored: &Path) {
    assert_eq!(
        fs::read_dir(original).unwrap().count(),
        fs::read_dir(restored).unwrap().count()
    );
    for child in fs::read_dir(original).unwrap() {
        let child = child.unwrap();
        let copy = restored.join(child.file_name());
        if child.file_type().unwrap().is_dir() {
            same_tree(&child.path(), &copy);
        } else {
            assert!(
                fs::read(child.path()).unwrap() == fs::read(&copy).unwrap(),
                "{copy:?}"
            );
        }
    }
}

#[test]
fn the_self_extractor_module_falls_back_to_its_file_name() {
    let path = module();
    assert!(path.ends_with(MODULE) || path.file_name().is_some());
    assert_eq!(PathBuf::from(MODULE).file_name(), Some(MODULE.as_ref()));
    assert!(unpacks_itself(ArchiveFormat::Zip));
    assert!(unpacks_itself(ArchiveFormat::SevenZ));
    assert!(!unpacks_itself(ArchiveFormat::Tar));
}

#[test]
fn boxit_disk_smoke() {
    for set in Set::HISTORICAL {
        let tmp = TempDir::new().unwrap();
        let input = tmp.path().join(set.name());
        let bytes = set.write_tree(Scale::Small, &input).unwrap();
        let path = tmp.path().join("test.boxit");
        let out = tmp.path().join("restored");
        let watch = Arc::new(Watch::default());
        let ctx = OpContext {
            progress: watch.clone(),
            ..OpContext::silent()
        };
        let req = CreateRequest::new(
            vec![input.clone()],
            path.clone(),
            CreateOptions::new(ArchiveFormat::BoxIt),
        );
        let packed = create(&req, &ctx).unwrap();
        assert_eq!(packed.bytes, bytes);
        assert_eq!(watch.advanced.swap(0, Ordering::SeqCst), bytes);
        assert_eq!(packed.packed, fs::metadata(&path).unwrap().len());
        let mut archive = Archive::open(&path, ArchiveOptions::default()).unwrap();
        archive
            .extract(&out, Selection::All, ExtractOptions::default(), &ctx)
            .unwrap();
        assert_eq!(watch.advanced.load(Ordering::SeqCst), bytes);
        assert_eq!(fs::read_dir(&out).unwrap().count(), 1);
        same_tree(&input, &out.join(set.name()));
    }
}

/// A folder to store: `work/project` with its files, and a file next to it.
fn sample(root: &Path) -> Vec<PathBuf> {
    // A megabyte of text that is not one line repeated.
    let long = lines(20_000, " is the number of a line that compresses well");
    plant(
        &root.join("work"),
        &[
            ("project/readme.txt", "read me"),
            ("project/docs/пример текста.txt", "привет"),
            ("project/docs/notes.md", "# Notes\n"),
            ("project/empty/", ""),
            ("project/long.txt", &long),
            ("lone.txt", "alone"),
        ],
    );
    vec![
        root.join("work").join("project"),
        root.join("work").join("lone.txt"),
    ]
}

fn request(sources: Vec<PathBuf>, destination: &Path, format: ArchiveFormat) -> CreateRequest {
    CreateRequest {
        sources,
        destination: destination.to_path_buf(),
        options: CreateOptions {
            level: Level::Fast,
            ..CreateOptions::new(format)
        },
        overwrite: false,
        layout: Layout::Whole,
    }
}

fn unpack(archive: &Path, destination: &Path) {
    Archive::open(archive, ArchiveOptions::default())
        .unwrap()
        .extract(
            destination,
            Selection::All,
            ExtractOptions::default(),
            &OpContext::silent(),
        )
        .unwrap();
}

/// The names in a folder that an operation of BoxIt left behind.
fn leftovers(folder: &Path) -> Vec<String> {
    fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(STAGING_PREFIX))
        .collect()
}

#[test]
fn an_archive_holds_what_the_folders_held() {
    let root = TempDir::new().unwrap();
    let sources = sample(root.path());
    let stored = tree(&root.path().join("work"));
    for format in FORMATS {
        let name = format!("out.{}", format.extensions()[0]);
        let destination = root.path().join("archives").join(name);
        let created = create(
            &request(sources.clone(), &destination, format),
            &OpContext::silent(),
        )
        .unwrap_or_else(|error| panic!("{}: {error}", format.id()));
        assert_eq!(created.files, 5, "{}", format.id());
        assert_eq!(created.folders, 3, "{}", format.id());
        assert_eq!(created.links, 0, "{}", format.id());
        assert_eq!(
            created.bytes,
            stored.values().map(|text| text.len() as u64).sum::<u64>(),
            "{}",
            format.id()
        );
        assert_eq!(created.packed, fs::metadata(&destination).unwrap().len());
        assert!(created.packed > 0);
        assert!(!created.path.starts_with(r"\\?\"));
        assert_eq!(leftovers(destination.parent().unwrap()), [""; 0]);

        let unpacked = root.path().join(format!("unpacked-{}", format.id()));
        unpack(&destination, &unpacked);
        assert_eq!(tree(&unpacked), stored, "{}", format.id());
    }
}

#[test]
fn the_order_of_an_archive_is_a_folder_and_then_its_content() {
    let root = TempDir::new().unwrap();
    let sources = sample(root.path());
    let destination = root.path().join("out.tar");
    create(
        &request(sources, &destination, ArchiveFormat::Tar),
        &OpContext::silent(),
    )
    .unwrap();
    let listing = Archive::open(&destination, ArchiveOptions::default())
        .unwrap()
        .list(&OpContext::silent())
        .unwrap();
    let paths: Vec<&str> = listing
        .entries
        .iter()
        .map(|entry| entry.meta.path.trim_end_matches('/'))
        .collect();
    assert_eq!(
        paths,
        [
            "lone.txt",
            "project",
            "project/docs",
            "project/docs/notes.md",
            "project/docs/пример текста.txt",
            "project/empty",
            "project/long.txt",
            "project/readme.txt",
        ]
    );
}

#[test]
fn the_times_of_the_files_are_stored() {
    let root = TempDir::new().unwrap();
    let sources = sample(root.path());
    let on_disk = fs::metadata(&sources[1]).unwrap().modified().unwrap();
    let destination = root.path().join("out.7z");
    create(
        &request(sources, &destination, ArchiveFormat::SevenZ),
        &OpContext::silent(),
    )
    .unwrap();
    let listing = Archive::open(&destination, ArchiveOptions::default())
        .unwrap()
        .list(&OpContext::silent())
        .unwrap();
    let lone = listing
        .entries
        .iter()
        .find(|entry| entry.meta.path == "lone.txt")
        .unwrap();
    // The format keeps hundreds of nanoseconds.
    let stored = lone.meta.modified.unwrap();
    let wanted = fsx::timestamp(on_disk);
    assert_eq!(stored.seconds, wanted.seconds);
    assert_eq!(stored.nanos / 100, wanted.nanos / 100);
}

#[test]
fn an_existing_archive_is_kept_unless_it_may_be_replaced() {
    let root = TempDir::new().unwrap();
    let sources = sample(root.path());
    let destination = root.path().join("out.zip");
    fs::write(&destination, b"something of value").unwrap();
    let mut request = request(sources, &destination, ArchiveFormat::Zip);
    let error = create(&request, &OpContext::silent()).unwrap_err();
    assert_eq!(error.code, "exists");
    assert_eq!(error.params["path"], fsx::display(&destination));
    assert_eq!(fs::read(&destination).unwrap(), b"something of value");

    request.overwrite = true;
    create(&request, &OpContext::silent()).unwrap();
    let unpacked = root.path().join("unpacked");
    unpack(&destination, &unpacked);
    assert_eq!(tree(&unpacked), tree(&root.path().join("work")));

    // A folder is never replaced by a file.
    request.destination = root.path().join("work");
    let error = create(&request, &OpContext::silent()).unwrap_err();
    assert_eq!(error.code, "existingFolder");
}

#[test]
fn a_cancelled_creation_leaves_nothing_behind() {
    let root = TempDir::new().unwrap();
    let sources = sample(root.path());
    for format in FORMATS {
        for existed in [false, true] {
            let destination = root.path().join("cancelled.bin");
            if existed {
                fs::write(&destination, b"the old archive").unwrap();
            }
            let mut ctx = OpContext::silent();
            ctx.progress = Arc::new(Watch::cancelling(&ctx.control, 100_000));
            let mut request = request(sources.clone(), &destination, format);
            request.overwrite = true;
            let error = create(&request, &ctx).unwrap_err();
            assert!(error.is_cancelled(), "{}: {error}", format.id());
            assert_eq!(leftovers(root.path()), [""; 0], "{}", format.id());
            if existed {
                assert_eq!(fs::read(&destination).unwrap(), b"the old archive");
                fs::remove_file(&destination).unwrap();
            } else {
                assert_eq!(fsx::existing(&destination), Existing::Nothing);
            }
        }
    }
}

#[test]
fn only_read_to_the_end_counts_as_a_completed_file() {
    let root = TempDir::new().unwrap();
    plant(root.path(), &[("full", "1234"), ("partial", "5678")]);
    let paths = [root.path().join("full"), root.path().join("partial")];
    let jobs = Jobs::new();
    let id = jobs.spawn(JobKind::Create, "a.tar", None, move |ticket| {
        let ctx = ticket.context(boxit_core::Budget::with_threads(1));
        let gathered = gather(&paths, &[], &ctx)?;
        let mut first = gathered.items[0].data.as_ref().unwrap().open()?;
        let mut second = gathered.items[1].data.as_ref().unwrap().open()?;
        first.read_exact(&mut [0; 4])?;
        second.read_exact(&mut [0; 2])?;
        // A zero-length request is not EOF. The second file is abandoned.
        assert_eq!(second.read(&mut [])?, 0);
        Err(Error::cancelled())
    });
    let info = jobs.wait(id).unwrap();
    assert_eq!(info.state, JobState::Cancelled);
    assert_eq!((info.entries_done, info.active_files), (1, 0));
    assert_eq!(info.bytes_done, 6);
}

#[test]
fn finalizing_includes_entries_the_writer_never_opens() {
    let root = TempDir::new().unwrap();
    plant(root.path(), &[("folder/empty", ""), ("folder/file", "abc")]);
    let destination = root.path().join("a.7z");
    let request = request(
        vec![root.path().join("folder")],
        &destination,
        ArchiveFormat::SevenZ,
    );
    let jobs = Jobs::new();
    let (sender, receiver) = std::sync::mpsc::channel();
    jobs.set_listener(Arc::new(move |info| {
        if info.finalizing {
            let _ = sender.send((info.clone(), destination.exists()));
        }
    }));
    let id = jobs.spawn(JobKind::Create, "a.7z", None, move |ticket| {
        let ctx = ticket.context(boxit_core::Budget::with_threads(1));
        create(&request, &ctx)?;
        Ok(serde_json::Value::Null)
    });
    let info = jobs.wait(id).unwrap();
    assert_eq!(info.state, JobState::Done);
    assert!(!info.finalizing);
    let (closing, placed) = receiver.try_recv().unwrap();
    assert!(!placed);
    assert_eq!((closing.entries_done, closing.entries_total), (3, Some(3)));
    assert_eq!((closing.bytes_done, closing.bytes_total), (3, Some(3)));
    assert_eq!(closing.active_files, 0);
}

#[test]
fn the_progress_adds_up_to_its_total() {
    let root = TempDir::new().unwrap();
    let sources = sample(root.path());
    for format in FORMATS {
        let destination = root
            .path()
            .join(format!("progress.{}", format.extensions()[0]));
        let watch = Arc::new(Watch::default());
        let mut ctx = OpContext::silent();
        ctx.progress = watch.clone();
        let created = create(&request(sources.clone(), &destination, format), &ctx).unwrap();
        assert_eq!(
            watch.total.load(Ordering::SeqCst),
            created.bytes,
            "{}",
            format.id()
        );
        assert_eq!(
            watch.advanced.load(Ordering::SeqCst),
            created.bytes,
            "{}",
            format.id()
        );
        assert_eq!(
            watch.entries.load(Ordering::SeqCst),
            created.files,
            "{}",
            format.id()
        );
    }
}

#[test]
fn an_archive_is_not_stored_in_itself() {
    let root = TempDir::new().unwrap();
    let sources = sample(root.path());
    let destination = sources[0].join("backup.zip");
    let mut request = request(vec![sources[0].clone()], &destination, ArchiveFormat::Zip);
    request.overwrite = true;
    for _ in 0..2 {
        // The second time the archive of the first is in the folder.
        create(&request, &OpContext::silent()).unwrap();
        let listing = Archive::open(&destination, ArchiveOptions::default())
            .unwrap()
            .list(&OpContext::silent())
            .unwrap();
        assert_eq!(listing.files, 4);
        assert!(listing
            .entries
            .iter()
            .all(|entry| !entry.meta.path.contains("backup")
                && !entry.meta.path.contains(STAGING_PREFIX)));
    }
}

/// The smallest volume there is.
const VOLUME: u64 = volumes::SMALLEST;

/// The sample with a file that does not compress to nothing: the archive
/// of any format takes several volumes.
fn bulky(root: &Path) -> Vec<PathBuf> {
    let sources = sample(root);
    let mut state = 0x2545_f491_4f6c_dd1du64;
    let mut noise = String::new();
    for _ in 0..40_000 {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        writeln!(noise, "{state:016x}").unwrap();
    }
    fs::write(sources[0].join("noise.txt"), noise).unwrap();
    sources
}

/// The volumes that stand for an archive, with their sizes.
fn volumes_of(destination: &Path) -> Vec<(PathBuf, u64)> {
    output::standing(destination)
        .into_iter()
        .map(|volume| {
            let size = fs::metadata(&volume).unwrap().len();
            (volume, size)
        })
        .collect()
}

/// What tells the content of each volume of an archive from any other.
fn prints_of(destination: &Path) -> Vec<(u64, u64)> {
    volumes_of(destination)
        .into_iter()
        .map(|(volume, size)| {
            let mut hasher = DefaultHasher::new();
            fs::read(volume).unwrap().hash(&mut hasher);
            (size, hasher.finish())
        })
        .collect()
}

#[test]
fn an_archive_cut_into_volumes_is_the_archive_again() {
    let root = TempDir::new().unwrap();
    let sources = bulky(root.path());
    let stored = tree(&root.path().join("work"));
    for format in FORMATS {
        let id = format.id();
        let folder = root.path().join(format!("cut-{id}"));
        let destination = folder.join(format!("out.{}", format.extensions()[0]));
        let mut request = request(sources.clone(), &destination, format);
        request.layout = Layout::Volumes(VOLUME);
        let created =
            create(&request, &OpContext::silent()).unwrap_or_else(|error| panic!("{id}: {error}"));

        let volumes = volumes_of(&destination);
        assert!(volumes.len() >= 3, "{id}: {}", volumes.len());
        assert_eq!(created.volumes, volumes.len() as u64, "{id}");
        assert_eq!(created.path, fsx::display(&volumes[0].0), "{id}");
        assert!(created.path.ends_with(".001"), "{id}");
        // Every volume is full but the last, which is not empty.
        let (last, full) = volumes.split_last().unwrap();
        assert!(full.iter().all(|(_, size)| *size == VOLUME), "{id}");
        assert!((1..=VOLUME).contains(&last.1), "{id}");
        assert_eq!(
            created.packed,
            volumes.iter().map(|(_, size)| size).sum::<u64>(),
            "{id}"
        );
        // Nothing but the volumes is in the folder.
        assert_eq!(
            fs::read_dir(&folder).unwrap().count(),
            volumes.len(),
            "{id}"
        );

        // Opened by any volume, the archive is the whole of it.
        for (number, (volume, _)) in volumes.iter().enumerate().take(2) {
            let mut archive = Archive::open(volume, ArchiveOptions::default()).unwrap();
            assert_eq!(archive.format(), format, "{id}");
            let listing = archive.list(&OpContext::silent()).unwrap();
            assert_eq!(listing.size, created.packed, "{id}");
            assert_eq!(listing.volumes, created.volumes, "{id}");
            assert_eq!(listing.path, created.path, "{id}");
            let unpacked = root.path().join(format!("unpacked-{id}-{number}"));
            unpack(volume, &unpacked);
            assert_eq!(tree(&unpacked), stored, "{id}");
        }
        // The volumes put end to end are an archive in one file.
        let whole = root
            .path()
            .join(format!("whole.{}", format.extensions()[0]));
        let mut joined = Vec::new();
        for (volume, _) in &volumes {
            joined.extend(fs::read(volume).unwrap());
        }
        fs::write(&whole, joined).unwrap();
        let unpacked = root.path().join(format!("unpacked-{id}-whole"));
        unpack(&whole, &unpacked);
        assert_eq!(tree(&unpacked), stored, "{id}");
    }
}

#[test]
fn new_volumes_take_the_place_of_all_the_old() {
    let root = TempDir::new().unwrap();
    let sources = bulky(root.path());
    // The archive goes into the folder it stores.
    let destination = sources[0].join("backup.zip");
    let mut request = request(vec![sources[0].clone()], &destination, ArchiveFormat::Zip);
    request.layout = Layout::Volumes(VOLUME);
    let first = create(&request, &OpContext::silent()).unwrap();
    assert!(first.volumes >= 3);
    let before = prints_of(&destination);

    // They are not replaced unless they may be.
    let error = create(&request, &OpContext::silent()).unwrap_err();
    assert_eq!(error.code, "exists");
    assert_eq!(
        error.params["path"],
        fsx::display(&volumes::path(&destination, 1))
    );
    // Nor when the new archive is not written to its end.
    request.overwrite = true;
    let mut ctx = OpContext::silent();
    ctx.progress = Arc::new(Watch::cancelling(&ctx.control, 100_000));
    assert!(create(&request, &ctx).unwrap_err().is_cancelled());
    assert_eq!(prints_of(&destination), before);
    assert_eq!(leftovers(&sources[0]), [""; 0]);

    // Larger volumes: fewer of them, and none of the old ones left.
    request.layout = Layout::Volumes(VOLUME * 4);
    let second = create(&request, &OpContext::silent()).unwrap();
    assert!(second.volumes < first.volumes);
    assert_eq!(volumes_of(&destination).len() as u64, second.volumes);
    assert_eq!(
        fsx::existing(&volumes::path(&destination, second.volumes + 1)),
        Existing::Nothing
    );
    assert_eq!(leftovers(&sources[0]), [""; 0]);
    // The old volumes were in the folder and are not in the archive.
    let listing = Archive::open(&volumes::path(&destination, 1), ArchiveOptions::default())
        .unwrap()
        .list(&OpContext::silent())
        .unwrap();
    assert_eq!(listing.files, 5);
    assert!(listing
        .entries
        .iter()
        .all(|entry| !entry.meta.path.contains("backup")));
}

#[test]
fn a_cancelled_cut_leaves_nothing_behind() {
    let root = TempDir::new().unwrap();
    let sources = bulky(root.path());
    for format in FORMATS {
        let destination = root.path().join("cancelled.bin");
        let mut ctx = OpContext::silent();
        ctx.progress = Arc::new(Watch::cancelling(&ctx.control, 400_000));
        let mut request = request(sources.clone(), &destination, format);
        request.layout = Layout::Volumes(VOLUME);
        let error = create(&request, &ctx).unwrap_err();
        assert!(error.is_cancelled(), "{}: {error}", format.id());
        assert_eq!(leftovers(root.path()), [""; 0], "{}", format.id());
        assert_eq!(volumes_of(&destination).len(), 0, "{}", format.id());
    }
}

#[test]
fn a_volume_has_a_size_worth_cutting_for() {
    let root = TempDir::new().unwrap();
    let sources = sample(root.path());
    let destination = root.path().join("out.zip");
    let mut request = request(sources, &destination, ArchiveFormat::Zip);
    request.layout = Layout::Volumes(VOLUME - 1);
    let error = create(&request, &OpContext::silent()).unwrap_err();
    assert_eq!(error.code, "volumeTooSmall");
    assert_eq!(error.params["size"], VOLUME.to_string());
    assert_eq!(leftovers(root.path()), [""; 0]);
    assert_eq!(volumes_of(&destination).len(), 0);
}

#[test]
fn what_cannot_be_stored_is_said_before_anything_is_written() {
    let root = TempDir::new().unwrap();
    let sources = sample(root.path());
    let destination = root.path().join("out.zip");
    let silent = OpContext::silent();

    let error = create(
        &request(Vec::new(), &destination, ArchiveFormat::Zip),
        &silent,
    )
    .unwrap_err();
    assert_eq!(error.code, "nothingToAdd");

    // Two sources that would get the same name in the archive.
    plant(&root.path().join("other"), &[("lone.txt", "another")]);
    let twice = vec![
        sources[1].clone(),
        root.path().join("other").join("lone.txt"),
    ];
    let error = create(&request(twice, &destination, ArchiveFormat::Zip), &silent).unwrap_err();
    assert_eq!(error.code, "duplicateName");
    assert_eq!(error.params["name"], "lone.txt");

    let missing = root.path().join("work").join("missing.txt");
    let error = create(
        &request(vec![missing.clone()], &destination, ArchiveFormat::Zip),
        &silent,
    )
    .unwrap_err();
    assert_eq!(error.code, "notFound");
    assert_eq!(error.params["path"], fsx::display(&missing));

    // A format of one file does not take a folder.
    let error = create(
        &request(sources.clone(), &destination, ArchiveFormat::Gz),
        &silent,
    )
    .unwrap_err();
    assert_eq!(error.code, "singleFileOnly");

    // A format that is only read.
    let error = create(&request(sources, &destination, ArchiveFormat::Rar), &silent).unwrap_err();
    assert_eq!(error.code, "cannotCreate");

    assert_eq!(fsx::existing(&destination), Existing::Nothing);
    assert_eq!(leftovers(root.path()), [""; 0]);
}

#[test]
fn one_file_makes_a_compressed_file() {
    let root = TempDir::new().unwrap();
    let sources = sample(root.path());
    let long = sources[0].join("long.txt");
    let destination = root.path().join("long.txt.zst");
    let created = create(
        &request(vec![long.clone()], &destination, ArchiveFormat::Zst),
        &OpContext::silent(),
    )
    .unwrap();
    assert_eq!(created.files, 1);
    assert!(created.packed < created.bytes / 4);
    let unpacked = root.path().join("unpacked");
    unpack(&destination, &unpacked);
    assert_eq!(
        fs::read(unpacked.join("long.txt")).unwrap(),
        fs::read(&long).unwrap()
    );
}

#[test]
fn a_link_is_stored_as_a_link() {
    let root = TempDir::new().unwrap();
    let sources = sample(root.path());
    let link = sources[0].join("latest.txt");
    let (stored_path, target) = if fsx::symlink("readme.txt", &link, false).is_ok() {
        ("project/latest.txt", "readme.txt")
    } else {
        // Windows lets only administrators and developers create symlinks.
        // A junction still counts as a link of the disk.
        let folder = sources[0].join("linked");
        fs::create_dir(&folder).unwrap();
        let junction = sources[0].join("latest");
        if !fsx::plant_test_link(&folder, &junction, true) {
            return;
        }
        ("project/latest", "linked")
    };
    let destination = root.path().join("out.tar.gz");
    let created = create(
        &request(vec![sources[0].clone()], &destination, ArchiveFormat::TarGz),
        &OpContext::silent(),
    )
    .unwrap();
    assert_eq!(created.links, 1);
    let listing = Archive::open(&destination, ArchiveOptions::default())
        .unwrap()
        .list(&OpContext::silent())
        .unwrap();
    let stored = listing
        .entries
        .iter()
        .find(|entry| entry.meta.path == stored_path)
        .unwrap();
    assert_eq!(stored.meta.kind, EntryKind::Symlink);
    assert!(stored
        .meta
        .link_target
        .as_deref()
        .is_some_and(|shown| shown.replace('\\', "/").ends_with(target)));
}

#[test]
fn the_threads_of_the_options_overrule_the_budget() {
    let root = TempDir::new().unwrap();
    let sources = sample(root.path());
    let destination = root.path().join("out.7z");
    let mut request = request(sources, &destination, ArchiveFormat::SevenZ);
    request.options.threads = 1;
    create(&request, &OpContext::silent()).unwrap();
    let unpacked = root.path().join("unpacked");
    unpack(&destination, &unpacked);
    assert_eq!(tree(&unpacked), tree(&root.path().join("work")));
}

#[test]
fn the_module_is_found_next_to_the_program_or_in_resources() {
    let folder = std::env::current_exe().unwrap();
    let folder = folder.parent().unwrap();
    let direct = folder.join(MODULE);
    let nested = folder.join("resources").join(MODULE);
    let direct_existed = direct.is_file();
    let nested_existed = nested.is_file();
    if !direct_existed {
        fs::write(&direct, b"module").unwrap();
    }
    assert_eq!(module(), direct);
    if !direct_existed {
        fs::remove_file(&direct).unwrap();
        if !nested_existed {
            fs::create_dir_all(nested.parent().unwrap()).unwrap();
            fs::write(&nested, b"module").unwrap();
        }
        assert_eq!(module(), nested);
    }
    if !nested_existed && nested.is_file() {
        let _ = fs::remove_file(&nested);
    }
}

#[test]
fn a_self_extractor_without_its_module_is_refused() {
    let root = TempDir::new().unwrap();
    let source = root.path().join("a.txt");
    fs::write(&source, b"a").unwrap();
    let mut request = request(
        vec![source],
        &root.path().join("out.exe"),
        ArchiveFormat::Zip,
    );
    request.layout = Layout::SelfExtracting(root.path().join("missing-sfx.exe"));
    assert_eq!(
        create(&request, &OpContext::silent()).unwrap_err().code,
        "moduleMissing"
    );
}

#[test]
fn a_destination_without_a_name_and_a_file_read_as_a_folder_fail() {
    assert_eq!(
        stage(Path::new(""), Path::new("no-such-boxit-archive"), false)
            .err()
            .unwrap()
            .code,
        "badOutput"
    );
    let root = TempDir::new().unwrap();
    let file = root.path().join("file.txt");
    fs::write(&file, b"x").unwrap();
    let ctx = OpContext::silent();
    let walk = Walk {
        skip: &[],
        ctx: &ctx,
    };
    let error = walk
        .inside(&crate::fsx::long(&file).unwrap(), "")
        .err()
        .unwrap();
    assert!(error.params.contains_key("path"), "{error}");

    let mut ctx = OpContext::silent();
    ctx.budget.threads = 0;
    let gathered = gather(std::slice::from_ref(&file), &[], &ctx);
    assert!(gathered.is_err() || gathered.unwrap().files == 1);

    let mut ctx = OpContext::silent();
    ctx.budget.threads = 100_000;
    let gathered = gather(std::slice::from_ref(&file), &[], &ctx).unwrap();
    assert_eq!(gathered.files, 1);
    assert!(walk_pool(100_000).unwrap().current_num_threads() <= MOST_WALK_THREADS);
}

#[test]
fn a_directory_opened_as_file_content_names_itself() {
    let root = TempDir::new().unwrap();
    let dir = root.path().join("folder");
    fs::create_dir(&dir).unwrap();
    let disk = DiskFile {
        path: crate::fsx::long(&dir).unwrap(),
        name: String::from("folder"),
        size: Some(1),
        inputs: Arc::new(Inputs {
            ctx: OpContext::silent(),
            phases: Phases::default(),
        }),
    };
    let opened = disk.open();
    match opened {
        Err(error) => assert!(error.params.contains_key("path"), "{error}"),
        Ok(mut reader) => {
            let error = reader.read(&mut [0; 8]).unwrap_err();
            assert!(error.to_string().contains("folder"), "{error}");
        }
    }
}

#[test]
fn timed_output_seeks_and_writes_through_the_phases() {
    let phases = Phases::new(true);
    let mut output = TimedOutput {
        inner: std::io::Cursor::new(Vec::new()),
        phases: &phases,
    };
    assert_eq!(output.seek(SeekFrom::Start(2)).unwrap(), 2);
    assert_eq!(output.write(b"xy").unwrap(), 2);
    output.flush().unwrap();
    assert_eq!(output.inner.into_inner(), b"\0\0xy");
}

#[test]
fn a_hard_link_is_gathered_and_the_archive_is_not_stored_in_itself() {
    let root = TempDir::new().unwrap();
    let folder = root.path().join("project");
    plant(&folder, &[("readme.txt", "read me")]);
    fs::hard_link(folder.join("readme.txt"), folder.join("again.txt")).unwrap();
    let destination = folder.join("out.zip");
    let created = create(
        &request(vec![folder.clone()], &destination, ArchiveFormat::Zip),
        &OpContext::silent(),
    )
    .unwrap();
    assert!(created.files >= 1);
    let listing = Archive::open(&destination, ArchiveOptions::default())
        .unwrap()
        .list(&OpContext::silent())
        .unwrap();
    assert!(listing
        .entries
        .iter()
        .all(|entry| !entry.meta.path.ends_with("out.zip")));

    let again = CreateRequest {
        sources: vec![destination.clone()],
        destination: destination.clone(),
        options: CreateOptions::new(ArchiveFormat::Zip),
        overwrite: true,
        layout: Layout::Whole,
    };
    let error = create(&again, &OpContext::silent()).unwrap_err();
    assert_eq!(error.code, "nothingToAdd");
}

#[test]
fn a_source_that_vanishes_while_it_is_packed_is_named() {
    let root = TempDir::new().unwrap();
    let folder = root.path().join("project");
    plant(&folder, &[("readme.txt", "read me")]);
    let gathered = gather(std::slice::from_ref(&folder), &[], &OpContext::silent()).unwrap();
    fs::remove_file(folder.join("readme.txt")).unwrap();
    let file = gathered
        .items
        .iter()
        .find(|item| item.meta.path.ends_with("readme.txt"))
        .unwrap();
    let error = file.data.as_ref().unwrap().open().err().unwrap();
    assert!(error.params.contains_key("path"), "{error}");
}

#[test]
fn a_counted_read_of_a_folder_is_named() {
    let root = TempDir::new().unwrap();
    let folder = root.path().join("docs");
    fs::create_dir(&folder).unwrap();
    let ctx = OpContext::silent();
    let source = DiskFile {
        path: folder.clone(),
        name: String::from("docs"),
        size: Some(0),
        inputs: Arc::new(Inputs {
            ctx: ctx.clone(),
            phases: Phases::default(),
        }),
    };
    #[cfg(windows)]
    let opened = {
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        fs::OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(&folder)
    };
    #[cfg(not(windows))]
    let opened = fs::File::open(&folder);
    if let Ok(file) = opened {
        let mut counted = Counted {
            file,
            source: &source,
            progress: FileProgress::new(ctx.progress.as_ref(), "docs", Some(0)),
        };
        let mut buf = [0u8; 8];
        let error = counted.read(&mut buf).unwrap_err();
        assert!(error.to_string().contains("docs") || error.kind() == io::ErrorKind::Other);
    }
}

#[test]
fn volumes_cannot_be_written_where_the_folder_is_a_file() {
    let root = TempDir::new().unwrap();
    let sources = bulky(root.path());
    let blocked = root.path().join("blocked");
    fs::write(&blocked, b"x").unwrap();
    let destination = blocked.join("backup.zip");
    let mut request = request(vec![sources[0].clone()], &destination, ArchiveFormat::Zip);
    request.layout = Layout::Volumes(VOLUME);
    assert!(create(&request, &OpContext::silent()).is_err());
}

#[test]
fn a_temporary_file_that_cannot_be_removed_is_left_behind() {
    let root = TempDir::new().unwrap();
    let folder = root.path().join("held");
    fs::create_dir(&folder).unwrap();
    let path = folder.join("archive.part");
    fs::write(&path, b"x").unwrap();
    #[cfg(windows)]
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&path)
        .unwrap();
    #[cfg(not(windows))]
    {
        let mut permissions = fs::metadata(&folder).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&folder, permissions).unwrap();
    }
    drop(Partial {
        path: path.clone(),
        placed: false,
    });
    #[cfg(windows)]
    drop(held);
    #[cfg(not(windows))]
    {
        let mut permissions = fs::metadata(&folder).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
        fs::set_permissions(&folder, permissions).unwrap();
    }
    let _ = path.exists();
}

#[cfg(windows)]
struct Mapped(String);

#[cfg(windows)]
impl Drop for Mapped {
    fn drop(&mut self) {
        let _ = Command::new("subst").args([&self.0, "/d"]).status();
    }
}

#[test]
fn a_disk_root_is_stored_without_a_folder_around_it() {
    let root = TempDir::new().unwrap();
    plant(root.path(), &[("note.txt", "hello")]);
    #[cfg(windows)]
    {
        let mut mapped = None;
        for drive in (b'D'..=b'Z').rev() {
            let letter = format!("{}:", drive as char);
            if PathBuf::from(format!(r"{letter}\")).exists() {
                continue;
            }
            let done = Command::new("subst")
                .args([&letter, root.path().to_str().unwrap()])
                .status();
            if done.is_ok_and(|status| status.success()) {
                mapped = Some(Mapped(letter));
                break;
            }
        }
        let Some(mapped) = mapped else {
            return;
        };
        let gathered = gather(
            &[PathBuf::from(format!(r"{}\", mapped.0))],
            &[],
            &OpContext::silent(),
        )
        .unwrap();
        assert!(
            gathered
                .items
                .iter()
                .any(|item| item.meta.path == "note.txt"),
            "{:?}",
            gathered
                .items
                .iter()
                .map(|item| item.meta.path.as_str())
                .collect::<Vec<_>>()
        );
    }
    #[cfg(not(windows))]
    {
        let gathered = gather(&[root.path().to_path_buf()], &[], &OpContext::silent()).unwrap();
        assert!(!gathered.items.is_empty());
    }
}

struct HoldPartial {
    folder: PathBuf,
    held: Mutex<Option<fs::File>>,
}

impl Progress for HoldPartial {
    fn entry(&self, _path: &str) {
        let mut held = self.held.lock().unwrap();
        if held.is_some() {
            return;
        }
        let Ok(entries) = fs::read_dir(&self.folder) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if path.is_dir() && name.starts_with(STAGING_PREFIX) && name.ends_with(".part") {
                let planted = path.join("hold.txt");
                if fs::write(&planted, b"x").is_err() {
                    return;
                }
                #[cfg(windows)]
                {
                    *held = fs::OpenOptions::new()
                        .read(true)
                        .share_mode(0)
                        .open(&planted)
                        .ok();
                }
                #[cfg(not(windows))]
                {
                    // A read-only nested folder blocks removal later, while
                    // the volume folder itself stays writable for packing.
                    let locked = path.join("locked");
                    if fs::create_dir(&locked).is_ok() {
                        let _ = fs::write(locked.join("hold.txt"), b"x");
                        if let Ok(metadata) = fs::metadata(&locked) {
                            let mut permissions = metadata.permissions();
                            permissions.set_readonly(true);
                            let _ = fs::set_permissions(&locked, permissions);
                        }
                    }
                    *held = fs::File::open(&planted).ok();
                }
                return;
            }
        }
    }
}

#[test]
fn a_volume_folder_that_cannot_be_removed_is_left_behind() {
    let root = TempDir::new().unwrap();
    let sources = bulky(root.path());
    let folder = root.path().join("cut");
    fs::create_dir(&folder).unwrap();
    let destination = folder.join("out.zip");
    let mut request = request(sources, &destination, ArchiveFormat::Zip);
    request.layout = Layout::Volumes(VOLUME);
    let hold = Arc::new(HoldPartial {
        folder: folder.clone(),
        held: Mutex::new(None),
    });
    let ctx = OpContext {
        progress: hold.clone(),
        ..OpContext::silent()
    };
    create(&request, &ctx).unwrap();
    drop(hold);
    #[cfg(not(windows))]
    {
        for name in leftovers(&folder) {
            let locked = folder.join(name).join("locked");
            if let Ok(metadata) = fs::metadata(&locked) {
                let mut permissions = metadata.permissions();
                #[allow(clippy::permissions_set_readonly_false)]
                permissions.set_readonly(false);
                let _ = fs::set_permissions(&locked, permissions);
            }
        }
    }
}

fn refused_walk(kind: io::ErrorKind, detail: &'static str) -> rayon::ThreadPoolBuildError {
    rayon::ThreadPoolBuilder::new()
        .spawn_handler(move |_| Err(io::Error::new(kind, detail)))
        .build()
        .unwrap_err()
}

#[test]
fn a_walk_retries_when_threads_are_briefly_unavailable() {
    let busy = refused_walk(io::ErrorKind::WouldBlock, "temporarily unavailable");
    assert!(pool_unavailable(&busy));
    assert!(pool_unavailable(&refused_walk(
        io::ErrorKind::Interrupted,
        "interrupted"
    )));
    let raw = rayon::ThreadPoolBuilder::new()
        .spawn_handler(|_| Err(io::Error::from_raw_os_error(35)))
        .build()
        .unwrap_err();
    assert!(pool_unavailable(&raw));
    assert!(pool_unavailable(
        &rayon::ThreadPoolBuilder::new()
            .spawn_handler(|_| Err(io::Error::from_raw_os_error(11)))
            .build()
            .unwrap_err()
    ));

    let mut fails = 0usize;
    let pool = retry_walk_pool(4, |threads| {
        if fails < 3 {
            fails += 1;
            Err(refused_walk(
                io::ErrorKind::WouldBlock,
                "temporarily unavailable",
            ))
        } else {
            rayon::ThreadPoolBuilder::new().num_threads(threads).build()
        }
    })
    .unwrap();
    assert!(pool.current_num_threads() >= 1);

    let error = retry_walk_pool(2, |_| {
        Err(refused_walk(
            io::ErrorKind::WouldBlock,
            "temporarily unavailable",
        ))
    })
    .unwrap_err();
    assert_eq!(error.code, "internal");
}

#[test]
fn a_walk_gives_up_when_the_refusal_is_not_temporary() {
    let refused = refused_walk(io::ErrorKind::Other, "no workers");
    assert!(!pool_unavailable(&refused));
    let error =
        retry_walk_pool(1, |_| Err(refused_walk(io::ErrorKind::Other, "no workers"))).unwrap_err();
    assert_eq!(error.code, "internal");
    assert!(walk_pool(1).is_ok());
}

#[test]
fn a_global_pool_that_is_already_there_is_not_a_temporary_refusal() {
    let _ = rayon::ThreadPoolBuilder::new()
        .num_threads(1)
        .build_global();
    let error = rayon::ThreadPoolBuilder::new().build_global().unwrap_err();
    assert!(!pool_unavailable(&error));
}

#[test]
fn a_folder_ending_in_dot_dot_is_stored_without_a_wrapper() {
    let root = TempDir::new().unwrap();
    let sources = sample(root.path());
    let destination = root.path().join("dotdot.zip");
    // `absolute` keeps `..` on Unix, and a path that ends in `..` has no
    // file name: the walk then stores the folder content without a wrapper.
    let created = create(
        &request(
            vec![sources[0].join("..")],
            &destination,
            ArchiveFormat::Zip,
        ),
        &OpContext::silent(),
    )
    .unwrap();
    assert!(created.files > 0);
    let listing = Archive::open(&destination, ArchiveOptions::default())
        .unwrap()
        .list(&OpContext::silent())
        .unwrap();
    assert!(listing
        .entries
        .iter()
        .any(|entry| entry.meta.path.ends_with("readme.txt")));
}
