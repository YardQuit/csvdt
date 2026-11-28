//! The temporary copy --flexible=widest makes of an input it cannot read twice.

use std::error::Error;

/// The copy of an input, open for reading, with nothing left of it in the
/// temporary directory.
///
/// On Unix the name is removed as soon as the file is made, and the run goes
/// on through the open handle, so the copy is gone with the process however
/// it ends: a clean finish, an error, Ctrl-C, SIGKILL or SIGQUIT. On Windows
/// the file is opened to be deleted when its last handle closes, which the
/// system does for a process that is killed as well.
pub(crate) struct TempSpool {
    /// The open copy. Every reader handed out shares its position.
    file: std::fs::File,
}

impl TempSpool {
    /// A reader over the whole copy, from its start. The readers share one
    /// position, so each is read to its end before the next is asked for.
    pub(crate) fn rewound(&self) -> std::io::Result<std::fs::File> {
        use std::io::Seek;
        let mut file = self.file.try_clone()?;
        file.seek(std::io::SeekFrom::Start(0))?;
        Ok(file)
    }
}

/// How many names to try before giving up. Each carries this process's id and
/// a part nobody can predict, so a name is only ever taken by chance.
pub(crate) const SPOOL_ATTEMPTS: u32 = 8;

/// The name of the spool file for one attempt: the process's id, so a file
/// left behind can be traced to the run that left it, and 64 bits drawn from
/// the standard library's per-process random hash keys. Without that part the
/// names were the id and a count, which another account on the machine could
/// work out and create ahead of the run, all eight of them, to make
/// '--flexible=widest' fail.
pub(crate) fn spool_name(attempt: u32) -> String {
    use std::hash::BuildHasher;
    let unpredictable = std::collections::hash_map::RandomState::new()
        .hash_one((attempt, std::time::SystemTime::now()));
    format!("csvdt-widest-{}-{unpredictable:016x}.csv", std::process::id())
}

/// Creates the file the spool will be copied into, open for reading and
/// writing, and leaves no name for it once this returns.
///
/// The system temporary directory is shared with every other account on the
/// machine, so two things matter beyond simply opening a file:
///
///   * create_new, so an existing path is refused rather than written through.
///     Plain create follows a symlink left at the name csvdt is going to use,
///     which would have csvdt overwrite whatever the symlink points at.
///   * mode 0600 on Unix, because the default 0644 would publish the whole
///     input to every account on the machine, and this input is often a log.
///
/// Outside Windows the name is removed straight after, and the file lives on
/// for as long as a handle to it is open. On Windows a file cannot lose its
/// name while open, so it is opened to be deleted when the last handle to it
/// closes instead.
pub(crate) fn create_spool_file(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create_new(true);

    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_DELETE_ON_CLOSE);
    }

    let file = options.open(path)?;
    // Some network and FUSE file systems refuse to unlink a file that is
    // open. Closing it first lets the name go, so the run stops with nothing
    // left behind rather than an empty file.
    #[cfg(not(windows))]
    if let Err(error) = std::fs::remove_file(path) {
        drop(file);
        let _ = std::fs::remove_file(path);
        return Err(error);
    }
    Ok(file)
}

/// The environment variable that moves the temporary directory here.
///
/// Named rather than assumed, because the two families disagree and the advice
/// is worthless where it is wrong: std::env::temp_dir reads TMPDIR on Unix and
/// TMP then TEMP on Windows, so a Windows reader told to "set TMPDIR" would set
/// something nothing reads and get the same error again. The
/// remaining platforms fall back to the Unix spelling, which is what
/// temp_dir's own fallback path does.
#[cfg(windows)]
pub(crate) const TEMP_DIRECTORY_VARIABLE: &str = "TMP or TEMP";
/// The same, everywhere else.
#[cfg(not(windows))]
pub(crate) const TEMP_DIRECTORY_VARIABLE: &str = "TMPDIR";

/// Copies a reader to a temporary file so it can be read twice.
/// --flexible=widest has to count before it pads, and neither standard input
/// nor a pipe named as a file can be rewound.
pub(crate) fn spool(mut input: impl std::io::Read) -> Result<TempSpool, Box<dyn Error>> {
    let directory = std::env::temp_dir();
    let mut refusal = None;

    for attempt in 1..=SPOOL_ATTEMPTS {
        // A taken name costs a second try rather than the run.
        let path = directory.join(spool_name(attempt));
        match create_spool_file(&path) {
            Ok(mut file) => {
                // A failed copy would surface as a bare OS error, "No space
                // left on device (os error 28)", with no mention of the spool or
                // where it was, which open_input exists to avoid.
                if let Err(error) = std::io::copy(&mut input, &mut file) {
                    return Err(format!(
                        "could not copy the input to a temporary file in {}, which \
                         '--flexible=widest' reads twice: {}",
                        crate::shown::shown_path(&directory), error).into());
                }
                return Ok(TempSpool { file });
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                refusal = Some(error);
            }
            Err(error) => return Err(format!(
                "could not create a temporary file for '--flexible=widest' \
                 in {}: {}. That mode reads its input twice, and a pipe \
                 cannot be rewound, so it needs one. Set {} to a \
                 directory csvdt can write.",
                crate::shown::shown_path(&directory), error, TEMP_DIRECTORY_VARIABLE).into()),
        }
    }

    Err(format!(
        "could not create a temporary file for '--flexible=widest' in {}: \
         every name csvdt tried was already taken ({}). That mode reads its \
         input twice, and a pipe cannot be rewound, so it needs one. Set {} \
         to a directory csvdt can write; a run leaves no such file behind, \
         so the 'csvdt-widest-*' files there were put there by something \
         else.",
        crate::shown::shown_path(&directory),
        refusal
            .map(|error| error.to_string())
            .unwrap_or_else(|| "no reason given".to_string()),
        TEMP_DIRECTORY_VARIABLE,
    )
    .into())
}
