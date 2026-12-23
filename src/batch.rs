//! Parallel AVC MP4 transcoding of several files into one new directory.

use std::{
    ffi::OsStr,
    io::{Error, ErrorKind, Result},
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
};

use crate::video::{Operation, process};

const MAX_JOBS: usize = 8;
const MAX_INPUTS: usize = 256;

/// Transcodes every input into the new directory `output`, keeping file names.
/// Runs at most `jobs` (1..=8) files at a time. Any failure stops further work
/// and removes `output`. Duplicate file names are rejected before anything is created.
pub fn batch(jobs: usize, output: &Path, inputs: &[PathBuf]) -> Result<()> {
    let names = validate(jobs, inputs)?;
    crate::package::in_new_directory(output, |dir| run(jobs, dir, inputs, &names))
}

fn invalid(message: String) -> Error {
    Error::new(ErrorKind::InvalidInput, message)
}

fn validate(jobs: usize, inputs: &[PathBuf]) -> Result<Vec<&OsStr>> {
    if !(1..=MAX_JOBS).contains(&jobs) {
        return Err(invalid(format!("jobs must be 1..={MAX_JOBS}")));
    }
    if !(1..=MAX_INPUTS).contains(&inputs.len()) {
        return Err(invalid(format!("expected 1..={MAX_INPUTS} input files")));
    }
    let mut names: Vec<&OsStr> = Vec::with_capacity(inputs.len());
    for input in inputs {
        let name = input
            .file_name()
            .ok_or_else(|| invalid(format!("input must name a file: {}", input.display())))?;
        if names.contains(&name) {
            return Err(invalid(format!(
                "duplicate file name: {}",
                name.to_string_lossy()
            )));
        }
        names.push(name);
    }
    Ok(names)
}

fn run(jobs: usize, dir: &Path, inputs: &[PathBuf], names: &[&OsStr]) -> Result<()> {
    let next = AtomicUsize::new(0);
    let failed = AtomicBool::new(false);
    let first_error: Mutex<Option<Error>> = Mutex::new(None);
    let fail = |error: Error| {
        failed.store(true, Ordering::Relaxed);
        first_error
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get_or_insert(error);
    };
    // Captures only shared references, so the closure is `Copy` and every worker gets one.
    let work = || {
        while !failed.load(Ordering::Relaxed) {
            let index = next.fetch_add(1, Ordering::Relaxed);
            let (Some(input), Some(name)) = (inputs.get(index), names.get(index)) else {
                return;
            };
            if let Err(error) = process(input, &dir.join(name), Operation::Transcode) {
                fail(Error::new(
                    error.kind(),
                    format!("{}: {error}", input.display()),
                ));
            }
        }
    };
    thread::scope(|scope| {
        let mut handles = Vec::new();
        for _ in 0..jobs.min(inputs.len()) {
            match thread::Builder::new().spawn_scoped(scope, work) {
                Ok(worker) => handles.push(worker),
                Err(e) => {
                    fail(e);
                    break;
                }
            }
        }
        for handle in handles {
            if handle.join().is_err() {
                fail(Error::other("batch worker panicked"));
            }
        }
    });
    match first_error
        .into_inner()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
    {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    static NEXT: AtomicUsize = AtomicUsize::new(0);

    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "ff-batch-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn file(&self, relative: &str, bytes: &[u8]) -> PathBuf {
            let path = self.0.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, bytes).unwrap();
            path
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn rejects_jobs_outside_one_to_eight_without_creating_output() {
        let temp = Temp::new();
        let output = temp.0.join("out");
        let input = temp.file("a.mp4", b"x");
        for jobs in [0, 9] {
            let error = batch(jobs, &output, std::slice::from_ref(&input)).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::InvalidInput);
            assert!(!output.exists());
        }
    }

    #[test]
    fn rejects_empty_and_oversized_input_lists() {
        let temp = Temp::new();
        let output = temp.0.join("out");
        assert_eq!(
            batch(1, &output, &[]).unwrap_err().kind(),
            ErrorKind::InvalidInput
        );
        let many: Vec<PathBuf> = (0..=MAX_INPUTS)
            .map(|i| PathBuf::from(format!("{i}.mp4")))
            .collect();
        assert_eq!(
            batch(1, &output, &many).unwrap_err().kind(),
            ErrorKind::InvalidInput
        );
        assert!(!output.exists());
    }

    #[test]
    fn accepts_the_maximum_input_count_in_validation() {
        let many: Vec<PathBuf> = (0..MAX_INPUTS)
            .map(|i| PathBuf::from(format!("{i}.mp4")))
            .collect();
        assert_eq!(validate(MAX_JOBS, &many).unwrap().len(), MAX_INPUTS);
    }

    #[test]
    fn rejects_duplicate_names_from_different_directories() {
        let temp = Temp::new();
        let output = temp.0.join("out");
        let inputs = [temp.file("one/a.mp4", b"x"), temp.file("two/a.mp4", b"x")];
        let error = batch(2, &output, &inputs).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidInput);
        assert!(error.to_string().contains("duplicate"));
        assert!(!output.exists());
    }

    #[test]
    fn rejects_input_without_a_file_name() {
        let temp = Temp::new();
        let output = temp.0.join("out");
        let error = batch(1, &output, &[PathBuf::from("..")]).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidInput);
        assert!(!output.exists());
    }

    #[test]
    fn never_touches_an_existing_output_directory() {
        let temp = Temp::new();
        let keep = temp.file("out/keep", b"keep");
        let input = temp.file("a.mp4", b"x");
        let error = batch(1, &temp.0.join("out"), &[input]).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::AlreadyExists);
        assert_eq!(fs::read(keep).unwrap(), b"keep");
    }

    #[test]
    fn removes_output_and_names_the_input_when_a_file_fails() {
        let temp = Temp::new();
        let output = temp.0.join("out");
        let inputs: Vec<PathBuf> = (0..5)
            .map(|i| temp.file(&format!("in/{i}.mp4"), b"not an mp4"))
            .collect();
        let error = batch(3, &output, &inputs).unwrap_err();
        assert!(error.to_string().contains(".mp4"));
        assert!(!output.exists());
    }

    #[test]
    fn missing_input_fails_and_rolls_back() {
        let temp = Temp::new();
        let output = temp.0.join("out");
        assert!(batch(1, &output, &[temp.0.join("missing.mp4")]).is_err());
        assert!(!output.exists());
    }
}
