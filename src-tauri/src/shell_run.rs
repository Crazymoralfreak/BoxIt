//! Explorer actions. Registration stays headless; archive operations share
//! the application's queue, with a compact window per invocation.

use boxit_core::{ArchiveFormat, CreateOptions, Error, Result};
use boxit_engine::create::{self, CreateRequest, Layout};
use boxit_engine::jobs::JobKind;
use boxit_engine::settings::ExtractPlace;
use boxit_engine::{budget, fsx, tasks, Engine};
use serde::Serialize;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::shell;

pub fn registration(action: &str) -> i32 {
    let outcome = match action {
        "register" => shell::register(&shell::program()),
        "unregister" => shell::unregister(),
        _ => return 2,
    };
    match outcome {
        Ok(()) => 0,
        Err(error) => {
            tracing::warn!(action, "the menu action failed: {error}");
            1
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Action {
    Dialog,
    Pack(ArchiveFormat),
    Extract(ExtractPlace),
    Email,
}

pub struct Request {
    action: Action,
    files: Vec<PathBuf>,
}

#[derive(Default, Serialize)]
pub struct Started {
    sources: Vec<String>,
    jobs: Vec<u64>,
}

impl Request {
    pub fn parse(args: &[OsString], folder: Option<&Path>) -> Option<Self> {
        if args.get(1)? != "--shell" || args.len() < 4 {
            return None;
        }
        let action = match args[2].to_str()? {
            "add-dialog" => Action::Dialog,
            "add" | "add-zip" => Action::Pack(ArchiveFormat::Zip),
            "add-7z" => Action::Pack(ArchiveFormat::SevenZ),
            "extract-here" => Action::Extract(ExtractPlace::Beside),
            "extract-to" => Action::Extract(ExtractPlace::Named),
            "email" => Action::Email,
            _ => return None,
        };
        let files = args[3..]
            .iter()
            .map(PathBuf::from)
            .map(|path| match folder {
                Some(base) if path.is_relative() => base.join(path),
                _ => path,
            })
            .collect();
        Some(Self { action, files })
    }

    pub fn dialog(&self) -> bool {
        self.action == Action::Dialog
    }

    pub fn start(self, engine: &Engine, label: &str) -> Result<Started> {
        let owner = || Some(label.to_owned());
        let mut started = Started::default();
        match self.action {
            Action::Dialog => {
                started.sources = self.files.iter().map(|file| fsx::display(file)).collect();
            }
            Action::Extract(place) => {
                for path in self.files {
                    let folder = tasks::destination_for(&path, place, "");
                    started
                        .jobs
                        .push(tasks::extract_path(&engine.jobs, path, folder, owner()));
                }
            }
            Action::Pack(format) => {
                let destination = tasks::archive_for(&self.files, format)
                    .ok_or_else(|| Error::new("nothingToAdd"))?;
                let request = CreateRequest {
                    sources: self.files,
                    destination,
                    options: CreateOptions::new(format),
                    overwrite: false,
                    layout: Layout::Whole,
                };
                started
                    .jobs
                    .push(tasks::create_for(&engine.jobs, request, owner()));
            }
            Action::Email => {
                let destination = engine
                    .paths
                    .temp()
                    .join(format!("mail-{}.zip", fsx::unique_suffix()));
                let shown = fsx::display(&destination);
                let request = CreateRequest {
                    sources: self.files,
                    destination,
                    options: CreateOptions::new(ArchiveFormat::Zip),
                    overwrite: false,
                    layout: Layout::Whole,
                };
                started.jobs.push(engine.jobs.spawn_for(
                    owner(),
                    JobKind::Create,
                    &shown,
                    None,
                    move |ticket| {
                        let result = create::create(&request, &ticket.context(budget::system(0)))?;
                        send_mail(&request.destination)?;
                        Ok(serde_json::json!(result))
                    },
                ));
            }
        }
        Ok(started)
    }
}

#[cfg(not(windows))]
fn send_mail(_archive: &Path) -> Result<()> {
    Err(Error::new("shellFailed"))
}

#[cfg(windows)]
fn send_mail(archive: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    // Simple MAPI. The wide entry point takes UTF-16 paths.
    #[repr(C)]
    struct FileDesc {
        reserved: u32,
        flags: u32,
        position: u32,
        path: *const u16,
        name: *const u16,
        kind: *mut std::ffi::c_void,
    }
    #[repr(C)]
    struct Message {
        reserved: u32,
        subject: *const u16,
        note: *const u16,
        kind: *const u16,
        date: *const u16,
        conversation: *const u16,
        flags: u32,
        originator: *mut std::ffi::c_void,
        recip_count: u32,
        recips: *mut std::ffi::c_void,
        file_count: u32,
        files: *mut FileDesc,
    }
    type SendMail = unsafe extern "system" fn(usize, isize, *const Message, u32, u32) -> u32;
    let module = unsafe {
        windows::Win32::System::LibraryLoader::LoadLibraryW(windows::core::w!("mapi32.dll"))
    }
    .map_err(|error| boxit_core::Error::new("shellFailed").detail(error.to_string()))?;
    let symbol = unsafe {
        windows::Win32::System::LibraryLoader::GetProcAddress(
            module,
            windows::core::s!("MAPISendMailW"),
        )
    };
    let Some(symbol) = symbol else {
        return Err(boxit_core::Error::new("shellFailed"));
    };
    let send: SendMail = unsafe { std::mem::transmute(symbol) };
    let path: Vec<u16> = archive
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let name: Vec<u16> = archive
        .file_name()
        .unwrap_or_default()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let subject: Vec<u16> = "BoxIt\0".encode_utf16().collect();
    let mut file = FileDesc {
        reserved: 0,
        flags: 0,
        position: u32::MAX,
        path: path.as_ptr(),
        name: name.as_ptr(),
        kind: std::ptr::null_mut(),
    };
    let message = Message {
        reserved: 0,
        subject: subject.as_ptr(),
        note: std::ptr::null(),
        kind: std::ptr::null(),
        date: std::ptr::null(),
        conversation: std::ptr::null(),
        flags: 0,
        originator: std::ptr::null_mut(),
        recip_count: 0,
        recips: std::ptr::null_mut(),
        file_count: 1,
        files: std::ptr::addr_of_mut!(file),
    };
    // MAPI_DIALOG asks the user who to send it to.
    let code = unsafe { send(0, 0, std::ptr::from_ref(&message), 8, 0) };
    // 0 is success, 1 is the user cancelling the dialog.
    if code == 0 || code == 1 {
        Ok(())
    } else {
        Err(boxit_core::Error::new("shellFailed").detail(format!("MAPI {code}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use boxit_engine::jobs::JobState;
    use boxit_engine::Paths;
    use std::fs;

    #[test]
    fn explorer_keeps_the_action_and_every_path() {
        let base = Path::new("Проекты");
        for (flag, action) in [
            ("add", Action::Pack(ArchiveFormat::Zip)),
            ("add-zip", Action::Pack(ArchiveFormat::Zip)),
            ("add-7z", Action::Pack(ArchiveFormat::SevenZ)),
            ("add-dialog", Action::Dialog),
            ("extract-here", Action::Extract(ExtractPlace::Beside)),
            ("extract-to", Action::Extract(ExtractPlace::Named)),
            ("email", Action::Email),
        ] {
            let args = ["BoxIt.exe", "--shell", flag, "Мой архив.zip", "A B"].map(OsString::from);
            let request = Request::parse(&args, Some(base)).unwrap();
            assert_eq!(request.action, action);
            assert_eq!(
                request.files,
                [base.join("Мой архив.zip"), base.join("A B")]
            );
            assert!(Request::parse(&args[..3], None).is_none());
        }
        let args = ["BoxIt.exe", "--shell", "register", "a"].map(OsString::from);
        assert!(Request::parse(&args, None).is_none());
    }

    #[test]
    fn successive_explorer_requests_share_jobs_but_not_their_windows() {
        let root = std::env::temp_dir().join(format!("boxit-menu-{}", fsx::unique_suffix()));
        let engine = Engine::open(Paths::at(root.join("data"))).unwrap();
        fs::write(root.join("Мой файл.txt"), b"abc").unwrap();
        let launch = |args: &[&str], label: &str| {
            let args: Vec<_> = args.iter().map(OsString::from).collect();
            Request::parse(&args, Some(&root))
                .unwrap()
                .start(&engine, label)
                .unwrap()
        };
        let pack = ["BoxIt.exe", "--shell", "add-zip", "Мой файл.txt"];
        let first = launch(&pack, "operation-a");
        let repeat = launch(&pack, "operation-b");
        let created = engine.jobs.wait(first.jobs[0]).unwrap();
        assert_eq!(created.owner.as_deref(), Some("operation-a"));
        assert_eq!(created.state, JobState::Done, "{:?}", created.error);
        let collision = engine.jobs.wait(repeat.jobs[0]).unwrap();
        assert_eq!(collision.owner.as_deref(), Some("operation-b"));
        assert_eq!(collision.error.unwrap().code, "exists");

        let mut args = ["BoxIt.exe", "--shell", "add-dialog", "Мой файл.zip"];
        let dialog = launch(&args, "operation-c");
        assert_eq!(dialog.jobs.len(), 0);
        assert_eq!(dialog.sources, [fsx::display(&root.join("Мой файл.zip"))]);
        args[2] = "extract-to";
        let extraction = launch(&args, "operation-d");
        let extracted = engine.jobs.wait(extraction.jobs[0]).unwrap();
        assert_eq!(extracted.state, JobState::Done, "{:?}", extracted.error);
        assert_eq!(extracted.owner.as_deref(), Some("operation-d"));
        assert_eq!(
            fs::read(root.join("Мой файл/Мой файл.txt")).unwrap(),
            b"abc"
        );
        fs::remove_dir_all(root).unwrap();
    }
}
