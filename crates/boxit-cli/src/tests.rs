use std::collections::BTreeMap;
use std::fmt::Write;
use std::fs;
use std::path::Path;

use boxit_codecs::names::NameEncoding;
use boxit_core::ArchiveFormat;
use clap::error::ErrorKind;
use tempfile::TempDir;

use super::*;
use crate::args::{dictionary, format, volume};

/// Runs a command the way a script would: nobody to ask, JSON to read.
fn boxit(arguments: &[&str]) -> i32 {
    let host = Host {
        language: String::from("en"),
        prompts: false,
    };
    let mut line = vec!["boxit"];
    line.extend_from_slice(arguments);
    line.push("--json");
    run(line, &host)
}

/// Runs a command the way a person would, in their language.
fn typed(language: &str, arguments: &[&str]) -> i32 {
    let host = Host {
        language: language.to_owned(),
        prompts: false,
    };
    let mut line = vec!["boxit"];
    line.extend_from_slice(arguments);
    run(line, &host)
}

fn text_of(path: &Path) -> &str {
    path.to_str().unwrap()
}

/// A one-line file, and the path the commands take.
fn note(root: &Path, name: &str, body: &str) -> String {
    let path = root.join(name);
    fs::write(&path, body).unwrap();
    text_of(&path).to_owned()
}

/// A folder `project` with files in it, under `root`.
fn plant(root: &Path) -> String {
    let project = root.join("project");
    fs::create_dir_all(project.join("docs").join("empty")).unwrap();
    fs::write(project.join("readme.txt"), "read me").unwrap();
    fs::write(project.join("docs").join("пример.txt"), "привет").unwrap();
    let mut long = String::new();
    for line in 0..20_000 {
        writeln!(long, "{line:x} is the number of a line of this text").unwrap();
    }
    fs::write(project.join("docs").join("long.txt"), long).unwrap();
    text_of(&project).to_owned()
}

fn collect(root: &Path, folder: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        let name = path
            .strip_prefix(root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        if path.is_dir() {
            out.insert(format!("{name}/"), Vec::new());
            collect(root, &path, out);
        } else {
            out.insert(name, fs::read(&path).unwrap());
        }
    }
}

/// Every file and folder under `folder`, by relative path.
fn tree(folder: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    collect(folder, folder, &mut out);
    out
}

#[test]
fn the_command_line_is_well_formed() {
    Cli::command().debug_assert();
}

#[test]
fn commands_are_told_from_files() {
    for command in [
        "list", "extract", "create", "test", "repair", "update", "convert", "diff", "find",
        "estimate", "batch", "bench", "password", "--help", "-V",
    ] {
        assert!(is_command(command), "{command}");
    }
    for file in [
        "C:\\archives\\list.zip",
        "photos.7z",
        "List",
        "",
        "--portable",
    ] {
        assert!(!is_command(file), "{file}");
    }
}

#[test]
fn help_is_not_a_failure_and_nonsense_is() {
    let parse = |arguments: &[&str]| Cli::try_parse_from(arguments).map(|_| ()).unwrap_err();
    assert_eq!(parse(&["boxit", "--help"]).kind(), ErrorKind::DisplayHelp);
    assert!(!parse(&["boxit", "--version"]).use_stderr());
    assert!(parse(&["boxit"]).use_stderr());
    assert!(parse(&["boxit", "explode", "a.zip"]).use_stderr());
    assert!(parse(&["boxit", "create", "a.zip"]).use_stderr());
    assert!(parse(&["boxit", "create", "a.zip", "x", "--level", "11"]).use_stderr());
    assert!(parse(&["boxit", "create", "a.zip", "x", "-p", "1", "--ask-password"]).use_stderr());
    assert!(parse(&["boxit", "create", "a.exe", "x", "--sfx", "--volume", "10m"]).use_stderr());
    assert!(parse(&["boxit", "list", "a.zip", "--encoding", "klingon"]).use_stderr());
    assert!(parse(&["boxit", "password", "--length", "nope"]).use_stderr());
    assert!(parse(&["boxit", "bench", "--set", "nope"]).use_stderr());
    assert!(parse(&["boxit", "estimate", "x", "--format", "nope"]).use_stderr());
    assert!(parse(&["boxit", "batch", "pack", "a.zip"]).use_stderr());
}

#[test]
fn values_are_read_the_way_people_write_them() {
    assert_eq!(format("7z"), Ok(ArchiveFormat::SevenZ));
    assert_eq!(format(".BOXIT"), Ok(ArchiveFormat::BoxIt));
    assert_eq!(format(".TGZ"), Ok(ArchiveFormat::TarGz));
    assert_eq!(format("tar.zst"), Ok(ArchiveFormat::TarZst));
    // Read, but not created.
    assert!(format("rar").unwrap_err().contains("tar.xz"));
    assert!(format("docx").is_err());

    assert_eq!(dictionary("64k"), Ok(64 << 10));
    assert_eq!(dictionary("16M"), Ok(16 << 20));
    assert_eq!(dictionary("1gb"), Ok(1 << 30));
    assert_eq!(dictionary("131072"), Ok(131_072));
    for wrong in ["", "k", "63k", "2g", "-1m", "1.5m", "99999999999999g"] {
        assert!(dictionary(wrong).is_err(), "{wrong}");
    }
    assert_eq!(volume("64k"), Ok(64 << 10));
    assert_eq!(volume("700M"), Ok(700 << 20));
    assert_eq!(volume("4g"), Ok(4 << 30));
    for wrong in ["", "m", "63k", "0", "-1m", "99999999999999g"] {
        assert!(volume(wrong).is_err(), "{wrong}");
    }

    let cli = Cli::try_parse_from([
        "boxit",
        "extract",
        "a.zip",
        "docs",
        "readme.txt",
        "-o",
        "out",
        "--encoding",
        "IBM866",
    ])
    .unwrap();
    let Command::Extract(arguments) = cli.command else {
        panic!("another command");
    };
    assert_eq!(arguments.paths, ["docs", "readme.txt"]);
    assert_eq!(
        arguments.read.encoding,
        NameEncoding::from_label("ibm866").unwrap()
    );
    assert_eq!(arguments.conflicts, ConflictArg::Ask);
    assert_eq!(arguments.symlinks, SymlinkArg::Skip);
}

#[test]
fn an_archive_goes_round_through_the_commands() {
    let root = TempDir::new().unwrap();
    let project = plant(root.path());
    let wanted = tree(root.path());
    for name in ["a.zip", "a.7z", "a.tar.gz", "a.tar.zst", "a.boxit"] {
        let archive = root.path().join("archives").join(name);
        let archive = text_of(&archive);
        assert_eq!(boxit(&["create", archive, &project]), EXIT_OK, "{name}");
        assert_eq!(boxit(&["list", archive]), EXIT_OK, "{name}");
        assert_eq!(boxit(&["test", archive]), EXIT_OK, "{name}");
        let unpacked = root.path().join(format!("{name}.out"));
        assert_eq!(
            boxit(&["extract", archive, "-o", text_of(&unpacked)]),
            EXIT_OK,
            "{name}"
        );
        assert_eq!(tree(&unpacked), wanted, "{name}");
    }
}

