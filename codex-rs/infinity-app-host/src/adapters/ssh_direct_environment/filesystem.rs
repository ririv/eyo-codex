//! Typed remote filesystem backed by one SFTP session.

use std::io;
use std::sync::Arc;

use bytes::Bytes;
use codex_exec_server::CopyOptions;
use codex_exec_server::CreateDirectoryOptions;
use codex_exec_server::ExecutorFileSystem;
use codex_exec_server::ExecutorFileSystemFuture;
use codex_exec_server::FILE_READ_CHUNK_SIZE;
use codex_exec_server::FileMetadata;
use codex_exec_server::FileSystemReadStream;
use codex_exec_server::FileSystemSandboxContext;
use codex_exec_server::GetMetadataOptions;
use codex_exec_server::ReadDirectoryEntry;
use codex_exec_server::ReadFileOptions;
use codex_exec_server::RemoveOptions;
use codex_exec_server::WalkOptions;
use codex_exec_server::WalkOutcome;
use codex_exec_server::WriteFileOptions;
use codex_utils_path_uri::PathUri;
use russh_sftp::client::SftpSession;
use russh_sftp::protocol::FileAttributes;
use tokio::io::AsyncWriteExt;

use super::file_tree::copy_remote;
use super::file_tree::create_directory_recursive;
use super::file_tree::remove_remote;
use super::file_tree::sftp_error;
use super::file_tree::walk_remote;
use super::path::path_uri;
use super::path::remote_path;
use tokio::io::AsyncReadExt;

pub(super) struct SshDirectFileSystem {
    sftp: Arc<SftpSession>,
}

impl SshDirectFileSystem {
    pub(super) fn new(sftp: Arc<SftpSession>) -> Self {
        Self { sftp }
    }
}

