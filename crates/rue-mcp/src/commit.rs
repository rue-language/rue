//! Writing a checked edit to the real tree.
//!
//! A script, a single call with `commit` and the MCP server all write
//! through [`commit_files`]. An edit was checked against a program read some
//! time ago, so before its first rename the commit verifies, under a lock
//! every commit takes, that every source of that program, edited or only
//! read, still holds what was analysed.

use crate::semantic::{Refusal, display_path};
use serde_json::json;
use std::collections::BTreeSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::{Duration, Instant};

/// A file and its bytes.
pub(crate) type Contents<'a> = (&'a Path, &'a [u8]);

/// How long a commit waits for another commit to the same directory.
const LOCK_WAIT: Duration = Duration::from_secs(10);

/// A file being prepared is named `.rue-tool-<pid>-<six letters or
/// digits>.rue-tool-tmp`, after the process preparing it.
const TEMPORARY_PREFIX: &str = ".rue-tool-";
const TEMPORARY_SUFFIX: &str = ".rue-tool-tmp";
const TEMPORARY_RANDOM: usize = 6;

/// How old a prepared file must be before a later commit may remove it. A
/// commit prepares and renames well within this, so a file whose process
/// only looks dead (it runs in another pid namespace) is left alone.
const LEFTOVER_AGE: Duration = Duration::from_secs(60);

/// Files a refusal names; the rest are counted.
const SHOWN_FILES: usize = 50;

/// Replace `changes`, files under `root_dir`, with their new bytes, and then
/// remove the files `removed`, which are among `sources`.
/// `sources` is every file of the analysed program as it was analysed; a
/// change to a file that is not one of them creates it, and is refused as
/// `stale` when something is there by now. New files go first, so that
/// no file names one that is not there yet.
///
/// The order is what makes it safe. Under the lock, every new file is
/// prepared beside its target; then every source is compared with the
/// disk, the files about to be replaced last; then the prepared files are
/// renamed into place. A source that differs refuses the commit as `stale`
/// with nothing written. Other commits are excluded by the lock; an editor,
/// which takes none, can only slip in between the comparison and the rename.
///
/// `claim` is asked once the files are prepared and may still refuse (a
/// cancelled request). `interrupted` abandons the commit until then,
/// removing what was prepared; renames that have begun finish.
pub(crate) fn commit_files(
    root_dir: &Path,
    changes: &[Contents],
    removed: &[&Path],
    sources: &[Contents],
    claim: &dyn Fn() -> bool,
    interrupted: &dyn Fn() -> bool,
) -> Result<(), Refusal> {
    let _signals = defer_signals();
    let _lock = lock(root_dir, interrupted)?;
    sweep_leftovers(
        changes.iter().filter_map(|(path, _)| path.parent()),
        LEFTOVER_AGE,
    );
    let abandoned = || {
        Refusal::new(
            "interrupted",
            "interrupted while preparing the commit; nothing was written",
        )
    };
    let io = |path: &Path, error: &std::io::Error, written: &str| {
        Refusal::new(
            "io",
            format!("{}: {error}; {written} written", display_path(path)),
        )
    };
    let known = sources
        .iter()
        .map(|(path, _)| *path)
        .collect::<BTreeSet<_>>();
    let (created, replacing): (Vec<_>, Vec<_>) =
        changes.iter().partition(|(path, _)| !known.contains(path));
    // Dropping a prepared file removes it.
    let mut prepared = Vec::new();
    for (path, contents) in created.iter().chain(&replacing) {
        if interrupted() {
            return Err(abandoned());
        }
        let file = prepare(path, contents).map_err(|error| io(path, &error, "nothing was"))?;
        prepared.push((*path, file));
    }
    flush_drives(prepared.iter().map(|(_, file)| file.as_file()))
        .map_err(|error| io(root_dir, &error, "nothing was"))?;
    if interrupted() {
        return Err(abandoned());
    }
    if !claim() {
        return Err(Refusal::new(
            "cancelled",
            "the request was cancelled; nothing was written",
        ));
    }
    let replaced = changes
        .iter()
        .map(|(path, _)| *path)
        .collect::<BTreeSet<_>>();
    let (last, first): (Vec<_>, Vec<_>) = sources
        .iter()
        .partition(|(path, _)| replaced.contains(path));
    let stale = first
        .iter()
        .chain(&last)
        .filter(|(path, analysed)| std::fs::read(path).ok().as_deref() != Some(*analysed))
        .map(|(path, _)| *path)
        .chain(
            created
                .iter()
                .map(|(path, _)| *path)
                .filter(|path| path.symlink_metadata().is_ok()),
        )
        .map(display_path)
        .collect::<Vec<_>>();
    if !stale.is_empty() {
        return Err(Refusal::new(
            "stale",
            format!(
                "{} changed on disk since the program was analysed; nothing was written. Run it again",
                if stale.len() == 1 { stale[0].clone() } else { format!("{} files", stale.len()) }
            ),
        )
        .with(json!({"count": stale.len(), "files": stale.iter().take(SHOWN_FILES).collect::<Vec<_>>()})));
    }
    let total = prepared.len();
    let mut written = Vec::new();
    for (path, file) in prepared {
        let persisted = if known.contains(path) {
            file.persist(path)
        } else {
            file.persist_noclobber(path)
        };
        if let Err(error) = persisted {
            let count = written.len();
            return Err(io(
                path,
                &error.error,
                &format!("{count} of {total} files were"),
            )
            .with(json!({"written": written.iter().take(SHOWN_FILES).collect::<Vec<_>>()})));
        }
        written.push(display_path(path));
    }
    // Last: whatever stops the process before this, what the changed files
    // name is there.
    for path in removed {
        std::fs::remove_file(path).map_err(|error| {
            Refusal::new(
                "io",
                format!(
                    "{}: {error}; every changed file was written, and this one should be removed",
                    display_path(path)
                ),
            )
        })?;
    }
    Ok(())
}