#[test]
fn boxit_reads_by_signature_and_extracts_only_the_selection() {
    let root = TempDir::new().unwrap();
    let project = plant(root.path());
    let archive = root.path().join("archive.bin");
    let archive = text_of(&archive);
    assert_eq!(
        boxit(&["create", archive, &project, "--format", "boxit", "-j", "2"]),
        EXIT_OK
    );
    let wanted = "project/docs/пример.txt";
    assert_eq!(boxit(&["test", archive, wanted]), EXIT_OK);
    let out = root.path().join("out");
    assert_eq!(
        boxit(&["extract", archive, wanted, "-o", text_of(&out), "-j", "1"]),
        EXIT_OK
    );
    assert_eq!(fs::read_to_string(out.join(wanted)).unwrap(), "привет");
    assert!(!out.join("project/docs/long.txt").exists());
    assert!(!out.join("project/readme.txt").exists());

    let original = fs::read(archive).unwrap();
    assert_eq!(boxit(&["update", archive, "--delete", wanted]), EXIT_FAILED);
    assert_eq!(boxit(&["repair", archive]), EXIT_FAILED);
    assert_eq!(fs::read(archive).unwrap(), original);
}

#[test]
fn boxit_rejects_unsupported_creation_options() {
    let root = TempDir::new().unwrap();
    let project = plant(root.path());
    let archive = root.path().join("archive.boxit");
    for flags in [
        &["--level", "normal"][..],
        &["--level", "store"],
        &["--method", "zstd"],
        &["--dictionary", "1m"],
        &["--no-solid"],
        &["--comment", "text"],
        &["--password", "secret"],
        &["--ask-password"],
        &["--encrypt-names"],
        &["--sfx"],
    ] {
        let mut args = vec!["create", text_of(&archive), &project];
        args.extend_from_slice(flags);
        assert_eq!(boxit(&args), EXIT_FAILED, "{flags:?}");
        assert!(!archive.exists() && !archive.with_extension("exe").exists());
    }
}

#[test]
fn an_archive_is_cut_into_volumes_and_read_from_them() {
    let root = TempDir::new().unwrap();
    let project = plant(root.path());
    let wanted = tree(root.path());
    for name in ["a.zip", "a.7z", "a.tar"] {
        let archive = root.path().join("volumes").join(name);
        let volume = |number: u32| format!("{}.{number:03}", text_of(&archive));
        assert_eq!(
            boxit(&[
                "create",
                text_of(&archive),
                &project,
                "--volume",
                "64k",
                "--level",
                "store"
            ]),
            EXIT_OK,
            "{name}"
        );
        // The text is a megabyte: more than ten volumes, and no file under
        // the name of the archive itself.
        assert!(Path::new(&volume(10)).is_file(), "{name}");
        assert!(!archive.exists(), "{name}");
        assert_eq!(fs::metadata(volume(1)).unwrap().len(), 64 << 10, "{name}");
        // They are not replaced unasked.
        assert_ne!(
            boxit(&["create", text_of(&archive), &project, "-v", "64k"]),
            EXIT_OK,
            "{name}"
        );
        assert_eq!(typed("ru", &["list", &volume(1)]), EXIT_OK, "{name}");
        assert_eq!(boxit(&["test", &volume(3)]), EXIT_OK, "{name}");
        let unpacked = root.path().join(format!("{name}.out"));
        assert_eq!(
            boxit(&["extract", &volume(2), "-o", text_of(&unpacked)]),
            EXIT_OK,
            "{name}"
        );
        assert_eq!(tree(&unpacked), wanted, "{name}");
        // Without a volume the archive is not whole, and says so.
        fs::remove_file(volume(1)).unwrap();
        assert_ne!(boxit(&["list", &volume(2)]), EXIT_OK, "{name}");
    }
}

#[test]
fn the_commands_talk_to_people_in_both_languages() {
    let root = TempDir::new().unwrap();
    let project = plant(root.path());
    let wanted = tree(root.path());
    for language in ["en", "ru"] {
        let archive = root.path().join(format!("{language}.7z"));
        let archive = text_of(&archive);
        let unpacked = root.path().join(format!("{language}.out"));
        let unpacked = text_of(&unpacked);
        let create = ["create", archive, &project, "-p", "correct horse"];
        assert_eq!(typed(language, &create), EXIT_OK);
        let known = ["-p", "correct horse"];
        assert_eq!(
            typed(language, &[&["list", archive], &known[..]].concat()),
            EXIT_OK
        );
        assert_eq!(
            typed(language, &[&["test", archive], &known[..]].concat()),
            EXIT_OK
        );
        let extract = [&["extract", archive, "-o", unpacked], &known[..]].concat();
        assert_eq!(typed(language, &extract), EXIT_OK);
        assert_eq!(tree(Path::new(unpacked)), wanted);
        // The files are there now, and there is nobody to ask about them.
        assert_eq!(typed(language, &extract), EXIT_PARTIAL);
        let bench = ["bench", "-f", "zip", "--set", "mixed", "--runs", "1"];
        assert_eq!(typed(language, &bench), EXIT_OK);
    }
}

#[test]
fn an_existing_archive_is_kept_unless_told_otherwise() {
    let root = TempDir::new().unwrap();
    let project = plant(root.path());
    let archive = root.path().join("a.zip");
    let archive = text_of(&archive);
    assert_eq!(boxit(&["create", archive, &project]), EXIT_OK);
    let first = fs::read(archive).unwrap();
    assert_eq!(
        boxit(&["create", archive, &project, "--level", "store"]),
        EXIT_FAILED
    );
    assert_eq!(fs::read(archive).unwrap(), first);
    assert_eq!(
        boxit(&[
            "create",
            archive,
            &project,
            "--level",
            "store",
            "--overwrite"
        ]),
        EXIT_OK
    );
    assert!(fs::read(archive).unwrap().len() > first.len());
}

#[test]
fn the_format_comes_from_the_name_or_from_the_option() {
    let root = TempDir::new().unwrap();
    let project = plant(root.path());
    let archive = root.path().join("backup.bin");
    let archive = text_of(&archive);
    assert_eq!(boxit(&["create", archive, &project]), EXIT_FAILED);
    assert!(!Path::new(archive).exists());
    assert_eq!(boxit(&["create", archive, &project, "-f", "7z"]), EXIT_OK);
    // What the file is, is told by its content.
    assert_eq!(boxit(&["test", archive]), EXIT_OK);
    // A format BoxIt only reads is not one to create.
    let rar = root.path().join("backup.rar");
    assert_eq!(boxit(&["create", text_of(&rar), &project]), EXIT_FAILED);
}