impl ExecutorFileSystem for SshDirectFileSystem {
    fn canonicalize<'a>(
        &'a self,
        path: &'a PathUri,
        sandbox: Option<&'a FileSystemSandboxContext>,
    ) -> ExecutorFileSystemFuture<'a, PathUri> {
        Box::pin(async move {
            reject_sandbox(sandbox)?;
            let canonical = self
                .sftp
                .canonicalize(remote_path(path)?)
                .await
                .map_err(sftp_error)?;
            path_uri(&canonical)
        })
    }

    fn read_file<'a>(
        &'a self,
        path: &'a PathUri,
        options: ReadFileOptions,
        sandbox: Option<&'a FileSystemSandboxContext>,
    ) -> ExecutorFileSystemFuture<'a, Vec<u8>> {
        Box::pin(async move {
            reject_sandbox(sandbox)?;
            reject_no_follow(options.follow_symlinks)?;
            self.sftp.read(remote_path(path)?).await.map_err(sftp_error)
        })
    }

    fn read_file_stream<'a>(
        &'a self,
        path: &'a PathUri,
        sandbox: Option<&'a FileSystemSandboxContext>,
    ) -> ExecutorFileSystemFuture<'a, FileSystemReadStream> {
        Box::pin(async move {
            reject_sandbox(sandbox)?;
            let file = self
                .sftp
                .open(remote_path(path)?)
                .await
                .map_err(sftp_error)?;
            Ok(FileSystemReadStream::new(futures_util::stream::try_unfold(
                file,
                |mut file| async move {
                    let mut buffer = vec![0; FILE_READ_CHUNK_SIZE];
                    let count = file.read(&mut buffer).await?;
                    if count == 0 {
                        return Ok(None);
                    }
                    buffer.truncate(count);
                    Ok(Some((Bytes::from(buffer), file)))
                },
            )))
        })
    }

    fn write_file<'a>(
        &'a self,
        path: &'a PathUri,
        contents: Vec<u8>,
        options: WriteFileOptions,
        sandbox: Option<&'a FileSystemSandboxContext>,
    ) -> ExecutorFileSystemFuture<'a, ()> {
        Box::pin(async move {
            reject_sandbox(sandbox)?;
            reject_no_follow(options.follow_symlinks)?;
            let mut file = self
                .sftp
                .create(remote_path(path)?)
                .await
                .map_err(sftp_error)?;
            file.write_all(&contents).await?;
            file.close().await
        })
    }

    fn create_directory<'a>(
        &'a self,
        path: &'a PathUri,
        options: CreateDirectoryOptions,
        sandbox: Option<&'a FileSystemSandboxContext>,
    ) -> ExecutorFileSystemFuture<'a, ()> {
        Box::pin(async move {
            reject_sandbox(sandbox)?;
            reject_no_follow(options.follow_symlinks)?;
            let path = remote_path(path)?;
            if options.recursive {
                create_directory_recursive(&self.sftp, &path).await
            } else {
                self.sftp.create_dir(path).await.map_err(sftp_error)
            }
        })
    }

    fn get_metadata<'a>(
        &'a self,
        path: &'a PathUri,
        options: GetMetadataOptions,
        sandbox: Option<&'a FileSystemSandboxContext>,
    ) -> ExecutorFileSystemFuture<'a, FileMetadata> {
        Box::pin(async move {
            reject_sandbox(sandbox)?;
            let path = remote_path(path)?;
            let attributes = if options.follow_symlinks {
                self.sftp.metadata(path).await
            } else {
                self.sftp.symlink_metadata(path).await
            }
            .map_err(sftp_error)?;
            Ok(file_metadata(&attributes))
        })
    }

    fn read_directory<'a>(
        &'a self,
        path: &'a PathUri,
        sandbox: Option<&'a FileSystemSandboxContext>,
    ) -> ExecutorFileSystemFuture<'a, Vec<ReadDirectoryEntry>> {
        Box::pin(async move {
            reject_sandbox(sandbox)?;
            let entries = self
                .sftp
                .read_dir(remote_path(path)?)
                .await
                .map_err(sftp_error)?;
            let mut result = Vec::new();
            for entry in entries {
                result.push(
                    super::directory_entry::resolve(
                        entry.file_name(),
                        entry.metadata(),
                        self.sftp.metadata(entry.path()),
                    )
                    .await?,
                );
            }
            Ok(result)
        })
    }

    fn walk<'a>(
        &'a self,
        path: &'a PathUri,
        options: WalkOptions,
        sandbox: Option<&'a FileSystemSandboxContext>,
    ) -> ExecutorFileSystemFuture<'a, WalkOutcome> {
        Box::pin(async move {
            reject_sandbox(sandbox)?;
            walk_remote(&self.sftp, remote_path(path)?, options).await
        })
    }

    fn remove<'a>(
        &'a self,
        path: &'a PathUri,
        options: RemoveOptions,
        sandbox: Option<&'a FileSystemSandboxContext>,
    ) -> ExecutorFileSystemFuture<'a, ()> {
        Box::pin(async move {
            reject_sandbox(sandbox)?;
            reject_no_follow(options.follow_symlinks)?;
            remove_remote(&self.sftp, &remote_path(path)?, options).await
        })
    }

    fn copy<'a>(
        &'a self,
        source_path: &'a PathUri,
        destination_path: &'a PathUri,
        options: CopyOptions,
        sandbox: Option<&'a FileSystemSandboxContext>,
    ) -> ExecutorFileSystemFuture<'a, ()> {
        Box::pin(async move {
            reject_sandbox(sandbox)?;
            copy_remote(
                &self.sftp,
                &remote_path(source_path)?,
                &remote_path(destination_path)?,
                options,
            )
            .await
        })
    }
}

fn reject_sandbox(sandbox: Option<&FileSystemSandboxContext>) -> io::Result<()> {
    if sandbox.is_some_and(|sandbox| {
        sandbox.should_read_from_sandbox()
            || sandbox.should_write_into_sandbox()
            || sandbox.windows_sandbox_is_requested()
    }) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "直接 SSH 模式不支持远端文件系统沙箱",
        ));
    }
    Ok(())
}

fn reject_no_follow(follow_symlinks: bool) -> io::Result<()> {
    if !follow_symlinks {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "直接 SSH 模式暂不支持 no-follow 文件读写",
        ));
    }
    Ok(())
}

fn file_metadata(attributes: &FileAttributes) -> FileMetadata {
    FileMetadata {
        is_directory: attributes.is_dir(),
        is_file: attributes.is_regular(),
        is_symlink: attributes.is_symlink(),
        size: attributes.size.unwrap_or_default(),
        created_at_ms: 0,
        modified_at_ms: i64::from(attributes.mtime.unwrap_or_default()) * 1000,
    }
}
