use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;

use crate::error::{AppError, AppResult};
use crate::models::AiKeyStatus;

pub const DEEPSEEK_API_BASE_URL: &str = "https://api.deepseek.com";

#[derive(Clone, Debug, Serialize, Deserialize)]
struct StoredAiSecret {
    api_key: String,
    updated_at_unix: u64,
}

pub fn validate_api_key_format(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("请输入 DeepSeek API Key".to_string());
    }
    if trimmed.chars().count() < 12 || trimmed.chars().count() > 256 {
        return Err("API Key 长度无效（需在 12-256 个字符之间）".to_string());
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("API Key 不能包含空白或控制字符".to_string());
    }
    if !trimmed.is_ascii() {
        return Err("API Key 仅允许 ASCII 字符".to_string());
    }
    Ok(trimmed.to_string())
}

pub fn mask_api_key(key: &str) -> String {
    let trimmed = key.trim();
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= 8 {
        return "sk-****".to_string();
    }
    let suffix: String = chars[chars.len() - 4..].iter().collect();
    if trimmed.starts_with("sk-") {
        format!("sk-****{suffix}")
    } else {
        let prefix: String = chars[..3].iter().collect();
        format!("{prefix}****{suffix}")
    }
}

pub async fn load_api_key(path: &Path) -> AppResult<Option<String>> {
    let bytes = match tokio::fs::read(path).await {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(AppError::context("Failed to read AI secret file", err)),
    };
    let parsed: StoredAiSecret = serde_json::from_slice(&bytes)
        .map_err(|err| AppError::context("Invalid AI secret file format", err))?;
    let trimmed = parsed.api_key.trim().to_string();
    if trimmed.is_empty() {
        return Ok(None);
    }
    Ok(Some(trimmed))
}

pub async fn key_status(path: &Path) -> AiKeyStatus {
    match load_api_key(path).await {
        Ok(Some(key)) => AiKeyStatus {
            configured: true,
            masked_key: Some(mask_api_key(&key)),
        },
        _ => AiKeyStatus {
            configured: false,
            masked_key: None,
        },
    }
}

/// Atomically persist `ai-secret.json` with `0600` permissions on Unix so
/// credentials stay out of `config.yaml` and world-readable directories.
pub async fn save_api_key(path: &Path, api_key: &str) -> AppResult<String> {
    let normalized = validate_api_key_format(api_key).map_err(AppError::message)?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    tokio::fs::create_dir_all(parent)
        .await
        .map_err(|e| AppError::context("Failed to create AI secret directory", e))?;

    static TEMP_ID: AtomicU64 = AtomicU64::new(0);
    let id = TEMP_ID.fetch_add(1, Ordering::Relaxed);
    let temp_path = parent.join(format!(".ai-secret.json.tmp.{}.{}", std::process::id(), id));

    let payload = serde_json::to_vec(&StoredAiSecret {
        api_key: normalized.clone(),
        updated_at_unix: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
    })?;

    let write_res = async {
        let mut opts = tokio::fs::OpenOptions::new();
        opts.create_new(true).write(true);
        #[cfg(unix)]
        {
            opts.mode(0o600);
        }
        let mut file = opts
            .open(&temp_path)
            .await
            .map_err(|e| AppError::context("Failed to create temporary AI secret file", e))?;
        file.write_all(&payload)
            .await
            .map_err(|e| AppError::context("Failed to write AI secret file", e))?;
        file.flush()
            .await
            .map_err(|e| AppError::context("Failed to flush AI secret file", e))?;
        file.sync_all()
            .await
            .map_err(|e| AppError::context("Failed to sync AI secret file", e))?;
        drop(file);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&temp_path, std::fs::Permissions::from_mode(0o600))
                .map_err(|e| AppError::context("Failed to restrict AI secret permissions", e))?;
        }

        tokio::fs::rename(&temp_path, path)
            .await
            .map_err(|e| AppError::context("Failed to activate AI secret file", e))?;
        Ok::<(), AppError>(())
    }
    .await;

    if write_res.is_err() {
        let _ = tokio::fs::remove_file(&temp_path).await;
    }
    write_res?;

    Ok(mask_api_key(&normalized))
}