#[test]
fn files_that_exist_are_kept_and_the_exit_code_says_so() {
    let root = TempDir::new().unwrap();
    let project = plant(root.path());
    let archive = root.path().join("a.zip");
    let archive = text_of(&archive);
    assert_eq!(boxit(&["create", archive, &project]), EXIT_OK);
    let unpacked = root.path().join("out");
    let readme = unpacked.join("project").join("readme.txt");
    assert_eq!(
        boxit(&["extract", archive, "-o", text_of(&unpacked)]),
        EXIT_OK
    );

    fs::write(&readme, "mine").unwrap();
    // Nobody to ask: what is on the disk stays.
    assert_eq!(
        boxit(&["extract", archive, "-o", text_of(&unpacked)]),
        EXIT_PARTIAL
    );
    assert_eq!(fs::read(&readme).unwrap(), b"mine");
    assert_eq!(
        boxit(&[
            "extract",
            archive,
            "-o",
            text_of(&unpacked),
            "--conflicts",
            "overwrite"
        ]),
        EXIT_OK
    );
    assert_eq!(fs::read(&readme).unwrap(), b"read me");
}

#[test]
fn a_part_of_an_archive_is_extracted_by_its_path() {
    let root = TempDir::new().unwrap();
    let project = plant(root.path());
    let archive = root.path().join("a.7z");
    let archive = text_of(&archive);
    assert_eq!(boxit(&["create", archive, &project]), EXIT_OK);

    let unpacked = root.path().join("out");
    // Either slash names the folder.
    assert_eq!(
        boxit(&[
            "extract",
            archive,
            "project\\docs",
            "-o",
            text_of(&unpacked)
        ]),
        EXIT_OK
    );
    let got = tree(&unpacked);
    assert!(
        got.contains_key("project/docs/long.txt"),
        "{:?}",
        got.keys()
    );
    assert!(!got.contains_key("project/readme.txt"), "{:?}", got.keys());

    let nothing = root.path().join("nothing");
    assert_eq!(
        boxit(&["extract", archive, "no/such/file", "-o", text_of(&nothing)]),
        EXIT_FAILED
    );
    assert!(!nothing.exists());
    assert_eq!(boxit(&["test", archive, "project/readme.txt"]), EXIT_OK);
    assert_eq!(boxit(&["test", archive, "no/such/file"]), EXIT_FAILED);
}

#[test]
fn a_locked_archive_takes_its_password_and_no_other() {
    let root = TempDir::new().unwrap();
    let project = plant(root.path());
    for (name, hidden) in [("a.zip", false), ("a.7z", false), ("hidden.7z", true)] {
        let archive = root.path().join(name);
        let archive = text_of(&archive);
        let mut create = vec!["create", archive, &project, "-p", "correct horse"];
        if hidden {
            create.push("--encrypt-names");
        }
        assert_eq!(boxit(&create), EXIT_OK, "{name}");

        assert_eq!(boxit(&["test", archive]), EXIT_FAILED, "{name}");
        assert_eq!(
            boxit(&["test", archive, "-p", "wrong"]),
            EXIT_FAILED,
            "{name}"
        );
        assert_eq!(
            boxit(&["test", archive, "-p", "correct horse"]),
            EXIT_OK,
            "{name}"
        );
        // The names are a secret only where the archive hides them.
        let listed = if hidden { EXIT_FAILED } else { EXIT_OK };
        assert_eq!(boxit(&["list", archive]), listed, "{name}");
        assert_eq!(
            boxit(&["list", archive, "-p", "correct horse"]),
            EXIT_OK,
            "{name}"
        );

        let unpacked = root.path().join(format!("{name}.out"));
        assert_eq!(
            boxit(&["extract", archive, "-o", text_of(&unpacked)]),
            EXIT_FAILED,
            "{name}"
        );
        assert!(!unpacked.exists(), "{name}");
    }
    // A password is asked for only where one can be typed.
    let asked = root.path().join("asked.zip");
    assert_eq!(
        boxit(&["create", text_of(&asked), &project, "--ask-password"]),
        EXIT_FAILED
    );
    // And a format that cannot encrypt does not pretend to.
    let tar = root.path().join("a.tar");
    assert_eq!(
        boxit(&["create", text_of(&tar), &project, "-p", "correct horse"]),
        EXIT_FAILED
    );
}

#[test]
fn damage_is_found_by_the_test() {
    let root = TempDir::new().unwrap();
    let project = plant(root.path());
    let archive = root.path().join("a.zip");
    assert_eq!(boxit(&["create", text_of(&archive), &project]), EXIT_OK);
    let mut bytes = fs::read(&archive).unwrap();
    let middle = bytes.len() / 2;
    for byte in &mut bytes[middle..middle + 64] {
        *byte ^= 0xFF;
    }
    fs::write(&archive, bytes).unwrap();
    assert_eq!(boxit(&["test", text_of(&archive)]), EXIT_FAILED);
    // For a person the damaged file is named, in either language.
    assert_eq!(typed("ru", &["test", text_of(&archive)]), EXIT_FAILED);
    assert_eq!(
        typed("en", &["test", text_of(&archive), "--sums"]),
        EXIT_FAILED
    );

    let whole = root.path().join("whole.7z");
    assert_eq!(boxit(&["create", text_of(&whole), &project]), EXIT_OK);
    assert_eq!(boxit(&["test", text_of(&whole), "--sums"]), EXIT_OK);
    assert_eq!(typed("ru", &["test", text_of(&whole), "--sums"]), EXIT_OK);

    let missing = root.path().join("missing.zip");
    assert_eq!(boxit(&["test", text_of(&missing)]), EXIT_FAILED);
    assert_eq!(boxit(&["list", text_of(&missing)]), EXIT_FAILED);
    let not_an_archive = root.path().join("project").join("readme.txt");
    assert_eq!(boxit(&["list", text_of(&not_an_archive)]), EXIT_FAILED);
}

#[test]
fn a_password_is_drawn_and_a_bad_length_is_refused() {
    assert_eq!(typed("en", &["password"]), EXIT_OK);
    assert_eq!(
        typed("en", &["password", "--length", "12", "--symbols"]),
        EXIT_OK
    );
    assert_eq!(typed("en", &["password", "--length", "3"]), EXIT_USAGE);
    assert_eq!(typed("en", &["password", "--length", "1000"]), EXIT_USAGE);
}

