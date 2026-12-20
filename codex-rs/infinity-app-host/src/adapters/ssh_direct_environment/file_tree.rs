//! Recursive SFTP tree operations kept separate from primitive filesystem calls.

use std::collections::VecDeque;
use std::io;
use std::path::Path;
use std::path::PathBuf;

use codex_exec_server::CopyOptions;
use codex_exec_server::RemoveOptions;
use codex_exec_server::WalkEntry;
use codex_exec_server::WalkEntryKind;
use codex_exec_server::WalkError;
use codex_exec_server::WalkOptions;
use codex_exec_server::WalkOutcome;
use russh_sftp::client::SftpSession;
use russh_sftp::client::error::Error as SftpError;
use russh_sftp::protocol::StatusCode;
use tokio::io::AsyncWriteExt;

use super::path::path_uri;
use super::path::remote_path;

pub(super) async fn create_directory_recursive(sftp: &SftpSession, path: &str) -> io::Result<()> {
    let mut current = PathBuf::from("/");
    for component in Path::new(path).components().skip(1) {
        current.push(component.as_os_str());
        let current = current.to_string_lossy().into_owned();
        if !sftp.try_exists(current.clone()).await.map_err(sftp_error)? {
            sftp.create_dir(current).await.map_err(sftp_error)?;
        }
    }
    Ok(())
}

pub(super) async fn walk_remote(
    sftp: &SftpSession,
    root: String,
    options: WalkOptions,
) -> io::Result<WalkOutcome> {
    let mut outcome = WalkOutcome::default();
    let mut directories = VecDeque::from([(root, 0usize)]);
    let mut directory_count = 0usize;
    let mut entry_count = 0usize;
    while let Some((directory, depth)) = directories.pop_front() {
        if directory_count >= options.max_directories {
            outcome.truncated = true;
            break;
        }
        directory_count += 1;
        let entries = match sftp.read_dir(directory.clone()).await {
            Ok(entries) => entries,
            Err(error) => {
                outcome.errors.push(WalkError {
                    path: path_uri(&directory)?,
                    message: error.to_string(),
                });
                continue;
            }
        };
        for entry in entries {
            if entry_count >= options.max_entries {
                outcome.truncated = true;
                break;
            }
            entry_count += 1;
            let metadata = entry.metadata();
            let path = entry.path();
            let is_directory = metadata.is_dir();
            outcome.entries.push(WalkEntry {
                path: path_uri(&path)?,
                kind: if is_directory {
                    WalkEntryKind::Directory
                } else {
                    WalkEntryKind::File
                },
            });
            let hidden = entry.file_name().starts_with('.');
            if is_directory
                && depth < options.max_depth
                && !(options.prune_hidden_directories && hidden)
            {
                directories.push_back((path, depth + 1));
            } else if metadata.is_symlink()
                && options.follow_directory_symlinks
                && depth < options.max_depth
                && sftp
                    .metadata(path.clone())
                    .await
                    .is_ok_and(|metadata| metadata.is_dir())
            {
                directories.push_back((path, depth + 1));
            }
        }
        if outcome.truncated {
            break;
        }
    }
    Ok(outcome)
}

pub(super) async fn remove_remote(
    sftp: &SftpSession,
    path: &str,
    options: RemoveOptions,
) -> io::Result<()> {
    let metadata = match sftp.symlink_metadata(path.to_string()).await {
        Ok(metadata) => metadata,
        Err(error) if options.force && is_missing_sftp_error(&error) => return Ok(()),
        Err(error) => return Err(sftp_error(error)),
    };
    if metadata.is_dir() && !metadata.is_symlink() {
        if !options.recursive {
            return sftp.remove_dir(path.to_string()).await.map_err(sftp_error);
        }
        let walk = walk_remote(
            sftp,
            path.to_string(),
            WalkOptions {
                max_depth: usize::MAX,
                max_directories: usize::MAX,
                max_entries: usize::MAX,
                follow_directory_symlinks: false,
                prune_hidden_directories: false,
            },
        )
        .await?;
        for entry in walk.entries.iter().rev() {
            let entry_path = remote_path(&entry.path)?;
            match entry.kind {
                WalkEntryKind::Directory => {
                    sftp.remove_dir(entry_path).await.map_err(sftp_error)?
                }
                WalkEntryKind::File => sftp.remove_file(entry_path).await.map_err(sftp_error)?,
            }
        }
        sftp.remove_dir(path.to_string()).await.map_err(sftp_error)
    } else {
        sftp.remove_file(path.to_string()).await.map_err(sftp_error)
    }
}

pub(super) async fn copy_remote(
    sftp: &SftpSession,
    source: &str,
    destination: &str,
    options: CopyOptions,
) -> io::Result<()> {
    let source_metadata = sftp
        .symlink_metadata(source.to_string())
        .await
        .map_err(sftp_error)?;
    if source_metadata.is_regular() {
        let contents = sftp.read(source.to_string()).await.map_err(sftp_error)?;
        let mut file = sftp
            .create(destination.to_string())
            .await
            .map_err(sftp_error)?;
        file.write_all(&contents).await?;
        return file.close().await;
    }
    if source_metadata.is_symlink() {
        let target = sftp
            .read_link(source.to_string())
            .await
            .map_err(sftp_error)?;
        return sftp
            .symlink(destination.to_string(), target)
            .await
            .map_err(sftp_error);
    }
    if !source_metadata.is_dir() || !options.recursive {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "复制远端目录必须显式启用 recursive",
        ));
    }
    create_directory_recursive(sftp, destination).await?;
    let walk = walk_remote(
        sftp,
        source.to_string(),
        WalkOptions {
            max_depth: usize::MAX,
            max_directories: usize::MAX,
            max_entries: usize::MAX,
            follow_directory_symlinks: false,
            prune_hidden_directories: false,
        },
    )
    .await?;
    for entry in walk.entries {
        let source_entry = remote_path(&entry.path)?;
        let relative = Path::new(&source_entry)
            .strip_prefix(source)
            .map_err(io::Error::other)?;
        let destination_entry = Path::new(destination)
            .join(relative)
            .to_string_lossy()
            .into_owned();
        match entry.kind {
            WalkEntryKind::Directory => {
                create_directory_recursive(sftp, &destination_entry).await?;
            }
            WalkEntryKind::File => {
                let metadata = sftp
                    .symlink_metadata(source_entry.clone())
                    .await
                    .map_err(sftp_error)?;
                if metadata.is_symlink() {
                    let target = sftp.read_link(source_entry).await.map_err(sftp_error)?;
                    sftp.symlink(destination_entry, target)
                        .await
                        .map_err(sftp_error)?;
                } else {
                    let contents = sftp.read(source_entry).await.map_err(sftp_error)?;
                    let mut file = sftp.create(destination_entry).await.map_err(sftp_error)?;
                    file.write_all(&contents).await?;
                    file.close().await?;
                }
            }
        }
    }
    Ok(())
}

pub(super) fn sftp_error(error: impl std::fmt::Display) -> io::Error {
    io::Error::other(error.to_string())
}

pub(super) fn is_missing_sftp_error(error: &SftpError) -> bool {
    matches!(error, SftpError::Status(status) if status.status_code == StatusCode::NoSuchFile)
}
