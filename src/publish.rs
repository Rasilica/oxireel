//! Creates outputs without overwriting anything or leaving partial files behind.
use std::{
    fs,
    io::{self, Error, ErrorKind},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU32, Ordering},
};

/// Lets `produce` write into a private directory beside `output`, then hard links the
/// finished file into place. Linking fails, rather than replaces, if `output` exists.
pub(crate) fn publish(
    output: &Path,
    produce: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<()> {
    let name = output
        .file_name()
        .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "output must name a file"))?;
    let parent = output
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()
        .map_err(|error| context("cannot open output directory", error))?;
    let target = parent.join(name);
    // Fails early; `hard_link` below is what closes the race.
    if target.symlink_metadata().is_ok() {
        return Err(Error::new(
            ErrorKind::AlreadyExists,
            "output already exists",
        ));
    }
    let temp = TempDir::new(&parent)?;
    let partial = temp.0.join("partial.mp4");
    produce(&partial)?;
    fs::hard_link(&partial, &target).map_err(|error| context("cannot create output", error))
}

/// Creates the directory `output` and removes it again if `run` fails.
pub(crate) fn in_new_directory(
    output: &Path,
    run: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<()> {
    fs::create_dir(output)?;
    let result = output.canonicalize().and_then(|path| run(&path));
    if let Err(error) = result {
        if let Err(cleanup) = fs::remove_dir_all(output) {
            return Err(Error::new(
                error.kind(),
                format!("{error}; failed to clean output: {cleanup}"),
            ));
        }
        return Err(error);
    }
    Ok(())
}

/// A directory only the current user can enter, removed with its contents on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(parent: &Path) -> io::Result<Self> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        #[cfg(unix)]
        let mut builder = fs::DirBuilder::new();
        #[cfg(not(unix))]
        let builder = fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        loop {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = parent.join(format!(".oxireel-{}-{id}", std::process::id()));
            match builder.create(&path) {
                Ok(()) => return Ok(Self(path)),
                // Left over from an earlier process with the same id: try the next name.
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(error) => return Err(context("cannot create temporary directory", error)),
            }
        }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            eprintln!("oxireel: could not remove temporary directory: {error}");
        }
    }
}

fn context(what: &str, error: io::Error) -> io::Error {
    Error::new(error.kind(), format!("{what}: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh directory that is removed on drop.
    fn scratch() -> TempDir {
        TempDir::new(&std::env::temp_dir()).unwrap()
    }

    fn entries(dir: &Path) -> usize {
        fs::read_dir(dir).unwrap().count()
    }

    #[test]
    fn publish_links_the_finished_file_and_removes_the_temp_directory() {
        let dir = scratch();
        let output = dir.0.join("out.mp4");
        publish(&output, |partial| fs::write(partial, b"done")).unwrap();
        assert_eq!(fs::read(&output).unwrap(), b"done");
        assert_eq!(entries(&dir.0), 1);
    }

    #[test]
    fn publish_cleans_up_after_failure() {
        let dir = scratch();
        let result = publish(&dir.0.join("out.mp4"), |partial| {
            fs::write(partial, b"half")?;
            Err(Error::other("boom"))
        });
        assert_eq!(result.unwrap_err().to_string(), "boom");
        assert_eq!(entries(&dir.0), 0);
    }

    #[test]
    fn publish_never_overwrites_an_existing_output() {
        let dir = scratch();
        let output = dir.0.join("out.mp4");
        fs::write(&output, b"keep").unwrap();
        let error = publish(&output, |_| panic!("must not run")).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&output).unwrap(), b"keep");
    }

    #[test]
    fn publish_never_overwrites_an_output_created_while_encoding() {
        let dir = scratch();
        let output = dir.0.join("out.mp4");
        let result = publish(&output, |partial| {
            fs::write(&output, b"keep")?;
            fs::write(partial, b"new")
        });
        assert_eq!(result.unwrap_err().kind(), ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&output).unwrap(), b"keep");
        assert_eq!(entries(&dir.0), 1);
    }

    #[test]
    fn a_new_directory_is_fresh_and_removed_on_failure() {
        let dir = scratch();
        let output = dir.0.join("result");
        let error = in_new_directory(&output, |dir| {
            fs::write(dir.join("partial"), b"partial")?;
            Err(Error::other("failed"))
        })
        .unwrap_err();
        assert_eq!(error.to_string(), "failed");
        assert!(!output.exists());
        fs::create_dir(&output).unwrap();
        fs::write(output.join("keep"), b"keep").unwrap();
        let error = in_new_directory(&output, |_| Ok(())).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::AlreadyExists);
        assert_eq!(fs::read(output.join("keep")).unwrap(), b"keep");
    }
}