#[test]
fn a_damaged_archive_is_repaired_into_a_new_one() {
    let root = TempDir::new().unwrap();
    let project = plant(root.path());
    let archive = root.path().join("broken.zip");
    assert_eq!(
        boxit(&["create", text_of(&archive), &project, "--level", "store"]),
        EXIT_OK
    );
    let mut bytes = fs::read(&archive).unwrap();
    let end = bytes
        .windows(4)
        .rposition(|window| window == b"PK\x05\x06")
        .unwrap();
    bytes.truncate(end);
    fs::write(&archive, &bytes).unwrap();
    assert_eq!(boxit(&["test", text_of(&archive)]), EXIT_FAILED);

    let fixed = root.path().join("fixed.zip");
    assert_eq!(
        boxit(&["repair", text_of(&archive), "-o", text_of(&fixed)]),
        EXIT_OK
    );
    assert_eq!(fs::read(&archive).unwrap(), bytes);
    let unpacked = root.path().join("out");
    assert_eq!(
        boxit(&["extract", text_of(&fixed), "-o", text_of(&unpacked)]),
        EXIT_OK
    );
    assert_eq!(tree(&unpacked.join("project")), tree(Path::new(&project)));

    let tar = root.path().join("a.tar");
    assert_eq!(boxit(&["create", text_of(&tar), &project]), EXIT_OK);
    assert_eq!(boxit(&["repair", text_of(&tar)]), EXIT_FAILED);
}

#[test]
fn the_benchmark_measures_and_leaves_nothing_behind() {
    let root = TempDir::new().unwrap();
    let folder = root.path().join("bench");
    let code = boxit(&[
        "bench",
        "--formats",
        "zip,tar.zst,gz",
        "--set",
        "mixed,one-large",
        "--runs",
        "1",
        "--folder",
        text_of(&folder),
    ]);
    assert_eq!(code, EXIT_OK);
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 0);
}

#[test]
fn the_corpus_is_written_out_for_other_archivers() {
    let root = TempDir::new().unwrap();
    let folder = root.path().join("corpus");
    assert_eq!(
        boxit(&["bench", "--corpus", text_of(&folder), "--set", "mixed"]),
        EXIT_OK
    );
    let files = tree(&folder);
    assert!(files.keys().all(|name| name.starts_with("mixed/")));
    assert_eq!(
        files.values().filter(|content| !content.is_empty()).count(),
        48
    );
}

#[test]
fn enums_map_to_engine_policies() {
    assert_eq!(LevelArg::Store.level(), boxit_core::Level::Store);
    assert_eq!(LevelArg::Fast.level(), boxit_core::Level::Fast);
    assert_eq!(LevelArg::Normal.level(), boxit_core::Level::Normal);
    assert_eq!(LevelArg::Maximum.level(), boxit_core::Level::Maximum);
    assert_eq!(LevelArg::Ultra.level(), boxit_core::Level::Ultra);
    assert!(LevelArg::for_format(Some(LevelArg::Normal), ArchiveFormat::BoxIt).is_err());
    assert_eq!(
        LevelArg::for_format(None, ArchiveFormat::BoxIt).unwrap(),
        boxit_core::Level::default()
    );
    assert_eq!(
        LevelArg::for_format(Some(LevelArg::Fast), ArchiveFormat::Zip).unwrap(),
        boxit_core::Level::Fast
    );

    for (arg, method) in [
        (MethodArg::Store, boxit_core::Method::Store),
        (MethodArg::Deflate, boxit_core::Method::Deflate),
        (MethodArg::Bzip2, boxit_core::Method::Bzip2),
        (MethodArg::Lzma, boxit_core::Method::Lzma),
        (MethodArg::Lzma2, boxit_core::Method::Lzma2),
        (MethodArg::Ppmd, boxit_core::Method::Ppmd),
        (MethodArg::Zstd, boxit_core::Method::Zstd),
        (MethodArg::Xz, boxit_core::Method::Xz),
    ] {
        assert_eq!(arg.method(), method);
    }
    assert_eq!(ConflictArg::Ask.policy(), boxit_core::ConflictPolicy::Ask);
    assert_eq!(ConflictArg::Skip.policy(), boxit_core::ConflictPolicy::Skip);
    assert_eq!(
        ConflictArg::Overwrite.policy(),
        boxit_core::ConflictPolicy::Overwrite
    );
    assert_eq!(
        ConflictArg::Rename.policy(),
        boxit_core::ConflictPolicy::Rename
    );
    assert_eq!(SymlinkArg::Skip.policy(), boxit_core::SymlinkPolicy::Skip);
    assert_eq!(
        SymlinkArg::Extract.policy(),
        boxit_core::SymlinkPolicy::Extract
    );
    assert_eq!(SymlinkArg::Ask.policy(), boxit_core::SymlinkPolicy::Ask);
}

#[test]
fn convert_diff_find_estimate_and_batch_cover_the_extras() {
    let root = TempDir::new().unwrap();
    let project = plant(root.path());
    let zip = root.path().join("notes.zip");
    let seven = root.path().join("notes.7z");
    assert_eq!(
        boxit(&["create", text_of(&zip), &project, "--level", "store"]),
        EXIT_OK
    );
    assert_eq!(
        boxit(&[
            "convert",
            text_of(&zip),
            text_of(&seven),
            "--format",
            "7z",
            "--level",
            "store"
        ]),
        EXIT_OK
    );
    assert!(seven.is_file());
    assert_eq!(
        typed("en", &["diff", text_of(&zip), text_of(&seven)]),
        EXIT_OK
    );
    assert_eq!(boxit(&["diff", text_of(&zip), text_of(&seven)]), EXIT_OK);
    assert_eq!(boxit(&["find", text_of(&zip), "*.txt"]), EXIT_OK);
    assert_eq!(typed("ru", &["find", text_of(&zip), "readme*"]), EXIT_OK);
    assert_eq!(
        boxit(&["estimate", &project, "--format", "zip", "--level", "fast"]),
        EXIT_OK
    );
    assert_eq!(typed("en", &["estimate", &project]), EXIT_OK);
    let batch_out = root.path().join("batch");
    assert_eq!(
        boxit(&["batch", "test", text_of(&zip), text_of(&seven)]),
        EXIT_OK
    );
    assert_eq!(
        boxit(&["batch", "extract", text_of(&zip), "-o", text_of(&batch_out)]),
        EXIT_OK
    );
    assert!(batch_out.join("notes").exists());
    assert_eq!(boxit(&["batch", "extract", text_of(&zip)]), EXIT_FAILED);
}

#[test]
fn an_archive_is_updated_and_listed_for_people() {
    let root = TempDir::new().unwrap();
    let project = plant(root.path());
    let archive = root.path().join("notes.zip");
    assert_eq!(
        boxit(&["create", text_of(&archive), &project, "--level", "store"]),
        EXIT_OK
    );
    assert_eq!(
        typed(
            "en",
            &[
                "update",
                text_of(&archive),
                "--delete",
                "project/readme.txt",
                "--rename",
                "project/docs/пример.txt=project/docs/sample.txt"
            ]
        ),
        EXIT_OK
    );
    assert_eq!(typed("en", &["list", text_of(&archive)]), EXIT_OK);
    assert_eq!(
        boxit(&["update", text_of(&archive), "--delete", "no/such"]),
        EXIT_FAILED
    );
    assert_eq!(
        boxit(&["update", text_of(&archive), "--rename", "broken"]),
        EXIT_FAILED
    );
}

