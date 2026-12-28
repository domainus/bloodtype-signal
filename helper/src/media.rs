//! Attachments and avatars, kept as files so Blood Type can draw them.

use std::path::{Path, PathBuf};

use anyhow::{anyhow, Context, Result};
use presage::libsignal_service::proto::AttachmentPointer;
use presage::libsignal_service::sender::AttachmentSpec;

use crate::protocol::AttachmentDto;
use crate::Mgr;

/// Larger files are left for the phone.
const LARGEST_DOWNLOAD: u32 = 32 * 1024 * 1024;

fn extension(ptr: &AttachmentPointer) -> String {
    let by_type = ptr
        .content_type
        .as_deref()
        .and_then(mime_guess::get_mime_extensions_str)
        .and_then(|all| all.first())
        .map(|ext| (*ext).to_string());
    let by_name = || {
        let name = Path::new(ptr.file_name.as_deref()?);
        let ext = name.extension()?.to_str()?;
        ext.chars()
            .all(char::is_alphanumeric)
            .then(|| ext.to_string())
    };
    match by_type {
        // The first registered name for JPEG is "jfif".
        Some(ext) if ext == "jfif" => "jpg".into(),
        Some(ext) => ext,
        None => by_name().unwrap_or_else(|| "bin".into()),
    }
}

pub fn local_path(dir: &Path, sent_at: u64, index: usize, ptr: &AttachmentPointer) -> PathBuf {
    dir.join(format!("att-{sent_at}-{index}.{}", extension(ptr)))
}

pub fn worth_downloading(ptr: &AttachmentPointer) -> bool {
    ptr.size.is_none_or(|size| size <= LARGEST_DOWNLOAD)
}

pub fn describe(path: &Path, ptr: &AttachmentPointer) -> AttachmentDto {
    let here = path.exists();
    let content_type = ptr
        .content_type
        .clone()
        .unwrap_or_else(|| "application/octet-stream".into());
    let is_image = content_type.starts_with("image/");
    let known = ptr.width.zip(ptr.height).filter(|(w, h)| *w > 0 && *h > 0);
    let size = known.or_else(|| {
        let size = imagesize::size(path).ok().filter(|_| is_image)?;
        Some((size.width as u32, size.height as u32))
    });
    AttachmentDto {
        path: here.then(|| path.display().to_string()),
        content_type,
        file_name: ptr.file_name.clone(),
        is_image,
        width: size.map(|s| s.0),
        height: size.map(|s| s.1),
        size: ptr.size,
    }
}

pub async fn download(manager: &Mgr, ptr: &AttachmentPointer, path: &Path) -> Result<()> {
    let bytes = manager.get_attachment(ptr).await?;
    write_whole(path, &bytes).await
}

/// Writes beside the target and renames, so nobody reads half a picture.
async fn write_whole(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension("part");
    tokio::fs::write(&tmp, bytes).await?;
    tokio::fs::rename(&tmp, path).await?;
    Ok(())
}

pub async fn upload(manager: &Mgr, paths: &[String]) -> Result<Vec<AttachmentPointer>> {
    let mut files = Vec::with_capacity(paths.len());
    for path in paths.iter().map(|p| Path::new(p.trim())) {
        let data = tokio::fs::read(path)
            .await
            .with_context(|| format!("could not read {}", path.display()))?;
        let size = imagesize::blob_size(&data).ok();
        let spec = AttachmentSpec {
            content_type: mime_guess::from_path(path)
                .first_or_octet_stream()
                .to_string(),
            length: data.len(),
            file_name: path.file_name().map(|s| s.to_string_lossy().to_string()),
            preview: None,
            voice_note: None,
            borderless: None,
            width: size.map(|s| s.width as u32),
            height: size.map(|s| s.height as u32),
            caption: None,
            blur_hash: None,
        };
        files.push((spec, data));
    }
    let sent = manager.upload_attachments(files).await?;
    if sent.len() != paths.len() {
        return Err(anyhow!("an attachment was not uploaded"));
    }
    Ok(sent.into_iter().collect::<Result<Vec<_>, _>>()?)
}

/// The saved avatar of a chat, whatever picture format it came in.
pub fn avatar(dir: &Path, key: &str) -> Option<String> {
    ["jpg", "png", "webp"]
        .iter()
        .map(|ext| dir.join(format!("{key}.{ext}")))
        .find(|path| path.exists())
        .map(|path| path.display().to_string())
}

/// Saves an avatar, or removes the saved one when the person has none now.
/// Returns whether anything changed.
pub async fn save_avatar(dir: &Path, key: &str, picture: Option<&[u8]>) -> Result<bool> {
    let old = avatar(dir, key);
    let ext = match picture {
        Some([0x89, b'P', b'N', b'G', ..]) => "png",
        Some([b'R', b'I', b'F', b'F', ..]) => "webp",
        _ => "jpg",
    };
    let path = dir.join(format!("{key}.{ext}"));
    let Some(bytes) = picture.filter(|b| !b.is_empty()) else {
        let had = old.is_some();
        if let Some(old) = old {
            tokio::fs::remove_file(old).await?;
        }
        return Ok(had);
    };
    if tokio::fs::read(&path).await.is_ok_and(|now| now == bytes) {
        return Ok(false);
    }
    write_whole(&path, bytes).await?;
    if let Some(old) = old.filter(|old| Path::new(old) != path) {
        tokio::fs::remove_file(old).await?;
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_name_cannot_choose_the_folder() {
        let ptr = AttachmentPointer {
            file_name: Some("x./../../etc/passwd".into()),
            ..Default::default()
        };
        let path = local_path(Path::new("/data"), 5, 0, &ptr);
        assert_eq!(path, Path::new("/data/att-5-0.bin"));
    }

    #[test]
    fn photos_keep_a_common_extension() {
        let ptr = AttachmentPointer {
            content_type: Some("image/jpeg".into()),
            ..Default::default()
        };
        assert_eq!(extension(&ptr), "jpg");
    }
}
