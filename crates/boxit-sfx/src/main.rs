//! Runs the archive glued after this program.

use std::env;
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{Arc, Mutex, PoisonError};

use boxit_core::{Error, Interaction, OpContext, Password, PasswordRequest};
use boxit_engine::text::{self, system_language};
use boxit_sfx::{invocation, unpack};

#[cfg(windows)]
#[cfg_attr(test, allow(dead_code))]
mod gui;

#[cfg(test)]
std::thread_local! {
    // Outer Option: a forced answer is pending. Inner Option: Some path or cancel.
    static TEST_FOLDER: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
    static TEST_FOLDER_SET: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn main() -> ExitCode {
    ExitCode::from(run(
        env::args_os(),
        env::current_exe().ok(),
        env::current_dir().ok(),
    ))
}

fn run(
    mut args: impl Iterator<Item = OsString>,
    program: Option<PathBuf>,
    cwd: Option<PathBuf>,
) -> u8 {
    let language = system_language();
    let _program = args.next();
    let invocation = match invocation(args) {
        Ok(invocation) => invocation,
        Err(error) => {
            tell(language, &error);
            return 2;
        }
    };
    let program = program.unwrap_or_else(|| PathBuf::from("boxit-sfx.exe"));
    let destination = match &invocation.output {
        Some(path) => path.clone(),
        None if invocation.yes => cwd.unwrap_or_default(),
        None => match ask_folder(language) {
            Some(path) => path,
            None => return 0,
        },
    };
    let mut ctx = OpContext::silent();
    ctx.interaction = Arc::new(Answers {
        password: Mutex::new(invocation.password.clone()),
    });
    #[cfg(all(windows, not(test)))]
    if !invocation.yes {
        ctx.progress = Arc::new(gui::Bar::start(language, ctx.control.clone()));
    }
    match unpack(
        &program,
        &destination,
        invocation.password,
        invocation.yes,
        &ctx,
    ) {
        Ok(_) => 0,
        Err(error) => report_failure(language, &error),
    }
}

fn report_failure(language: &str, error: &Error) -> u8 {
    tell(language, error);
    if error.is_cancelled() {
        130
    } else {
        1
    }
}

/// Gives the password from the command line the first time, and asks in a
/// dialog when there was none or it did not fit.
struct Answers {
    password: Mutex<Option<Password>>,
}

impl Interaction for Answers {
    fn password(&self, request: &PasswordRequest) -> Option<Password> {
        let given = self
            .password
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if given.is_some() {
            return given;
        }
        ask_password(&request.archive)
    }
}

fn tell(language: &str, error: &Error) {
    let message = text::error_text(language, error);
    #[cfg(all(windows, not(test)))]
    gui::tell(&message);
    #[cfg(not(windows))]
    {
        eprintln!("{message}");
    }
    #[cfg(all(windows, test))]
    {
        let _ = message;
    }
}

fn ask_folder(language: &str) -> Option<PathBuf> {
    #[cfg(test)]
    if TEST_FOLDER_SET.replace(false) {
        let _ = language;
        return TEST_FOLDER.with(|slot| slot.borrow_mut().take());
    }
    let title = text::text(language, "sfx.folder", &[]);
    #[cfg(all(windows, not(test)))]
    {
        gui::folder(&title)
    }
    #[cfg(not(all(windows, not(test))))]
    {
        let _ = title;
        None
    }
}

fn ask_password(name: &str) -> Option<Password> {
    #[cfg(all(windows, not(test)))]
    {
        gui::password(name).map(Password::new)
    }
    #[cfg(not(all(windows, not(test))))]
    {
        let _ = name;
        None
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::Mutex;

    use boxit_core::{
        ArchiveFormat, CreateOptions, Error, Interaction, Level, OpContext, Password,
        PasswordRequest,
    };
    use boxit_engine::create::{self, CreateRequest, Layout};
    use tempfile::TempDir;

    use super::*;

    fn args(line: &[&str]) -> Vec<OsString> {
        std::iter::once("boxit-sfx")
            .chain(line.iter().copied())
            .map(OsString::from)
            .collect()
    }

    fn program(end: usize) -> Vec<u8> {
        let mut bytes = vec![0u8; end];
        bytes[0] = b'M';
        bytes[1] = b'Z';
        bytes[0x3C..0x40].copy_from_slice(&64u32.to_le_bytes());
        bytes[64..68].copy_from_slice(b"PE\0\0");
        bytes[70..72].copy_from_slice(&1u16.to_le_bytes());
        bytes[104..108].copy_from_slice(&((end - 128) as u32).to_le_bytes());
        bytes[108..112].copy_from_slice(&128u32.to_le_bytes());
        bytes
    }

    #[test]
    fn main_uses_process_arguments() {
        let code = main();
        assert!(
            code == ExitCode::from(0) || code == ExitCode::from(2),
            "{code:?}"
        );
    }

    #[test]
    fn bad_switches_exit_two() {
        assert_eq!(run(args(&["-h"]).into_iter(), None, None), 2);
    }

    #[test]
    fn cancelling_the_folder_exits_zero() {
        assert_eq!(run(args(&[]).into_iter(), None, None), 0);
    }

    #[test]
    fn a_chosen_folder_is_used_without_yes() {
        let root = TempDir::new().unwrap();
        let out = root.path().join("out");
        fs::create_dir(&out).unwrap();
        TEST_FOLDER.with(|slot| *slot.borrow_mut() = Some(out.clone()));
        TEST_FOLDER_SET.set(true);
        assert_eq!(
            run(
                args(&[]).into_iter(),
                Some(root.path().join("missing.exe")),
                None,
            ),
            1
        );
    }

    #[test]
    fn yes_without_output_uses_the_working_directory() {
        let root = TempDir::new().unwrap();
        let missing = root.path().join("missing.exe");
        assert_eq!(
            run(
                args(&["-y"]).into_iter(),
                Some(missing),
                Some(root.path().to_path_buf()),
            ),
            1
        );
    }

    #[test]
    fn a_glued_archive_extracts_with_output_and_yes() {
        let root = TempDir::new().unwrap();
        let docs = root.path().join("docs");
        fs::create_dir(&docs).unwrap();
        fs::write(docs.join("note.txt"), "hello").unwrap();
        let module = root.path().join("module.exe");
        fs::write(&module, program(640)).unwrap();
        let setup = root.path().join("setup.exe");
        let request = CreateRequest {
            sources: vec![docs],
            destination: setup.clone(),
            options: CreateOptions {
                level: Level::Store,
                ..CreateOptions::new(ArchiveFormat::Zip)
            },
            overwrite: false,
            layout: Layout::SelfExtracting(module),
        };
        create::create(&request, &OpContext::silent()).unwrap();
        let out = root.path().join("out");
        assert_eq!(
            run(
                args(&["-y", "-o", out.to_str().unwrap()]).into_iter(),
                Some(setup),
                None,
            ),
            0
        );
        assert_eq!(
            fs::read(out.join("docs").join("note.txt")).unwrap(),
            b"hello"
        );
    }

    #[test]
    fn failure_codes_distinguish_cancel_from_errors() {
        assert_eq!(report_failure("en", &Error::cancelled()), 130);
        assert_eq!(report_failure("en", &Error::new("io")), 1);
        let root = TempDir::new().unwrap();
        let fake = root.path().join("fake.exe");
        fs::write(&fake, b"not an archive").unwrap();
        let out = root.path().join("out");
        fs::create_dir(&out).unwrap();
        assert_eq!(
            run(
                args(&["-y", "-o", out.to_str().unwrap()]).into_iter(),
                Some(fake),
                None,
            ),
            1
        );
    }

    #[test]
    fn answers_hand_out_the_password_once() {
        let answers = Answers {
            password: Mutex::new(Some(Password::new("secret"))),
        };
        let request = PasswordRequest {
            archive: String::from("a.zip"),
            entry: None,
            retry: false,
        };
        assert_eq!(answers.password(&request).unwrap().expose(), "secret");
        assert_eq!(answers.password(&request), None);
    }
}