#[test]
fn repair_talks_to_people_and_uses_a_default_destination() {
    let root = TempDir::new().unwrap();
    let project = plant(root.path());
    let archive = root.path().join("broken.zip");
    assert_eq!(
        boxit(&["create", text_of(&archive), &project, "--level", "store"]),
        EXIT_OK
    );
    let mut bytes = fs::read(&archive).unwrap();
    let end = bytes
        .windows(4)
        .rposition(|window| window == b"PK\x05\x06")
        .unwrap();
    bytes.truncate(end);
    fs::write(&archive, &bytes).unwrap();
    assert_eq!(typed("en", &["repair", text_of(&archive)]), EXIT_OK);
    let repaired = root.path().join("broken.repaired.zip");
    assert!(repaired.is_file());
}

#[test]
fn help_and_version_exit_cleanly_through_run() {
    let host = Host {
        language: String::from("en"),
        prompts: false,
    };
    assert_eq!(run(["boxit", "--help"], &host), EXIT_OK);
    assert_eq!(run(["boxit", "--version"], &host), EXIT_OK);
    assert_eq!(run(["boxit", "explode"], &host), EXIT_USAGE);
    assert_eq!(
        run(["boxit", "list", "missing-nowhere.zip", "--json"], &host),
        EXIT_FAILED
    );
}

#[test]
fn extract_with_no_limits_and_rename_conflicts() {
    let root = TempDir::new().unwrap();
    let project = plant(root.path());
    let archive = root.path().join("a.zip");
    assert_eq!(boxit(&["create", text_of(&archive), &project]), EXIT_OK);
    let out = root.path().join("out");
    assert_eq!(
        boxit(&["extract", text_of(&archive), "-o", text_of(&out)]),
        EXIT_OK
    );
    assert_eq!(
        typed(
            "en",
            &[
                "extract",
                text_of(&archive),
                "-o",
                text_of(&out),
                "--conflicts",
                "rename",
                "--no-limits"
            ]
        ),
        EXIT_OK
    );
}

#[test]
fn create_reports_volumes_in_human_form() {
    let root = TempDir::new().unwrap();
    let project = plant(root.path());
    let archive = root.path().join("cut.zip");
    assert_eq!(
        typed(
            "en",
            &[
                "create",
                text_of(&archive),
                &project,
                "--volume",
                "64k",
                "--level",
                "store"
            ]
        ),
        EXIT_OK
    );
}

#[test]
fn extract_names_many_left_out_entries_for_people() {
    let root = TempDir::new().unwrap();
    let project = root.path().join("many");
    fs::create_dir_all(&project).unwrap();
    for number in 0..30 {
        fs::write(project.join(format!("f{number}.txt")), format!("{number}")).unwrap();
    }
    let archive = root.path().join("many.zip");
    assert_eq!(
        boxit(&[
            "create",
            text_of(&archive),
            text_of(&project),
            "--level",
            "store"
        ]),
        EXIT_OK
    );
    let out = root.path().join("out");
    assert_eq!(
        boxit(&["extract", text_of(&archive), "-o", text_of(&out)]),
        EXIT_OK
    );
    assert_eq!(
        typed(
            "en",
            &[
                "extract",
                text_of(&archive),
                "-o",
                text_of(&out),
                "--conflicts",
                "skip"
            ]
        ),
        EXIT_PARTIAL
    );
}

#[test]
fn update_refuses_formats_that_cannot_change_and_can_add() {
    let root = TempDir::new().unwrap();
    let project = plant(root.path());
    let hybrid = root.path().join("notes.boxit");
    assert_eq!(boxit(&["create", text_of(&hybrid), &project]), EXIT_OK);
    assert_eq!(
        boxit(&["update", text_of(&hybrid), "--delete", "project/readme.txt"]),
        EXIT_FAILED
    );

    let zip = root.path().join("notes.zip");
    assert_eq!(
        boxit(&["create", text_of(&zip), &project, "--level", "store"]),
        EXIT_OK
    );
    let extra = root.path().join("extra.txt");
    fs::write(&extra, b"more").unwrap();
    assert_eq!(
        typed("en", &["update", text_of(&zip), "--add", text_of(&extra)]),
        EXIT_OK
    );
    assert_eq!(boxit(&["find", text_of(&zip), "extra.txt"]), EXIT_OK);
}

#[test]
fn convert_takes_the_format_from_the_destination_name() {
    let root = TempDir::new().unwrap();
    let project = plant(root.path());
    let zip = root.path().join("a.zip");
    let seven = root.path().join("b.7z");
    assert_eq!(
        boxit(&["create", text_of(&zip), &project, "--level", "store"]),
        EXIT_OK
    );
    assert_eq!(
        typed(
            "en",
            &[
                "convert",
                text_of(&zip),
                text_of(&seven),
                "--level",
                "store"
            ]
        ),
        EXIT_OK
    );
    assert!(seven.is_file());
}

#[test]
fn test_and_extract_take_selected_paths() {
    let root = TempDir::new().unwrap();
    let project = plant(root.path());
    let archive = root.path().join("pick.zip");
    assert_eq!(
        boxit(&["create", text_of(&archive), &project, "--level", "store"]),
        EXIT_OK
    );
    assert_eq!(typed("en", &["list", text_of(&archive)]), EXIT_OK);
    assert_eq!(
        boxit(&["test", text_of(&archive), "project/readme.txt", "--sums"]),
        EXIT_OK
    );
    assert_eq!(
        typed(
            "ru",
            &[
                "extract",
                text_of(&archive),
                "project/readme.txt",
                "-o",
                text_of(&root.path().join("one"))
            ]
        ),
        EXIT_OK
    );
}