/// A temporary file beside `path` holding `contents`, with `path`'s mode
/// and, where the process may set them, its owner and group: renaming it
/// over `path` replaces the file without changing its metadata.
fn prepare(path: &Path, contents: &[u8]) -> std::io::Result<tempfile::NamedTempFile> {
    let directory = path.parent().unwrap_or(Path::new("."));
    let name = format!("{TEMPORARY_PREFIX}{}-", std::process::id());
    let mut builder = tempfile::Builder::new();
    builder
        .prefix(&name)
        .suffix(TEMPORARY_SUFFIX)
        .rand_bytes(TEMPORARY_RANDOM);
    // A new file gets the mode any program gives one, less the umask.
    #[cfg(unix)]
    if !path.exists() {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o666));
    }
    let mut temporary = builder.tempfile_in(directory)?;
    temporary.write_all(contents)?;
    to_drive(temporary.as_file())?;
    if let Ok(metadata) = std::fs::metadata(path) {
        std::fs::set_permissions(temporary.path(), metadata.permissions())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            // Only a privileged process may give a file away; otherwise the
            // owner is already this process's.
            let _ = std::os::unix::fs::fchown(
                temporary.as_file(),
                Some(metadata.uid()),
                Some(metadata.gid()),
            );
        }
    }
    Ok(temporary)
}

/// Have the system hand `file` to its drive. Where that is not yet to say
/// that the drive has stored it, [`flush_drives`] sees to the rest.
fn to_drive(file: &std::fs::File) -> std::io::Result<()> {
    #[cfg(target_vendor = "apple")]
    {
        use std::os::fd::AsRawFd;
        loop {
            // SAFETY: the descriptor is open for as long as `file` is.
            if unsafe { libc::fsync(file.as_raw_fd()) } == 0 {
                return Ok(());
            }
            let error = std::io::Error::last_os_error();
            if error.kind() != std::io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }
    #[cfg(not(target_vendor = "apple"))]
    {
        file.sync_all()
    }
}

/// Have the drives store what [`to_drive`] gave them, before any of it is
/// renamed over a file. On macOS `sync_all` empties the drive's whole cache,
/// which takes milliseconds: once for each drive does for all its files.
fn flush_drives<'a>(files: impl Iterator<Item = &'a std::fs::File>) -> std::io::Result<()> {
    #[cfg(target_vendor = "apple")]
    {
        use std::os::unix::fs::MetadataExt;
        let mut flushed = BTreeSet::new();
        for file in files {
            if flushed.insert(file.metadata()?.dev()) {
                file.sync_all()?;
            }
        }
    }
    #[cfg(not(target_vendor = "apple"))]
    let _ = files;
    Ok(())
}