pub async fn delete_api_key(path: &Path) -> AppResult<()> {
    match tokio::fs::remove_file(path).await {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(AppError::context("Failed to delete AI secret file", err)),
    }
}

pub async fn verify_deepseek_key(
    client: &reqwest::Client,
    api_key: &str,
    base_url: &str,
) -> Result<(), String> {
    let url = format!("{}/models", base_url.trim_end_matches('/'));
    let response = client
        .get(&url)
        .bearer_auth(api_key)
        .timeout(Duration::from_secs(6))
        .send()
        .await
        .map_err(|err| {
            if err.is_timeout() {
                "连接 DeepSeek 官方接口超时，请检查主机网络后重试（也可先跳过在线校验直接保存）"
                    .to_string()
            } else {
                format!("连接 DeepSeek 官方接口失败: {err}")
            }
        })?;

    let status = response.status();
    if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
        return Err("DeepSeek API Key 无效或已过期（HTTP 401/403）".to_string());
    }
    if !status.is_success() {
        return Err(format!(
            "DeepSeek 接口返回异常状态（HTTP {}）",
            status.as_u16()
        ));
    }
    #[derive(serde::Deserialize)]
    struct Catalog {
        data: Vec<Model>,
    }
    #[derive(serde::Deserialize)]
    struct Model {
        id: String,
    }
    let catalog = response
        .json::<Catalog>()
        .await
        .map_err(|_| "无法读取 DeepSeek 模型列表，请检查服务响应".to_string())?;
    if !catalog
        .data
        .iter()
        .any(|model| model.id == "deepseek-flash")
    {
        return Err("密钥已被接受，但未找到 deepseek-flash，请检查模型权限".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{http::StatusCode, routing::get, Router};

    #[test]
    fn masks_and_validates_deepseek_api_keys() {
        assert_eq!(mask_api_key("sk-1234567890abcdef"), "sk-****cdef");
        assert_eq!(mask_api_key("custom_key_987654"), "cus****7654");
        assert!(validate_api_key_format("   ").is_err());
        assert!(validate_api_key_format("sk-short").is_err());
        assert!(validate_api_key_format("sk-has space12345").is_err());
        assert_eq!(
            validate_api_key_format("  sk-1234567890abcdef  ").unwrap(),
            "sk-1234567890abcdef"
        );
    }

    #[tokio::test]
    async fn atomic_secret_roundtrip_and_delete() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("ai-secret.json");

        assert!(!key_status(&path).await.configured);
        let masked = save_api_key(&path, "sk-testkey1234567890").await.unwrap();
        assert_eq!(masked, "sk-****7890");
        assert_eq!(
            load_api_key(&path).await.unwrap().as_deref(),
            Some("sk-testkey1234567890")
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        delete_api_key(&path).await.unwrap();
        assert!(load_api_key(&path).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn verify_deepseek_key_distinguishes_valid_and_unauthorized() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let app = Router::new().route(
                "/models",
                get(|headers: axum::http::HeaderMap| async move {
                    match headers
                        .get(axum::http::header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                    {
                        Some("Bearer sk-valid-key-12345") => {
                            (StatusCode::OK, r#"{"data":[{"id":"deepseek-flash"}]}"#)
                        }
                        Some("Bearer sk-missing-model") => {
                            (StatusCode::OK, r#"{"data":[{"id":"another-model"}]}"#)
                        }
                        _ => (StatusCode::UNAUTHORIZED, ""),
                    }
                }),
            );
            axum::serve(listener, app).await.unwrap();
        });

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let base = format!("http://{addr}");
        assert!(verify_deepseek_key(&client, "sk-valid-key-12345", &base)
            .await
            .is_ok());
        assert!(verify_deepseek_key(&client, "sk-missing-model", &base)
            .await
            .unwrap_err()
            .contains("deepseek-flash"));
        let err = verify_deepseek_key(&client, "sk-invalid-key-0000", &base)
            .await
            .unwrap_err();
        assert!(err.contains("401"));
        server.abort();
    }
}
