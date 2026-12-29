use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use ruzstd::decoding::StreamingDecoder;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tracing::{info, warn};
#[cfg(windows)]
use windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED;

use super::{
    is_windows_sharing_violation, map_remove_embedded_error, restrict_to_owner, set_executable,
    sing_box_file_name,
};
use crate::error::{AppError, AppResult};

struct EmbeddedKernel {
    compressed: &'static [u8],
    metadata: &'static str,
}

#[cfg(feature = "embedded-assets")]
mod bundle;

struct EmbeddedAssets {
    kernel: EmbeddedKernel,
    ip_rules: &'static [u8],
    site_rules: &'static [u8],
}

fn bundled_assets() -> AppResult<EmbeddedAssets> {
    #[cfg(feature = "embedded-assets")]
    {
        Ok(EmbeddedAssets {
            kernel: bundle::KERNEL,
            ip_rules: bundle::IP_RULE_BINARY,
            site_rules: bundle::SITE_RULE_BINARY,
        })
    }
    #[cfg(not(feature = "embedded-assets"))]
    {
        Err(AppError::message(
            "This build does not include the kernel or rule assets; enable the embedded-assets feature",
        ))
    }
}

#[derive(Deserialize)]
struct KernelMetadata {
    schema_version: u32,
    binary: BinaryMetadata,
    compression: CompressionMetadata,
}

#[derive(Deserialize)]
struct BinaryMetadata {
    bytes: u64,
    sha256: String,
}

#[derive(Deserialize)]
struct CompressionMetadata {
    format: String,
}

/// Decode directly to a sibling file, then atomically replace the old inode.
/// Corruption, a truncated archive or an I/O failure leaves the old kernel
/// intact. Streaming also avoids allocating a second full kernel on OpenWrt.
fn unpack_kernel(compressed: &[u8], metadata: &str, path: &Path) -> AppResult<()> {
    let metadata: KernelMetadata = serde_json::from_str(metadata)
        .map_err(|err| AppError::context("Invalid embedded kernel metadata", err))?;
    if metadata.schema_version != 1
        || metadata.compression.format != "zstd"
        || metadata.binary.bytes == 0
    {
        return Err(AppError::message("Unsupported embedded kernel metadata"));
    }
    let mut expected_hash = [0u8; 32];
    hex::decode_to_slice(&metadata.binary.sha256, &mut expected_hash)
        .map_err(|err| AppError::message(format!("Invalid embedded kernel SHA-256: {err}")))?;
    let directory = path
        .parent()
        .ok_or_else(|| AppError::message("Embedded kernel has no destination directory"))?;
    let mut decoder = StreamingDecoder::new(compressed).map_err(|err| {
        AppError::context(
            "Failed to open compressed kernel",
            std::io::Error::other(err),
        )
    })?;
    let mut output = tempfile::NamedTempFile::new_in(directory)
        .map_err(|err| AppError::context("Failed to prepare embedded kernel file", err))?;
    let mut hash = Sha256::new();
    let mut written = 0u64;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let count = decoder
            .read(&mut buffer)
            .map_err(|err| AppError::context("Failed to decompress embedded kernel", err))?;
        if count == 0 {
            break;
        }
        written += count as u64;
        if written > metadata.binary.bytes {
            return Err(AppError::message(
                "Embedded kernel exceeds its expected size",
            ));
        }
        hash.update(&buffer[..count]);
        output
            .write_all(&buffer[..count])
            .map_err(|err| AppError::context("Failed to write embedded kernel", err))?;
    }
    let actual_hash: [u8; 32] = hash.finalize().into();
    if written != metadata.binary.bytes || actual_hash != expected_hash {
        return Err(AppError::message(
            "Embedded kernel size or SHA-256 mismatch",
        ));
    }
    if !decoder.into_inner().is_empty() {
        return Err(AppError::message(
            "Unexpected trailing data in compressed kernel",
        ));
    }
    set_executable(output.path())
        .map_err(|err| AppError::context("Failed to set permissions on embedded kernel", err))?;
    output
        .as_file()
        .sync_all()
        .map_err(|err| AppError::context("Failed to flush embedded kernel", err))?;
    output.persist(path).map_err(|err| {
        #[cfg(windows)]
        if err.error.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) {
            // MoveFileExW also reports access denied for an occupied destination.
            // The same code covers read-only files and insufficient permissions.
            return AppError::context(
                format!(
                    "无法更新内核文件 {}：文件可能被进程占用、设为只读或缺少写入权限。请退出残留的 sing-box，并检查文件属性和目录权限后重试。",
                    sing_box_file_name()
                ),
                err.error,
            );
        }
        if is_windows_sharing_violation(&err.error) {
            map_remove_embedded_error(sing_box_file_name(), err.error)
        } else {
            AppError::context("Failed to install embedded kernel", err.error)
        }
    })?;
    Ok(())
}

