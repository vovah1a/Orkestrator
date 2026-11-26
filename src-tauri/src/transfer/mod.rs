pub mod export;
pub mod import;
pub mod manifest;
mod validation;
use crate::domain::types::AppError;
use sha2::{Digest, Sha256};
use std::{
    io::{Read, Write},
    sync::atomic::{AtomicBool, Ordering},
};

fn error(code: &str, message: &str) -> AppError {
    AppError::new(code, "transfer", message)
}
fn io(e: std::io::Error) -> AppError {
    if e.kind() == std::io::ErrorKind::StorageFull || e.raw_os_error() == Some(libc::ENOSPC) {
        error("disk_full", "Недостаточно места для переноса")
    } else {
        error("transfer_io", "Ошибка чтения или записи данных переноса")
    }
}
fn archive(e: zip::result::ZipError) -> AppError {
    if let zip::result::ZipError::Io(cause) = e {
        return io(cause);
    }
    error("archive", "Некорректный или недоступный ZIP")
}
fn invalid() -> AppError {
    error(
        "invalid_archive",
        "Нарушена структура или целостность архива",
    )
}
fn check(cancel: &AtomicBool) -> Result<(), AppError> {
    if cancel.load(Ordering::Relaxed) {
        Err(error("cancelled", "Операция отменена"))
    } else {
        Ok(())
    }
}
fn stream(
    src: &mut impl Read,
    dst: &mut impl Write,
    limit: u64,
    cancel: &AtomicBool,
    mut progress: impl FnMut(u64),
) -> Result<(u64, String), AppError> {
    let mut buf = [0; 65536];
    let mut hash = Sha256::new();
    let mut size = 0u64;
    loop {
        check(cancel)?;
        let n = match src.read(&mut buf) {
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            v => v.map_err(io)?,
        };
        if n == 0 {
            break;
        }
        size = size
            .checked_add(n as u64)
            .filter(|n| *n <= limit)
            .ok_or_else(invalid)?;
        dst.write_all(&buf[..n]).map_err(io)?;
        hash.update(&buf[..n]);
        progress(size);
    }
    Ok((size, crate::storage::objects::hex(hash)))
}