/// Hold the commit lock of `directory`, the directory of a program's root:
/// an exclusive advisory lock on the directory itself, which no rename
/// replaces and which creates no file. It is released when the returned
/// file closes, the process's exit included.
fn lock(directory: &Path, interrupted: &dyn Fn() -> bool) -> Result<std::fs::File, Refusal> {
    let file = std::fs::File::open(directory)
        .map_err(|error| Refusal::new("io", format!("{}: {error}", directory.display())))?;
    let started = Instant::now();
    let mut told = false;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::WouldBlock) => {}
            Err(std::fs::TryLockError::Error(error)) => {
                return Err(Refusal::new(
                    "io",
                    format!("locking {}: {error}", directory.display()),
                ));
            }
        }
        if interrupted() {
            return Err(Refusal::new(
                "interrupted",
                "interrupted while waiting to commit; nothing was written",
            ));
        }
        if started.elapsed() > LOCK_WAIT {
            return Err(Refusal::new(
                "locked",
                format!(
                    "another commit to {} held its lock for {} seconds; nothing was written",
                    directory.display(),
                    LOCK_WAIT.as_secs()
                ),
            ));
        }
        if !told {
            let _ = writeln!(
                std::io::stderr(),
                "rue-tool: waiting for another commit to {}",
                directory.display()
            );
            told = true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The pid in the name of a file [`prepare`] made, if it is one: the whole
/// name must have the shape, so a user's own `.rue-tool-...` file is not
/// mistaken for one.
fn preparing_pid(name: &str) -> Option<i32> {
    let (pid, random) = name
        .strip_prefix(TEMPORARY_PREFIX)?
        .strip_suffix(TEMPORARY_SUFFIX)?
        .split_once('-')?;
    let shaped = !pid.is_empty()
        && pid.bytes().all(|byte| byte.is_ascii_digit())
        && random.len() == TEMPORARY_RANDOM
        && random.bytes().all(|byte| byte.is_ascii_alphanumeric());
    shaped
        .then(|| pid.parse().ok())
        .flatten()
        .filter(|pid| *pid > 0)
}

/// Remove the files a killed commit left in `directories`: those of a
/// process that no longer runs, at least `age` old. Called under the lock.
fn sweep_leftovers<'a>(directories: impl IntoIterator<Item = &'a Path>, age: Duration) {
    for directory in directories.into_iter().collect::<BTreeSet<_>>() {
        let Ok(entries) = std::fs::read_dir(directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let Some(pid) = entry.file_name().to_str().and_then(preparing_pid) else {
                continue;
            };
            let old = entry.metadata().is_ok_and(|metadata| {
                metadata.is_file()
                    && metadata
                        .modified()
                        .is_ok_and(|modified| modified.elapsed().is_ok_and(|since| since >= age))
            });
            // SAFETY: signal 0 only asks whether the process exists.
            let gone = unsafe { libc::kill(pid, 0) } != 0
                && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
            if old && gone {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}

// --- Signals -----------------------------------------------------------

/// What SIGINT, SIGTERM and SIGHUP must respect.
struct Signals {
    /// Commits in progress: a signal waits for them.
    committing: usize,
    /// Directories removed before the process ends: a script's private copy,
    /// and where a build goes.
    copies: Vec<PathBuf>,
    /// The script processes a server runs, which end before it does.
    scripts: Vec<u32>,
    /// The compilers it runs, each the leader of its own process group.
    compilers: Vec<u32>,
}

static SIGNALS: Mutex<Signals> = Mutex::new(Signals {
    committing: 0,
    copies: Vec::new(),
    scripts: Vec::new(),
    compilers: Vec::new(),
});

/// How long a process that was signalled during a commit may take to report
/// the commit's result.
const REPORT_GRACE: Duration = Duration::from_secs(1);

/// The signal that arrived during a commit, or 0.
static PENDING: AtomicI32 = AtomicI32::new(0);

/// The write end of the pipe the signal handler reports on.
static SIGNAL_PIPE: AtomicI32 = AtomicI32::new(-1);

fn signals() -> std::sync::MutexGuard<'static, Signals> {
    SIGNALS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Where the C library keeps this thread's `errno`.
fn errno() -> *mut libc::c_int {
    // SAFETY: both only return the address of a thread-local.
    unsafe {
        #[cfg(target_os = "linux")]
        return libc::__errno_location();
        #[cfg(not(target_os = "linux"))]
        return libc::__error();
    }
}

extern "C" fn on_signal(signal: libc::c_int) {
    let byte = signal as u8;
    // SAFETY: write(2) is async-signal-safe and the byte outlives the call;
    // the interrupted code must find `errno` as it was.
    unsafe {
        let saved = *errno();
        libc::write(
            SIGNAL_PIPE.load(Ordering::SeqCst),
            (&raw const byte).cast(),
            1,
        );
        *errno() = saved;
    }
}

/// End the process by `signal`, as the signal's default action would.
fn die(signal: i32) -> ! {
    // SAFETY: restoring the default action and raising it ends the process.
    unsafe {
        libc::signal(signal, libc::SIG_DFL);
        libc::raise(signal);
        libc::_exit(128 + signal)
    }
}

/// Act on SIGINT, SIGTERM and SIGHUP in a thread rather than in a signal
/// handler: end the process as they would, but after a commit in progress,
/// and removing a script's private copy. A signal the process was started
/// to ignore stays ignored.
pub(crate) fn handle_signals() {
    let mut ends = [0; 2];
    // SAFETY: `ends` has room for the two descriptors, which are then this
    // function's to configure: no child inherits them, and a handler never
    // blocks on a full pipe.
    unsafe {
        if libc::pipe(ends.as_mut_ptr()) != 0 {
            return;
        }
        for end in ends {
            libc::fcntl(end, libc::F_SETFD, libc::FD_CLOEXEC);
        }
        libc::fcntl(ends[1], libc::F_SETFL, libc::O_NONBLOCK);
    }
    SIGNAL_PIPE.store(ends[1], Ordering::SeqCst);
    let read = ends[0];
    std::thread::spawn(move || {
        loop {
            let mut byte = 0u8;
            // SAFETY: reads at most one byte into `byte`.
            match unsafe { libc::read(read, (&raw mut byte).cast(), 1) } {
                1 => {}
                -1 if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted => {
                    continue;
                }
                _ => return,
            }
            let state = signals();
            if state.committing > 0 {
                // The commit sees it, and the process ends once the commit
                // is over and reported (`end_if_signalled`), or shortly
                // after if nobody reads the report. Further signals wait in
                // the pipe and change nothing.
                PENDING.store(i32::from(byte), Ordering::SeqCst);
                drop(state);
                while signals().committing > 0 {
                    std::thread::sleep(Duration::from_millis(10));
                }
                std::thread::sleep(REPORT_GRACE);
                end_if_signalled();
                continue;
            }
            // Holding the state: no commit can begin.
            state.clean();
            die(i32::from(byte));
        }
    });
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        // SAFETY: the handler only writes one byte to a pipe.
        unsafe {
            if libc::signal(signal, on_signal as *const () as libc::sighandler_t) == libc::SIG_IGN {
                libc::signal(signal, libc::SIG_IGN);
            }
        }
    }
}

/// Remove `copy` when a signal ends the process.
pub(crate) fn remove_on_signal(copy: &Path) {
    signals().copies.push(copy.to_path_buf());
}

/// A temporary directory that is also removed when a signal ends the process.
pub(crate) struct Temporary {
    directory: Option<tempfile::TempDir>,
    path: PathBuf,
}

/// Create one whose name starts with `prefix`. A signal that has begun to end
/// the process holds the lock to the end, so none is created after that.
pub(crate) fn temporary(prefix: &str) -> std::io::Result<Temporary> {
    let mut state = signals();
    let directory = tempfile::Builder::new().prefix(prefix).tempdir()?;
    let path = directory.path().to_path_buf();
    state.copies.push(path.clone());
    Ok(Temporary {
        directory: Some(directory),
        path,
    })
}

impl Temporary {
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Temporary {
    fn drop(&mut self) {
        drop(self.directory.take());
        signals().copies.retain(|copy| *copy != self.path);
    }
}

/// End the compiler `id` and what it started when a signal ends this
/// process, until it is dropped.
pub(crate) struct Compiler(u32);

pub(crate) fn compiler(id: u32) -> Compiler {
    signals().compilers.push(id);
    Compiler(id)
}

impl Drop for Compiler {
    fn drop(&mut self) {
        signals().compilers.retain(|id| *id != self.0);
    }
}

/// End the script process `id` and remove `directory` when a signal ends
/// this process, until it is dropped.
pub(crate) fn end_on_signal(id: u32, directory: &Path) -> Script {
    let mut state = signals();
    state.scripts.push(id);
    state.copies.push(directory.to_path_buf());
    Script {
        id,
        directory: directory.to_path_buf(),
    }
}

pub(crate) struct Script {
    id: u32,
    directory: PathBuf,
}

impl Drop for Script {
    fn drop(&mut self) {
        let mut state = signals();
        state.scripts.retain(|id| *id != self.id);
        state.copies.retain(|copy| *copy != self.directory);
    }
}

impl Signals {
    /// Leave nothing behind as the process ends.
    fn clean(&self) {
        crate::semantic::end();
        for id in &self.scripts {
            interrupt(*id);
        }
        for id in &self.compilers {
            // SAFETY: a negative pid names the group the child leads, which
            // is not yet reaped.
            unsafe {
                libc::kill(-(*id.min(&(i32::MAX as u32)) as libc::pid_t), libc::SIGTERM);
            }
        }
        for copy in &self.copies {
            // A script that is ending may still write there.
            for _ in 0..20 {
                if std::fs::remove_dir_all(copy).is_ok() || !copy.exists() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
        }
    }
}

/// Ask the process `id`, a script this server started, to end.
pub(crate) fn interrupt(id: u32) {
    // SAFETY: a positive pid names only the child, which is not yet reaped.
    unsafe {
        libc::kill(id.min(i32::MAX as u32) as libc::pid_t, libc::SIGTERM);
    }
}

/// Whether a signal is waiting for a commit to end.
pub(crate) fn signalled() -> bool {
    PENDING.load(Ordering::SeqCst) != 0
}

/// End the process if a signal arrived during a commit that has ended.
/// Called once the commit's result has been reported.
pub(crate) fn end_if_signalled() {
    let state = signals();
    let signal = PENDING.load(Ordering::SeqCst);
    if signal != 0 && state.committing == 0 {
        state.clean();
        die(signal);
    }
}

/// Makes signals wait until it is dropped.
pub(crate) struct Deferred;

pub(crate) fn defer_signals() -> Deferred {
    signals().committing += 1;
    Deferred
}

impl Drop for Deferred {
    fn drop(&mut self) {
        signals().committing -= 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A save that lands while the new files are being prepared, which can
    /// take long, is noticed: the comparison comes after the preparation.
    #[test]
    fn a_save_during_the_preparation_is_stale() {
        for saved in ["edited.rue", "read.rue"] {
            let directory = tempfile::tempdir().unwrap();
            let root = std::fs::canonicalize(directory.path()).unwrap();
            let (edited, read) = (root.join("edited.rue"), root.join("read.rue"));
            std::fs::write(&edited, "old").unwrap();
            std::fs::write(&read, "dependency").unwrap();
            let commit = |claim: &dyn Fn() -> bool| {
                commit_files(
                    &root,
                    &[(&edited, b"new")],
                    &[],
                    &[(&edited, b"old"), (&read, b"dependency")],
                    claim,
                    &|| false,
                )
            };
            // The claim is asked once every file is prepared.
            let refusal = commit(&|| {
                assert_eq!(std::fs::read_dir(&root).unwrap().count(), 3);
                std::fs::write(root.join(saved), "user edit").unwrap();
                true
            })
            .unwrap_err()
            .into_value();
            assert_eq!(refusal["refused"], "stale", "{saved}");
            assert_eq!(refusal["detail"]["count"], 1, "{saved}");
            assert_eq!(std::fs::read(root.join(saved)).unwrap(), b"user edit");
            assert_eq!(std::fs::read_dir(&root).unwrap().count(), 2, "{saved}");
            // As analysed again, it commits; a cancelled request does not.
            std::fs::write(&edited, "old").unwrap();
            std::fs::write(&read, "dependency").unwrap();
            let refusal = commit(&|| false).unwrap_err().into_value();
            assert_eq!(refusal["refused"], "cancelled");
            assert_eq!(std::fs::read(&edited).unwrap(), b"old");
            assert!(commit(&|| true).is_ok());
            assert_eq!(std::fs::read(&edited).unwrap(), b"new");
        }
    }
}