pub fn extract_sing_box_to(directory: &Path) -> AppResult<PathBuf> {
    // Reject missing bundles before touching an existing runtime directory.
    let assets = bundled_assets()?;
    fs::create_dir_all(directory)
        .map_err(|err| AppError::context("Failed to create sing-box home directory", err))?;
    // Runtime configs contain subscription credentials. As before, correct
    // permissions on every extraction and warn if this filesystem cannot do so.
    if let Err(err) = restrict_to_owner(directory) {
        warn!(error = %err, path = ?directory, "Failed to restrict sing-box home permissions");
    }
    let path = directory.join(sing_box_file_name());
    info!(?path, "Extracting embedded kernel");
    unpack_kernel(assets.kernel.compressed, assets.kernel.metadata, &path)?;

    // sing-tun validates and loads wintun.dll beside sing-box.exe. Replace
    // stale files atomically without writing through existing links.
    #[cfg(all(windows, feature = "embedded-assets"))]
    for (name, bytes) in bundle::WINTUN_FILES {
        let mut file = tempfile::NamedTempFile::new_in(directory)?;
        file.write_all(bytes)?;
        file.persist(directory.join(name))
            .map_err(|err| AppError::context(format!("Failed to install {name}"), err.error))?;
    }

    for (name, bytes) in [
        ("chinaip.srs", assets.ip_rules),
        ("chinasite.srs", assets.site_rules),
    ] {
        let path = directory.join(name);
        if path.exists() {
            fs::remove_file(&path).map_err(|err| map_remove_embedded_error(name, err))?;
        }
        fs::write(&path, bytes).map_err(|err| {
            AppError::context(format!("Failed to write embedded file {name}"), err)
        })?;
    }
    // Keep config/cache and selection state across extraction, as before.
    let _ = fs::remove_file(directory.join("adblock_reject.srs"));
    fs::create_dir_all(directory.join("dashboard"))
        .map_err(|err| AppError::context("Failed to create sing-box dashboard directory", err))?;
    Ok(directory.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ruzstd::encoding::{compress_to_vec, CompressionLevel};

    fn fixture(bytes: &[u8]) -> (Vec<u8>, String) {
        let compressed = compress_to_vec(bytes, CompressionLevel::Fastest);
        let metadata = serde_json::json!({
            "schema_version": 1,
            "binary": {"bytes": bytes.len(), "sha256": hex::encode(Sha256::digest(bytes))},
            "compression": {"format": "zstd"}
        });
        (compressed, metadata.to_string())
    }

    #[test]
    fn corrupt_archives_leave_previous_kernel_intact_and_clean_up() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(sing_box_file_name());
        fs::write(&path, b"previous kernel").unwrap();
        let (compressed, metadata) = fixture(b"replacement kernel");
        let mut wrong_hash: serde_json::Value = serde_json::from_str(&metadata).unwrap();
        wrong_hash["binary"]["sha256"] = serde_json::json!("00".repeat(32));
        let mut wrong_size: serde_json::Value = serde_json::from_str(&metadata).unwrap();
        wrong_size["binary"]["bytes"] = serde_json::json!(1);
        let mut trailing = compressed.clone();
        trailing.extend_from_slice(b"unexpected second frame");
        for (bytes, manifest) in [
            (b"not zstd".as_slice(), metadata.clone()),
            (&compressed[..compressed.len() - 1], metadata.clone()),
            (compressed.as_slice(), wrong_hash.to_string()),
            (compressed.as_slice(), wrong_size.to_string()),
            (trailing.as_slice(), metadata.clone()),
            (compressed.as_slice(), "{}".to_string()),
        ] {
            assert!(unpack_kernel(bytes, &manifest, &path).is_err());
            assert_eq!(fs::read(&path).unwrap(), b"previous kernel");
            assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
        }
    }

    #[test]
    fn streaming_replacement_preserves_unrelated_files() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(sing_box_file_name());
        fs::write(&path, b"previous kernel").unwrap();
        fs::write(directory.path().join("cache.db"), b"keep cache").unwrap();
        #[cfg(unix)]
        let mut previous_inode = fs::File::open(&path).unwrap();
        let bytes: Vec<u8> = (0..300_000).map(|i| (i % 251) as u8).collect();
        let (compressed, metadata) = fixture(&bytes);
        unpack_kernel(&compressed, &metadata, &path).unwrap();
        assert_eq!(fs::read(&path).unwrap(), bytes);
        #[cfg(unix)]
        {
            let mut previous_bytes = Vec::new();
            previous_inode.read_to_end(&mut previous_bytes).unwrap();
            assert_eq!(previous_bytes, b"previous kernel");
        }
        assert_eq!(
            fs::read(directory.path().join("cache.db")).unwrap(),
            b"keep cache"
        );
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 2);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o755
            );
        }
    }

    #[test]
    #[cfg(not(feature = "embedded-assets"))]
    fn missing_bundle_cannot_create_or_overwrite_runtime_files() {
        let directory = tempfile::tempdir().unwrap();
        let absent = directory.path().join("absent");
        assert!(extract_sing_box_to(&absent)
            .unwrap_err()
            .to_string()
            .contains("embedded-assets"));
        assert!(!absent.exists());
        for name in [
            sing_box_file_name(),
            "chinaip.srs",
            "chinasite.srs",
            "cache.db",
        ] {
            fs::write(directory.path().join(name), b"keep existing bytes").unwrap();
        }
        assert!(extract_sing_box_to(directory.path()).is_err());
        for entry in fs::read_dir(directory.path()).unwrap() {
            assert_eq!(
                fs::read(entry.unwrap().path()).unwrap(),
                b"keep existing bytes"
            );
        }
    }

    #[test]
    #[cfg(feature = "embedded-assets")]
    fn bundled_asset_decodes_and_preserves_runtime_cache() {
        use super::bundle::{IP_RULE_BINARY, KERNEL, SITE_RULE_BINARY};
        // CI and local builds use real kernels; fresh-clone tests may use
        // inert assets. Check Bun -> Rust interoperability without execution.
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("cache.db"), b"keep cache").unwrap();
        fs::write(directory.path().join("adblock_reject.srs"), b"obsolete").unwrap();
        #[cfg(windows)]
        fs::write(directory.path().join("wintun.dll"), b"old DLL").unwrap();
        extract_sing_box_to(directory.path()).unwrap();
        #[cfg(windows)]
        for (name, expected) in bundle::WINTUN_FILES {
            assert_eq!(fs::read(directory.path().join(name)).unwrap(), expected);
        }
        let metadata: KernelMetadata = serde_json::from_str(KERNEL.metadata).unwrap();
        let bytes = fs::read(directory.path().join(sing_box_file_name())).unwrap();
        assert_eq!(bytes.len() as u64, metadata.binary.bytes);
        assert_eq!(hex::encode(Sha256::digest(&bytes)), metadata.binary.sha256);
        assert_eq!(
            fs::read(directory.path().join("cache.db")).unwrap(),
            b"keep cache"
        );
        assert_eq!(
            fs::read(directory.path().join("chinaip.srs")).unwrap(),
            IP_RULE_BINARY
        );
        assert_eq!(
            fs::read(directory.path().join("chinasite.srs")).unwrap(),
            SITE_RULE_BINARY
        );
        assert!(!directory.path().join("adblock_reject.srs").exists());
    }

    #[cfg(windows)]
    #[test]
    fn locked_windows_kernel_is_preserved_with_a_clear_error() {
        use std::os::windows::fs::OpenOptionsExt;

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(sing_box_file_name());
        fs::write(&path, b"previous kernel").unwrap();
        let locked = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .unwrap();
        let (compressed, metadata) = fixture(b"replacement kernel");
        let error = unpack_kernel(&compressed, &metadata, &path).unwrap_err();
        let message = error.to_string();
        assert!(
            message.contains("无法更新内核文件 sing-box.exe")
                && message.contains("残留的 sing-box"),
            "unexpected replacement error: {error}"
        );
        drop(locked);
        assert_eq!(fs::read(&path).unwrap(), b"previous kernel");
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
        unpack_kernel(&compressed, &metadata, &path).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"replacement kernel");
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
    }

    #[cfg(windows)]
    #[test]
    fn readonly_windows_kernel_is_preserved_with_a_permissions_hint() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(sing_box_file_name());
        fs::write(&path, b"previous kernel").unwrap();
        let original_permissions = fs::metadata(&path).unwrap().permissions();
        let mut readonly = original_permissions.clone();
        readonly.set_readonly(true);
        fs::set_permissions(&path, readonly).unwrap();
        let (compressed, metadata) = fixture(b"replacement kernel");
        let result = unpack_kernel(&compressed, &metadata, &path);
        // Restore permissions before assertions so the temporary directory can
        // still be cleaned up if the replacement unexpectedly succeeds.
        fs::set_permissions(&path, original_permissions).unwrap();
        let error = result.unwrap_err();
        let message = error.to_string();
        assert!(
            message.contains("只读") && message.contains("权限"),
            "unexpected replacement error: {error}"
        );
        assert_eq!(fs::read(&path).unwrap(), b"previous kernel");
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
        unpack_kernel(&compressed, &metadata, &path).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"replacement kernel");
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
    }
}
