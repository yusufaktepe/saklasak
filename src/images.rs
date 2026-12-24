//! Image files on disk.
//!
//! Images are stored outside the database, one file per distinct image,
//! named after the content hash (`<hash>.<ext>`). Entries that hold the same
//! image, for example a copy made by `backup-history`, share one file; a file
//! is deleted only when no entry references it any more.

use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use imagesize::ImageType;

/// Format and dimensions read from an image header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageInfo {
    pub mime: &'static str,
    pub width: u32,
    pub height: u32,
}

/// Identify an image from its leading bytes without decoding it.
pub fn inspect(data: &[u8]) -> Option<ImageInfo> {
    let mime = match imagesize::image_type(data).ok()? {
        ImageType::Png => "image/png",
        ImageType::Jpeg => "image/jpeg",
        ImageType::Gif => "image/gif",
        ImageType::Webp => "image/webp",
        ImageType::Bmp => "image/bmp",
        ImageType::Tiff => "image/tiff",
        ImageType::Ico => "image/x-icon",
        ImageType::Jxl => "image/jxl",
        ImageType::Qoi => "image/qoi",
        ImageType::Heif(c) if format!("{c:?}") == "Av1" => "image/avif",
        ImageType::Heif(_) => "image/heic",
        _ => return None,
    };
    let size = imagesize::blob_size(data).ok()?;
    Some(ImageInfo {
        mime,
        width: size.width as u32,
        height: size.height as u32,
    })
}

/// File extension for an image MIME type.
pub fn extension(mime: &str) -> &str {
    match mime {
        "image/jpeg" => "jpg",
        "image/svg+xml" => "svg",
        "image/x-icon" => "ico",
        other => other
            .strip_prefix("image/")
            .filter(|e| e.chars().all(|c| c.is_ascii_alphanumeric()))
            .unwrap_or("img"),
    }
}

/// Directory holding image files.
#[derive(Debug, Clone)]
pub struct ImageStore {
    dir: PathBuf,
}

impl ImageStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Full path of a stored file name.
    pub fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    /// Write `data` as `name` unless it already exists. The file is written
    /// to a temporary name first and renamed, so readers never see a
    /// partial image.
    pub fn save(&self, name: &str, data: &[u8]) -> Result<()> {
        let path = self.path(name);
        if path.exists() {
            return Ok(());
        }
        let tmp = self.dir.join(format!(".{name}.{}.tmp", std::process::id()));
        let write = || -> std::io::Result<()> {
            let mut f = fs::File::create(&tmp)?;
            f.write_all(data)?;
            f.sync_data()?;
            fs::rename(&tmp, &path)
        };
        write()
            .inspect_err(|_| {
                let _ = fs::remove_file(&tmp);
            })
            .with_context(|| format!("cannot write image {}", path.display()))
    }

    pub fn read(&self, name: &str) -> Result<Vec<u8>> {
        let path = self.path(name);
        fs::read(&path).with_context(|| format!("cannot read image {}", path.display()))
    }

    /// Delete a file; a missing file is not an error.
    pub fn remove(&self, name: &str) -> Result<()> {
        self.remove_path(&self.path(name))
    }

    fn remove_path(&self, path: &std::path::Path) -> Result<()> {
        match fs::remove_file(path) {
            Err(e) if e.kind() != ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }

    /// Delete temporary files left by writes that never finished.
    pub fn remove_temporary(&self) -> Result<()> {
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with('.')
                && name.ends_with(".tmp")
                && let Err(e) = self.remove_path(&entry.path())
            {
                // Reported and skipped, as in Store::cleanup_orphans.
                eprintln!("saklasak: cannot remove temporary image file {name}: {e:#}");
            }
        }
        Ok(())
    }

    /// Names of all image files, excluding temporary files.
    pub fn list(&self) -> Result<Vec<String>> {
        let mut names = Vec::new();
        for entry in fs::read_dir(&self.dir)? {
            let name = entry?.file_name().to_string_lossy().into_owned();
            if !name.starts_with('.') {
                names.push(name);
            }
        }
        Ok(names)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A valid 2×3 PNG header (enough for imagesize).
    pub fn tiny_png() -> Vec<u8> {
        let mut v = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        v.extend_from_slice(&2u32.to_be_bytes());
        v.extend_from_slice(&3u32.to_be_bytes());
        v.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
        v
    }

    #[test]
    fn inspects_png() {
        let info = inspect(&tiny_png()).unwrap();
        assert_eq!(
            info,
            ImageInfo {
                mime: "image/png",
                width: 2,
                height: 3
            }
        );
        assert!(inspect(b"hello").is_none());
        assert_eq!(extension("image/jpeg"), "jpg");
        assert_eq!(extension("image/png"), "png");
    }
}
