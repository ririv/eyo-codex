//! SFTP 的 READDIR 属性描述链接本身，目录浏览需要跟随链接判断目标类型。
use codex_exec_server::ReadDirectoryEntry;
use russh_sftp::client::error::Error;
use russh_sftp::protocol::FileAttributes;
use std::future::Future;
use std::io;

pub(super) async fn resolve(
    file_name: String,
    metadata: FileAttributes,
    target: impl Future<Output = Result<FileAttributes, Error>>,
) -> io::Result<ReadDirectoryEntry> {
    let metadata = if metadata.is_symlink() {
        match target.await {
            Ok(target) => target,
            // 悬空链接仍是有效目录项，但不是可进入的目录。
            Err(error) if super::file_tree::is_missing_sftp_error(&error) => metadata,
            Err(error) => return Err(super::file_tree::sftp_error(error)),
        }
    } else {
        metadata
    };
    Ok(ReadDirectoryEntry {
        file_name,
        is_directory: metadata.is_dir(),
        is_file: metadata.is_regular(),
    })
}

#[cfg(test)]
#[path = "directory_entry_tests.rs"]
mod tests;
