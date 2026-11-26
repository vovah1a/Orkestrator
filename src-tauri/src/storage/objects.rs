use crate::domain::types::{AppError, ArtifactRef};
use sha2::{Digest, Sha256};
use std::{
    fs::{File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

#[derive(Clone)]
pub struct ObjectStore {
    root: PathBuf,
}

fn io_error(_: std::io::Error) -> AppError {
    AppError::new(
        "object_io",
        "objects",
        "Не удалось прочитать или надёжно записать объект",
    )
}

pub(crate) fn hex(hash: Sha256) -> String {
    use std::fmt::Write;
    let mut text = String::with_capacity(64);
    for byte in hash.finalize() {
        write!(&mut text, "{byte:02x}").unwrap();
    }
    text
}

#[cfg(test)]
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Boundary {
    DataSync,
    DirectorySync,
}

impl ObjectStore {
    pub fn open(root: &Path) -> Result<Self, AppError> {
        super::generations::private_dir(root)?;
        Ok(Self { root: root.into() })
    }

    pub fn put(&self, input: &mut dyn Read) -> Result<ArtifactRef, AppError> {
        self.put_until(input, || Ok(()))
    }

    pub(crate) fn put_until(
        &self,
        input: &mut dyn Read,
        check: impl Fn() -> Result<(), AppError>,
    ) -> Result<ArtifactRef, AppError> {
        self.put_with(
            input,
            check,
            #[cfg(test)]
            |_| Ok(()),
        )
    }

    pub(super) fn put_with(
        &self,
        input: &mut dyn Read,
        check: impl Fn() -> Result<(), AppError>,
        #[cfg(test)] _fault: impl Fn(Boundary) -> Result<(), AppError>,
    ) -> Result<ArtifactRef, AppError> {
        let mut temp = NamedTempFile::new_in(&self.root).map_err(io_error)?;
        let mut digest = Sha256::new();
        let mut buf = [0u8; 65536];
        let mut size = 0;
        loop {
            check()?;
            let n = match input.read(&mut buf) {
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                other => other.map_err(io_error)?,
            };
            if n == 0 {
                break;
            }
            temp.write_all(&buf[..n]).map_err(io_error)?;
            digest.update(&buf[..n]);
            size += n as u64;
        }
        let object = ArtifactRef {
            digest: hex(digest),
            size_bytes: size,
        };
        #[cfg(test)]
        _fault(Boundary::DataSync)?;
        temp.as_file().sync_all().map_err(io_error)?;
        if let Err(e) = temp.persist_noclobber(self.root.join(&object.digest)) {
            if e.error.kind() != std::io::ErrorKind::AlreadyExists {
                return Err(io_error(e.error));
            }
            self.read_until(&object, check)?;
        }
        #[cfg(test)]
        _fault(Boundary::DirectorySync)?;
        File::open(&self.root)
            .and_then(|f| f.sync_all())
            .map_err(io_error)?;
        Ok(object)
    }

    pub(crate) fn open_sized(&self, object: &ArtifactRef) -> Result<File, AppError> {
        if object.digest.len() != 64
            || !object
                .digest
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(AppError::new(
                "invalid_digest",
                "digest",
                "Некорректный SHA-256",
            ));
        }
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.root.join(&object.digest))
            .map_err(io_error)?;
        let metadata = file.metadata().map_err(io_error)?;
        let corrupt = || AppError::new("corrupt_object", "digest", "Содержимое объекта изменилось");
        if !metadata.is_file() || metadata.len() != object.size_bytes {
            return Err(corrupt());
        }
        Ok(file)
    }
    pub fn read(&self, object: &ArtifactRef) -> Result<File, AppError> {
        self.read_until(object, || Ok(()))
    }

    pub(crate) fn read_until(
        &self,
        object: &ArtifactRef,
        check: impl Fn() -> Result<(), AppError>,
    ) -> Result<File, AppError> {
        let mut file = self.open_sized(object)?;
        let corrupt = || AppError::new("corrupt_object", "digest", "Содержимое объекта изменилось");
        let mut hash = Sha256::new();
        let mut bytes = [0; 65536];
        loop {
            check()?;
            let n = file.read(&mut bytes).map_err(io_error)?;
            if n == 0 {
                break;
            }
            hash.update(&bytes[..n]);
        }
        if hex(hash) != object.digest {
            return Err(corrupt());
        }
        file.seek(SeekFrom::Start(0)).map_err(io_error)?;
        Ok(file)
    }
}