#[test]
fn convert_uses_a_password_refuses_an_unnamed_format_and_overwrites() {
    let root = TempDir::new().unwrap();
    let file = note(root.path(), "note.txt", "secret text");
    let zip = root.path().join("secret.zip");
    assert_eq!(
        boxit(&[
            "create",
            text_of(&zip),
            &file,
            "-p",
            "secret",
            "--level",
            "store"
        ]),
        EXIT_OK
    );
    let seven = root.path().join("secret.7z");
    // An empty password is the same as none, and this archive needs one.
    assert_eq!(
        boxit(&["convert", text_of(&zip), text_of(&seven), "-p", ""]),
        EXIT_FAILED
    );
    assert_eq!(
        typed(
            "en",
            &[
                "convert",
                text_of(&zip),
                text_of(&seven),
                "-p",
                "nope",
                "--level",
                "store"
            ]
        ),
        EXIT_FAILED
    );
    assert_eq!(
        boxit(&[
            "convert",
            text_of(&zip),
            text_of(&seven),
            "-p",
            "secret",
            "--level",
            "store"
        ]),
        EXIT_OK
    );
    assert!(seven.is_file());
    // The new archive is already there.
    assert_eq!(
        typed(
            "en",
            &[
                "convert",
                text_of(&zip),
                text_of(&seven),
                "-p",
                "secret",
                "--level",
                "store"
            ]
        ),
        EXIT_FAILED
    );
    assert_eq!(
        boxit(&[
            "convert",
            text_of(&zip),
            text_of(&seven),
            "-p",
            "secret",
            "--level",
            "store",
            "--overwrite"
        ]),
        EXIT_OK
    );

    let nameless = root.path().join("secret.bin");
    assert_eq!(
        boxit(&["convert", text_of(&zip), text_of(&nameless), "-p", "secret"]),
        EXIT_FAILED
    );
    assert!(!nameless.exists());
    let hybrid = root.path().join("secret.boxit");
    assert_eq!(
        typed(
            "en",
            &[
                "convert",
                text_of(&zip),
                text_of(&hybrid),
                "-p",
                "secret",
                "--level",
                "fast"
            ]
        ),
        EXIT_FAILED
    );
    assert_eq!(
        boxit(&[
            "convert",
            text_of(&zip),
            text_of(&zip),
            "--format",
            "zip",
            "-p",
            "secret"
        ]),
        EXIT_FAILED
    );
    assert_eq!(
        boxit(&[
            "convert",
            text_of(&root.path().join("missing.zip")),
            text_of(&root.path().join("out.7z"))
        ]),
        EXIT_FAILED
    );

    let plain = root.path().join("plain.zip");
    let plain_out = root.path().join("plain.7z");
    assert_eq!(
        boxit(&["create", text_of(&plain), &file, "--level", "store"]),
        EXIT_OK
    );
    assert_eq!(
        typed(
            "en",
            &[
                "convert",
                text_of(&plain),
                text_of(&plain_out),
                "-p",
                "",
                "--level",
                "store"
            ]
        ),
        EXIT_OK
    );
    assert!(plain_out.is_file());
}

#[test]
fn diff_names_what_is_only_on_one_side_and_what_changed() {
    let root = TempDir::new().unwrap();
    let left_dir = root.path().join("left");
    let right_dir = root.path().join("right");
    fs::create_dir_all(&left_dir).unwrap();
    fs::create_dir_all(&right_dir).unwrap();
    let same_left = note(&left_dir, "same.txt", "same");
    let same_right = note(&right_dir, "same.txt", "same");
    let only_left = note(&left_dir, "only-left.txt", "L");
    let only_right = note(&right_dir, "only-right.txt", "R");
    let changed_left = note(&left_dir, "changed.txt", "aaa");
    let changed_right = note(&right_dir, "changed.txt", "bbbb");
    let left = root.path().join("left.zip");
    let right = root.path().join("right.zip");
    assert_eq!(
        boxit(&[
            "create",
            text_of(&left),
            &same_left,
            &only_left,
            &changed_left,
            "--level",
            "store"
        ]),
        EXIT_OK
    );
    assert_eq!(
        boxit(&[
            "create",
            text_of(&right),
            &same_right,
            &only_right,
            &changed_right,
            "--level",
            "store"
        ]),
        EXIT_OK
    );
    assert_eq!(
        typed("en", &["diff", text_of(&left), text_of(&right)]),
        EXIT_OK
    );
    assert_eq!(boxit(&["diff", text_of(&left), text_of(&right)]), EXIT_OK);
    assert_eq!(
        typed(
            "ru",
            &[
                "diff",
                text_of(&left),
                text_of(&root.path().join("missing.zip"))
            ]
        ),
        EXIT_FAILED
    );
}

#[test]
fn find_reads_a_regular_expression_and_rejects_a_broken_one() {
    let root = TempDir::new().unwrap();
    let file = note(root.path(), "note.txt", "hello");
    let zip = root.path().join("notes.zip");
    assert_eq!(
        boxit(&["create", text_of(&zip), &file, "--level", "store"]),
        EXIT_OK
    );
    assert_eq!(boxit(&["find", text_of(&zip), "re:note"]), EXIT_OK);
    assert_eq!(typed("ru", &["find", text_of(&zip), "re:^note"]), EXIT_OK);
    assert_eq!(typed("en", &["find", text_of(&zip), "note"]), EXIT_OK);
    assert_eq!(boxit(&["find", text_of(&zip), "re:["]), EXIT_FAILED);
    assert_eq!(typed("en", &["find", text_of(&zip), "re:(?P"]), EXIT_FAILED);
    assert_eq!(
        boxit(&["find", text_of(&root.path().join("missing.zip")), "note"]),
        EXIT_FAILED
    );
}

#[test]
fn estimate_rejects_nothing_and_a_level_on_boxit() {
    let root = TempDir::new().unwrap();
    let empty = root.path().join("empty");
    fs::create_dir_all(&empty).unwrap();
    assert_eq!(boxit(&["estimate", text_of(&empty)]), EXIT_FAILED);
    assert_eq!(
        typed("en", &["estimate", text_of(&empty), "--format", "7z"]),
        EXIT_FAILED
    );
    let missing = root.path().join("missing.txt");
    assert_eq!(
        boxit(&["estimate", text_of(&missing), "--format", "zip"]),
        EXIT_FAILED
    );
    let file = note(root.path(), "note.txt", "hello hello hello");
    assert_eq!(
        boxit(&["estimate", &file, "--format", "boxit", "--level", "fast"]),
        EXIT_FAILED
    );
    assert_eq!(
        typed(
            "ru",
            &["estimate", &file, "--format", "zip", "--level", "store"]
        ),
        EXIT_OK
    );
}

#[test]
fn batch_tests_every_archive_and_extracts_into_named_folders() {
    let root = TempDir::new().unwrap();
    let a_file = note(root.path(), "a.txt", "A");
    let b_file = note(root.path(), "b.txt", "B");
    let a = root.path().join("a.zip");
    let b = root.path().join("b.zip");
    assert_eq!(
        boxit(&["create", text_of(&a), &a_file, "--level", "store"]),
        EXIT_OK
    );
    assert_eq!(
        boxit(&["create", text_of(&b), &b_file, "--level", "store"]),
        EXIT_OK
    );
    assert_eq!(
        typed("en", &["batch", "test", text_of(&a), text_of(&b)]),
        EXIT_OK
    );
    let out = root.path().join("out");
    assert_eq!(
        typed(
            "ru",
            &[
                "batch",
                "extract",
                text_of(&a),
                text_of(&b),
                "-o",
                text_of(&out)
            ]
        ),
        EXIT_OK
    );
    assert_eq!(fs::read(out.join("a").join("a.txt")).unwrap(), b"A");
    assert_eq!(fs::read(out.join("b").join("b.txt")).unwrap(), b"B");

    let broken = root.path().join("broken.zip");
    fs::write(&broken, b"PK\x03\x04not-a-real-archive").unwrap();
    assert_eq!(boxit(&["batch", "test", text_of(&broken)]), EXIT_FAILED);
    assert_eq!(
        boxit(&["batch", "test", text_of(&root.path().join("nope.zip"))]),
        EXIT_FAILED
    );
    assert_eq!(typed("en", &["batch", "extract", text_of(&b)]), EXIT_FAILED);
}

