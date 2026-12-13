use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use url::Url;

pub const MAX_DOWNLOAD_BYTES: usize = 32 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct PendingDownload {
    pub url: Url,
    pub filename: String,
    pub mime: String,
    pub bytes: Vec<u8>,
}

/// Check whether an HTTP response is an attachment or non-renderable binary download.
pub fn should_offer_download(content_type: Option<&str>, content_disposition: Option<&str>) -> bool {
    if let Some(cd) = content_disposition {
        let disp_type = cd.split(';').next().unwrap_or("").trim();
        if disp_type.eq_ignore_ascii_case("attachment") {
            return true;
        }
    }
    let Some(ct) = content_type else {
        return false;
    };
    let mime = ct.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    if mime.is_empty() {
        return false;
    }
    matches!(
        mime.as_str(),
        "application/octet-stream"
            | "application/pdf"
            | "application/zip"
            | "application/x-zip-compressed"
            | "application/gzip"
            | "application/x-gzip"
            | "application/x-tar"
            | "application/x-msdownload"
            | "application/vnd.microsoft.portable-executable"
    )
}

/// Extract and strictly sanitize a single-segment filename from Content-Disposition or URL.
pub fn infer_download_filename(url: &Url, content_disposition: Option<&str>) -> String {
    if let Some(cd) = content_disposition {
        for part in cd.split(';').skip(1) {
            let trimmed = part.trim();
            if let Some((k, v)) = trimmed.split_once('=') {
                if k.trim().eq_ignore_ascii_case("filename") {
                    let unquoted = v.trim().trim_matches('"').trim_matches('\'');
                    let clean = sanitize_download_filename(unquoted);
                    if clean != "download.bin" {
                        return clean;
                    }
                }
            }
        }
    }
    if let Some(last) = url.path_segments().and_then(|mut s| s.next_back()) {
        if !last.is_empty() {
            return sanitize_download_filename(last);
        }
    }
    "download.bin".to_string()
}

/// Sanitize an untrusted filename into a safe single path component (blocks traversal/reserved names).
pub fn sanitize_download_filename(raw: &str) -> String {
    let tail = raw.rsplit(['/', '\\']).next().unwrap_or(raw);
    let mut cleaned: String = tail
        .chars()
        .filter(|&c| !c.is_control() && !matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*'))
        .collect();
    while cleaned.starts_with(['.', ' ']) {
        cleaned.remove(0);
    }
    if cleaned.len() > 120 {
        let cut = cleaned
            .char_indices()
            .map(|(idx, _)| idx)
            .take_while(|&idx| idx <= 120)
            .last()
            .unwrap_or(0);
        cleaned.truncate(cut);
    }
    while cleaned.ends_with(['.', ' ']) {
        cleaned.pop();
    }
    cleaned = cleaned.trim().to_string();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." || cleaned.contains("..") {
        return "download.bin".to_string();
    }
    let stem = cleaned.split('.').next().unwrap_or("").to_ascii_uppercase();
    let is_reserved = matches!(
        stem.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    );
    if is_reserved {
        return format!("file_{cleaned}");
    }
    cleaned
}

pub fn default_downloads_dir() -> Result<PathBuf, String> {
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .map_err(|_| "Cannot determine user home directory for Downloads".to_string())?;
    Ok(PathBuf::from(home).join("Downloads"))
}

/// Write a confirmed download into `dir` using a unique sanitized filename (never overwrites).
pub fn write_confirmed_download(pending: &PendingDownload, dir: &Path) -> Result<PathBuf, String> {
    if pending.bytes.len() > MAX_DOWNLOAD_BYTES {
        return Err("Download exceeds 32 MiB limit".to_string());
    }
    fs::create_dir_all(dir)
        .map_err(|e| format!("Failed creating downloads directory {}: {e}", dir.display()))?;

    let safe_name = sanitize_download_filename(&pending.filename);
    let (stem, ext) = match safe_name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() && !e.is_empty() => (s.to_string(), Some(e.to_string())),
        _ => (safe_name.clone(), None),
    };

    for idx in 0..1000 {
        let candidate_name = if idx == 0 {
            safe_name.clone()
        } else if let Some(ext) = &ext {
            format!("{stem} ({idx}).{ext}")
        } else {
            format!("{stem} ({idx})")
        };
        let target = dir.join(&candidate_name);
        if fs::symlink_metadata(&target).is_ok() {
            continue;
        }
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
            .map_err(|e| format!("Failed opening {}: {e}", target.display()))?;
        f.write_all(&pending.bytes)
            .map_err(|e| format!("Failed writing {}: {e}", target.display()))?;
        return Ok(target);
    }

    Err("Too many colliding download files in destination folder".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_traversal_null_bytes_and_reserved_names() {
        assert_eq!(sanitize_download_filename("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_download_filename(r"C:\evil\.."), "download.bin");
        assert_eq!(sanitize_download_filename("report\0.pdf"), "report.pdf");
        assert_eq!(sanitize_download_filename("CON.txt"), "file_CON.txt");
        assert_eq!(sanitize_download_filename("...hidden"), "hidden");
        assert!(!should_offer_download(
            Some("text/html"),
            Some(r#"inline; filename="attachment.html""#)
        ));
        assert!(should_offer_download(
            Some("text/html"),
            Some(r#"attachment; filename="page.html""#)
        ));
        let utf8_long = format!("{}.zip", "é".repeat(80));
        let truncated = sanitize_download_filename(&utf8_long);
        assert!(truncated.len() <= 120);
    }

    #[test]
    fn writes_only_on_explicit_confirm_with_collision_suffix() {
        let dir = std::env::temp_dir().join(format!("nihility_dl_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let dl = PendingDownload {
            url: Url::parse("https://example.com/archive.zip").unwrap(),
            filename: "../archive.zip".to_string(),
            mime: "application/zip".to_string(),
            bytes: b"PK\x03\x04demo".to_vec(),
        };
        let p1 = write_confirmed_download(&dl, &dir).unwrap();
        let p2 = write_confirmed_download(&dl, &dir).unwrap();
        assert_eq!(p1.file_name().unwrap().to_str().unwrap(), "archive.zip");
        assert_eq!(p2.file_name().unwrap().to_str().unwrap(), "archive (1).zip");
        assert_eq!(fs::read(&p1).unwrap(), b"PK\x03\x04demo");
        let _ = fs::remove_dir_all(&dir);
    }
}
