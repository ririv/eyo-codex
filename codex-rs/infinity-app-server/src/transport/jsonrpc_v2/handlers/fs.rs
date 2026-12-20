use crate::transport::jsonrpc_v2::INTERNAL_ERROR_CODE;
use crate::transport::jsonrpc_v2::INVALID_PARAMS_ERROR_CODE;
use base64::Engine;
use codex_app_server_protocol as v2;
use codex_app_server_protocol::JSONRPCErrorError;

pub async fn handle_fs_read_file(
    params: v2::FsReadFileParams,
) -> Result<v2::FsReadFileResponse, JSONRPCErrorError> {
    let bytes = tokio::fs::read(params.path.as_path())
        .await
        .map_err(|err| JSONRPCErrorError {
            code: INTERNAL_ERROR_CODE,
            message: format!("Failed to read file: {err}"),
            data: None,
        })?;

    Ok(v2::FsReadFileResponse {
        data_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
    })
}

pub async fn handle_fs_write_file(
    params: v2::FsWriteFileParams,
) -> Result<v2::FsWriteFileResponse, JSONRPCErrorError> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(params.data_base64)
        .map_err(|err| JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message: format!("fs/writeFile requires valid base64 dataBase64: {err}"),
            data: None,
        })?;
    tokio::fs::write(params.path.as_path(), bytes)
        .await
        .map_err(|err| JSONRPCErrorError {
            code: INTERNAL_ERROR_CODE,
            message: format!("Failed to write file: {err}"),
            data: None,
        })?;
    Ok(v2::FsWriteFileResponse {})
}

pub async fn handle_fs_read_directory(
    params: v2::FsReadDirectoryParams,
) -> Result<v2::FsReadDirectoryResponse, JSONRPCErrorError> {
    let mut directory = tokio::fs::read_dir(params.path.as_path())
        .await
        .map_err(|err| JSONRPCErrorError {
            code: INTERNAL_ERROR_CODE,
            message: format!("Failed to read directory: {err}"),
            data: None,
        })?;
    let mut entries = Vec::new();
    while let Some(entry) = directory
        .next_entry()
        .await
        .map_err(|err| JSONRPCErrorError {
            code: INTERNAL_ERROR_CODE,
            message: format!("Failed to read directory entry: {err}"),
            data: None,
        })?
    {
        let metadata = entry.metadata().await.map_err(|err| JSONRPCErrorError {
            code: INTERNAL_ERROR_CODE,
            message: format!("Failed to read directory entry metadata: {err}"),
            data: None,
        })?;
        entries.push(v2::FsReadDirectoryEntry {
            file_name: entry.file_name().to_string_lossy().into_owned(),
            is_directory: metadata.is_dir(),
            is_file: metadata.is_file(),
        });
    }
    Ok(v2::FsReadDirectoryResponse { entries })
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;
    use codex_utils_absolute_path::AbsolutePathBuf;
    use pretty_assertions::assert_eq;
    use std::io::Write;

    #[tokio::test]
    async fn fs_read_file_returns_base64_file_contents() {
        let mut file = tempfile::NamedTempFile::new().expect("create temp file");
        file.write_all(b"skill-icon").expect("write temp file");
        let path =
            AbsolutePathBuf::from_absolute_path(file.path()).expect("temp file path is absolute");

        let response = handle_fs_read_file(v2::FsReadFileParams { path })
            .await
            .expect("read file");
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(response.data_base64)
            .expect("decode base64");

        assert_eq!(b"skill-icon".to_vec(), decoded);
    }

    #[tokio::test]
    async fn fs_write_file_decodes_base64_contents() {
        let directory = tempfile::tempdir().expect("create temp directory");
        let path = directory.path().join("AGENTS.md");
        let absolute_path =
            AbsolutePathBuf::from_absolute_path(&path).expect("temp file path is absolute");

        let response = handle_fs_write_file(v2::FsWriteFileParams {
            path: absolute_path,
            data_base64: base64::engine::general_purpose::STANDARD.encode("用户指令"),
        })
        .await
        .expect("write file");

        assert_eq!(v2::FsWriteFileResponse {}, response);
        assert_eq!(
            "用户指令",
            std::fs::read_to_string(path).expect("read file")
        );
    }

    #[tokio::test]
    async fn fs_read_directory_returns_direct_entries() {
        let directory = tempfile::tempdir().expect("create temp directory");
        std::fs::write(directory.path().join("AGENTS.md"), "instructions").expect("write file");
        std::fs::create_dir(directory.path().join("skills")).expect("create child directory");
        let path = AbsolutePathBuf::from_absolute_path(directory.path())
            .expect("temp directory path is absolute");

        let mut response = handle_fs_read_directory(v2::FsReadDirectoryParams { path })
            .await
            .expect("read directory");
        response
            .entries
            .sort_by(|left, right| left.file_name.cmp(&right.file_name));

        assert_eq!(
            v2::FsReadDirectoryResponse {
                entries: vec![
                    v2::FsReadDirectoryEntry {
                        file_name: "AGENTS.md".to_string(),
                        is_directory: false,
                        is_file: true,
                    },
                    v2::FsReadDirectoryEntry {
                        file_name: "skills".to_string(),
                        is_directory: true,
                        is_file: false,
                    },
                ],
            },
            response
        );
    }
}