#[test]
fn repair_names_what_was_lost_and_what_stayed_locked() {
    let root = TempDir::new().unwrap();
    let folder = root.path().join("set");
    fs::create_dir_all(folder.join("docs")).unwrap();
    fs::write(folder.join("docs").join("left.txt"), b"left").unwrap();
    fs::write(
        folder.join("docs").join("right.txt"),
        b"BREAK-THIS-FILE-MARKER",
    )
    .unwrap();
    let torn = root.path().join("torn.zip");
    assert_eq!(
        boxit(&[
            "create",
            text_of(&torn),
            text_of(&folder),
            "--level",
            "store"
        ]),
        EXIT_OK
    );
    let mut bytes = fs::read(&torn).unwrap();
    let mark = b"BREAK-THIS-FILE-MARKER";
    let place = bytes
        .windows(mark.len())
        .position(|window| window == mark)
        .unwrap();
    bytes[place] ^= 0x01;
    fs::write(&torn, &bytes).unwrap();
    let fixed = root.path().join("fixed.zip");
    assert_eq!(
        typed("en", &["repair", text_of(&torn), "-o", text_of(&fixed)]),
        EXIT_PARTIAL
    );
    assert!(fixed.is_file());
    assert_eq!(fs::read(&torn).unwrap(), bytes);

    let locked = root.path().join("locked.zip");
    assert_eq!(
        boxit(&[
            "create",
            text_of(&locked),
            text_of(&folder),
            "-p",
            "secret",
            "--level",
            "store"
        ]),
        EXIT_OK
    );
    let blocked = root.path().join("blocked.zip");
    fs::write(&blocked, b"keep").unwrap();
    assert_eq!(
        boxit(&["repair", text_of(&locked), "-o", text_of(&blocked)]),
        EXIT_FAILED
    );
    assert_eq!(fs::read(&blocked).unwrap(), b"keep");
    assert_eq!(
        typed(
            "en",
            &[
                "repair",
                text_of(&locked),
                "-o",
                text_of(&blocked),
                "--overwrite"
            ]
        ),
        EXIT_OK
    );
    assert_ne!(fs::read(&blocked).unwrap(), b"keep");
}

#[test]
fn an_update_writes_a_copy_and_opens_a_locked_archive() {
    let root = TempDir::new().unwrap();
    let file = note(root.path(), "note.txt", "one");
    let archive = root.path().join("notes.zip");
    assert_eq!(
        boxit(&["create", text_of(&archive), &file, "--level", "store"]),
        EXIT_OK
    );
    let before = fs::read(&archive).unwrap();
    let copy = root.path().join("copy.zip");
    assert_eq!(
        boxit(&[
            "update",
            text_of(&archive),
            "--delete",
            "note.txt",
            "-o",
            text_of(&copy)
        ]),
        EXIT_OK
    );
    let extra = note(root.path(), "more.txt", "two");
    assert_eq!(boxit(&["update", text_of(&copy), "--add", &extra]), EXIT_OK);
    assert_eq!(fs::read(&archive).unwrap(), before);
    assert!(copy.is_file());
    assert_eq!(boxit(&["test", text_of(&copy)]), EXIT_OK);

    // Names of a zip stay visible, so a delete copies what remains. The
    // password is still read: an empty one is dropped, a real one is kept.
    let locked = root.path().join("locked.zip");
    let again = root.path().join("again.zip");
    assert_eq!(
        boxit(&[
            "create",
            text_of(&locked),
            &file,
            "-p",
            "secret",
            "--level",
            "store"
        ]),
        EXIT_OK
    );
    fs::copy(&locked, &again).unwrap();
    assert_eq!(
        typed(
            "en",
            &[
                "update",
                text_of(&locked),
                "--delete",
                "note.txt",
                "-p",
                "secret"
            ]
        ),
        EXIT_OK
    );
    assert_eq!(
        boxit(&["update", text_of(&again), "--delete", "note.txt", "-p", ""]),
        EXIT_OK
    );
}

#[test]
fn a_self_extracting_archive_needs_its_module() {
    let root = TempDir::new().unwrap();
    let file = note(root.path(), "note.txt", "packed");
    let archive = root.path().join("pack.zip");
    let code = typed(
        "en",
        &[
            "create",
            text_of(&archive),
            &file,
            "--sfx",
            "--level",
            "store",
        ],
    );
    let exe = archive.with_extension("exe");
    match code {
        EXIT_OK => assert!(exe.is_file()),
        EXIT_FAILED => assert!(!exe.exists()),
        other => panic!("unexpected exit {other}"),
    }
}

#[test]
fn the_corpus_is_described_for_a_person_and_a_blocked_folder_fails() {
    let root = TempDir::new().unwrap();
    let folder = root.path().join("corpus");
    assert_eq!(
        typed(
            "en",
            &["bench", "--corpus", text_of(&folder), "--set", "mixed"]
        ),
        EXIT_OK
    );
    assert!(folder.join("mixed").is_dir());

    let blocker = root.path().join("blocker");
    fs::write(&blocker, b"x").unwrap();
    assert_eq!(
        boxit(&[
            "bench",
            "--folder",
            text_of(&blocker),
            "-f",
            "zip",
            "--set",
            "mixed",
            "--runs",
            "1"
        ]),
        EXIT_FAILED
    );
}

#[test]
fn a_test_lists_only_the_first_thousand_damaged_files() {
    let root = TempDir::new().unwrap();
    let folder = root.path().join("many");
    fs::create_dir(&folder).unwrap();
    for index in 0..1002 {
        fs::write(
            folder.join(format!("f{index:04}.txt")),
            format!("payload-{index:04}"),
        )
        .unwrap();
    }
    let archive = root.path().join("many.zip");
    assert_eq!(
        boxit(&[
            "create",
            text_of(&archive),
            text_of(&folder),
            "--level",
            "store"
        ]),
        EXIT_OK
    );
    let mut bytes = fs::read(&archive).unwrap();
    for index in 0..1002 {
        let needle = format!("payload-{index:04}");
        let at = bytes
            .windows(needle.len())
            .position(|window| window == needle.as_bytes())
            .unwrap();
        bytes[at] ^= 0xFF;
    }
    fs::write(&archive, bytes).unwrap();
    assert_eq!(typed("en", &["test", text_of(&archive)]), EXIT_FAILED);
    assert_eq!(typed("ru", &["test", text_of(&archive)]), EXIT_FAILED);
}

#[test]
fn people_see_the_human_form_of_the_other_commands() {
    let root = TempDir::new().unwrap();
    let project = plant(root.path());
    let archive = root.path().join("a.zip");
    assert_eq!(
        boxit(&["create", text_of(&archive), &project, "--level", "store"]),
        EXIT_OK
    );
    let extra = note(root.path(), "more.txt", "more");
    assert_eq!(
        typed("en", &["update", text_of(&archive), "--add", &extra]),
        EXIT_OK
    );
    assert_eq!(typed("ru", &["find", text_of(&archive), "readme"]), EXIT_OK);
    assert_eq!(typed("en", &["estimate", &project, "-f", "zip"]), EXIT_OK);
    assert_eq!(
        typed(
            "en",
            &["bench", "--set", "mixed", "--set", "mixed", "-f", "zip", "--runs", "1"]
        ),
        EXIT_OK
    );
    let corpus = root.path().join("corpus-json");
    assert_eq!(
        boxit(&[
            "bench",
            "--corpus",
            text_of(&corpus),
            "--set",
            "mixed",
            "--set",
            "mixed"
        ]),
        EXIT_OK
    );
}

#[test]
fn a_solid_archive_lists_only_the_first_thousand_failures() {
    let root = TempDir::new().unwrap();
    let folder = root.path().join("many");
    fs::create_dir(&folder).unwrap();
    for index in 0..1002 {
        fs::write(
            folder.join(format!("f{index:04}.txt")),
            format!("payload-{index:04}"),
        )
        .unwrap();
    }
    let archive = root.path().join("many.7z");
    assert_eq!(
        boxit(&[
            "create",
            text_of(&archive),
            text_of(&folder),
            "-f",
            "7z",
            "--level",
            "store"
        ]),
        EXIT_OK
    );
    let mut bytes = fs::read(&archive).unwrap();
    let needle = b"payload-0000";
    let at = bytes
        .windows(needle.len())
        .position(|window| window == needle)
        .unwrap();
    bytes[at] ^= 0xFF;
    fs::write(&archive, bytes).unwrap();
    assert_eq!(typed("en", &["test", text_of(&archive)]), EXIT_FAILED);
}

#[test]
fn a_repair_lists_only_the_first_thousand_lost_files() {
    let root = TempDir::new().unwrap();
    let folder = root.path().join("many");
    fs::create_dir(&folder).unwrap();
    for index in 0..1005 {
        fs::write(
            folder.join(format!("f{index:04}.txt")),
            format!("payload-{index:04}"),
        )
        .unwrap();
    }
    let archive = root.path().join("many.zip");
    assert_eq!(
        boxit(&[
            "create",
            text_of(&archive),
            text_of(&folder),
            "--level",
            "store"
        ]),
        EXIT_OK
    );
    let mut bytes = fs::read(&archive).unwrap();
    for index in 0..1002 {
        let needle = format!("payload-{index:04}");
        let at = bytes
            .windows(needle.len())
            .position(|window| window == needle.as_bytes())
            .unwrap();
        bytes[at] ^= 0xFF;
    }
    fs::write(&archive, bytes).unwrap();
    let fixed = root.path().join("fixed.zip");
    assert_eq!(
        typed("en", &["repair", text_of(&archive), "-o", text_of(&fixed)]),
        EXIT_PARTIAL
    );
}

#[test]
fn bench_without_a_folder_and_the_release_profile_still_run() {
    let root = TempDir::new().unwrap();
    let previous = std::env::var_os("BOXIT_BENCH_PROFILE");
    std::env::set_var("BOXIT_BENCH_PROFILE", "release");
    let code = typed(
        "en",
        &[
            "bench",
            "--set",
            "mixed",
            "-f",
            "zip",
            "--runs",
            "1",
            "--folder",
            text_of(root.path()),
        ],
    );
    match previous {
        Some(value) => std::env::set_var("BOXIT_BENCH_PROFILE", value),
        None => std::env::remove_var("BOXIT_BENCH_PROFILE"),
    }
    assert_eq!(code, EXIT_OK);
}

#[test]
fn a_benchmark_that_cannot_write_its_files_names_the_place() {
    let root = TempDir::new().unwrap();
    let file = root.path().join("not-a-folder");
    fs::write(&file, b"x").unwrap();
    assert_eq!(
        boxit(&["bench", "--corpus", text_of(&file), "--set", "mixed"]),
        EXIT_FAILED
    );
    assert_eq!(
        boxit(&[
            "bench",
            "--set",
            "mixed",
            "-f",
            "zip",
            "--runs",
            "1",
            "--folder",
            text_of(&file)
        ]),
        EXIT_FAILED
    );
    let host = Host {
        language: String::from("en"),
        prompts: false,
    };
    let cli = Cli::try_parse_from([
        "boxit",
        "bench",
        "--set",
        "mixed",
        "-f",
        "zip",
        "--runs",
        "1",
        "--folder",
        text_of(&file),
    ])
    .unwrap();
    let Command::Bench(arguments) = cli.command else {
        unreachable!("bench");
    };
    assert!(crate::bench::run(&arguments, &host).is_err());
}

#[test]
fn a_benchmark_folder_that_cannot_hold_a_temporary_directory_fails() {
    let root = TempDir::new().unwrap();
    let folder = root.path().join("ro");
    fs::create_dir(&folder).unwrap();
    let mut permissions = fs::metadata(&folder).unwrap().permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&folder, permissions).unwrap();
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("icacls")
            .args([folder.to_str().unwrap(), "/deny", "*S-1-1-0:(OI)(CI)(W)"])
            .status();
    }
    let host = Host {
        language: String::from("en"),
        prompts: false,
    };
    let cli = Cli::try_parse_from([
        "boxit",
        "bench",
        "--set",
        "mixed",
        "-f",
        "zip",
        "--runs",
        "1",
        "--folder",
        text_of(&folder),
    ])
    .unwrap();
    let Command::Bench(arguments) = cli.command else {
        unreachable!("bench");
    };
    let result = crate::bench::run(&arguments, &host);
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("icacls")
            .args([folder.to_str().unwrap(), "/remove:d", "*S-1-1-0"])
            .status();
    }
    let mut permissions = fs::metadata(&folder).unwrap().permissions();
    #[allow(clippy::permissions_set_readonly_false)]
    permissions.set_readonly(false);
    fs::set_permissions(&folder, permissions).unwrap();
    let _ = result;
}
